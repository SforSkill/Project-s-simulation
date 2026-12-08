//! Server-side bots. They produce ordinary `UserCmd`s: same movement, weapon,
//! recoil and ballistic rules as humans, no aim assistance and no bot-specific
//! multiplier. Weakness comes from their inputs (reaction, view control,
//! counter-strafe) and their knowledge is limited to their own perception
//! (`perception`) and plausible team communication (`team`).
//!
//! Layers and rates (staggered by bot id to avoid CPU spikes):
//! view control and inputs every tick, perception 32 Hz, tactical decisions
//! 8 Hz (utility scores + reasons), team planning 1 Hz. Critical events (new
//! enemy noticed, damage taken, flash) trigger an immediate re-evaluation.
//! See `docs/bots.md`.

use ps_sim_core::DetMath;
pub mod aim;
pub mod perception;
pub mod team;
pub mod tuning;

pub use perception::{Contact, Memory, SoundCue, SoundKind, Source};
pub use team::{Callout, Fight, Outbox, TeamBoard};
pub use tuning::{BotTuning, MeasuredBehaviour, Role, Skill};

use crate::player::Player;
use crate::sim::{BombState, Sim};
use aim::{Aim, angle_between, angles_to};
use glam::Vec3;
use ps_physics::world::TraceMask;
use ps_rules::{Mode, Phase};
use ps_sim_core::cmd::{ButtonEvent, Buttons, UserCmd};
use ps_sim_core::math::forward_to_angles;
use ps_sim_core::{DetRng, PlayerId, SimTime, Team, ViewAngles};
use ps_weapons::{GrenadeKind, Slot, WeaponKind};

const PERCEPTION_DIV: u32 = 4; // 32 Hz at 128 Hz
const DECISION_DIV: u32 = 16; // 8 Hz
const NAV_DIV: u32 = 8; // 16 Hz path requests
const TEAM_DIV: u32 = 128; // 1 Hz

/// What the bot is trying to do (chosen by utility scores at 8 Hz).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Intent {
    Idle,
    /// Mode objective: go to the site, escort, roam (deathmatch).
    Objective,
    Engage(PlayerId),
    /// Investigate a believed enemy position.
    Hunt(Vec3),
    /// Hold a position and watch the likely angles.
    Hold(Vec3),
    /// Break line of sight toward a cover point.
    Cover(Vec3),
    Reload,
    /// Help a teammate in a fight (trade).
    Support(Vec3),
    /// Wait for teammates before a retake or an execute.
    Regroup(Vec3),
    /// Round lost: keep the equipment.
    Save(Vec3),
    Plant,
    Defuse,
    /// Throw a grenade.
    Utility,
}

impl Intent {
    pub fn name(&self) -> &'static str {
        match self {
            Intent::Idle => "idle",
            Intent::Objective => "objective",
            Intent::Engage(_) => "engage",
            Intent::Hunt(_) => "hunt",
            Intent::Hold(_) => "hold",
            Intent::Cover(_) => "cover",
            Intent::Reload => "reload",
            Intent::Support(_) => "support",
            Intent::Regroup(_) => "regroup",
            Intent::Save(_) => "save",
            Intent::Plant => "plant",
            Intent::Defuse => "defuse",
            Intent::Utility => "utility",
        }
    }

    fn same_kind(&self, o: &Intent) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(o)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    Run,
    Walk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FireMode {
    Tap,
    Burst,
    Spray,
}

/// Fire control state of the current engagement.
#[derive(Debug, Clone, Default)]
struct Trigger {
    shots0: u32,
    hits0: u32,
    burst: u32,
    recover_until: f64,
    comp: f32,
    pressed: bool,
    impatience: f32,
    /// Keeps moving while shooting (missed counter-strafe).
    sloppy_until: f64,
    /// Counter-strafe pressed too long.
    overrun_until: f64,
    stopping: bool,
    /// Since when the bot waits for a shot (impatience grows with it).
    wait_from: f64,
}

#[derive(Debug, Clone, Default)]
struct Nav {
    path: Vec<Vec3>,
    dest: Option<Vec3>,
    path_at: f64,
    last_pos: Vec3,
    progress_at: f64,
    stuck: u8,
    strafe_until: f64,
    strafe_dir: i8,
    detour: Option<(Vec3, f64)>,
    yield_until: f64,
    blocks: u32,
}

#[derive(Debug, Clone, Copy)]
struct NadePlan {
    kind: GrenadeKind,
    target: Vec3,
    error: (f32, f32),
    started: f64,
    armed_at: Option<f64>,
    last_select: f64,
}

/// Snapshot for the development debug view (`botinfo` server command).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BotDebug {
    pub id: u8,
    pub role: &'static str,
    pub mechanical_skill: f32,
    pub tactical_intelligence: f32,
    pub intent: &'static str,
    pub reasons: Vec<&'static str>,
    pub destination: Option<[f32; 3]>,
    pub path_nodes: usize,
    pub target: Option<u8>,
    pub last_known: Option<(u8, [f32; 3], f32)>,
    pub reaction_ms: Option<f32>,
    pub contacts: usize,
    pub stuck_level: u8,
    pub navigation_blocks: u32,
}

#[derive(Debug, Clone)]
pub struct BotBrain {
    pub id: PlayerId,
    rng: DetRng,
    pub tuning: BotTuning,
    pub skill: Skill,
    slot: u8,
    pub mem: Memory,
    aim: Aim,
    nav: Nav,
    pub intent: Intent,
    reasons: [&'static str; 3],
    intent_since: f64,
    trig: Trigger,
    look: Option<Vec3>,
    look_since: f64,
    look_away_until: f64,
    nade: Option<NadePlan>,
    utility_used: u8,
    round: u16,
    alive: bool,
    last_health: i32,
    last_flash: f32,
    callouts_seen: f64,
    pub outbox: Outbox,
    /// Path searches this bot may still run this tick (shared budget set by
    /// the simulation, so a wave of replans never stalls one tick).
    pub path_tokens: u8,
    /// The current intent just ended: decide again on the next tick.
    redecide: bool,
    hold_spot: Option<Vec3>,
    hold_watch: Option<Vec3>,
    stage: [Option<Vec3>; 2],
    roam: Option<(Vec3, f64)>,
    site: u8,
    wait_since: Option<f64>,
    peek: Option<(f64, i8, u8)>,
}

fn disc(rng: &mut DetRng, r: f32) -> Vec3 {
    let a = rng.range_f32(0.0, std::f32::consts::TAU);
    let d = r * rng.next_f32().sqrt();
    Vec3::new(a.det_cos() * d, 0.0, a.det_sin() * d)
}

fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

impl BotBrain {
    /// `slot`: index of the bot in its team (role assignment).
    pub fn new(id: PlayerId, seed: u64, tuning: BotTuning, slot: u8) -> BotBrain {
        let mut rng = DetRng::for_key(seed, 0xB07, id.0 as u64);
        let skill = Skill::new(&tuning, id, slot, &mut rng);
        let site = rng.below(2) as u8;
        BotBrain {
            id,
            rng,
            tuning,
            skill,
            slot,
            mem: Memory::default(),
            aim: Aim::default(),
            nav: Nav::default(),
            intent: Intent::Idle,
            reasons: ["", "", ""],
            intent_since: 0.0,
            trig: Trigger::default(),
            look: None,
            look_since: 0.0,
            look_away_until: 0.0,
            nade: None,
            utility_used: 0,
            round: u16::MAX,
            alive: false,
            last_health: 100,
            last_flash: 0.0,
            callouts_seen: 0.0,
            outbox: Outbox::default(),
            path_tokens: 0,
            redecide: false,
            hold_spot: None,
            hold_watch: None,
            stage: [None; 2],
            roam: None,
            site,
            wait_since: None,
            peek: None,
        }
    }

    /// Changes the tuning (admin command); the personality draw is kept stable.
    pub fn retune(&mut self, tuning: BotTuning, seed: u64) {
        let mut rng = DetRng::for_key(seed, 0xB08, self.id.0 as u64);
        self.tuning = tuning;
        self.skill = Skill::new(&tuning, self.id, self.slot, &mut rng);
    }

    pub fn role(&self) -> Role {
        self.skill.role
    }

    pub fn debug(&self, now: f64) -> BotDebug {
        let v = |p: Vec3| [p.x, p.y, p.z];
        let lead = self
            .mem
            .contacts
            .iter()
            .max_by(|a, b| a.confidence.total_cmp(&b.confidence));
        BotDebug {
            id: self.id.0,
            role: self.skill.role.name(),
            mechanical_skill: self.skill.mech,
            tactical_intelligence: self.skill.tact,
            intent: self.intent.name(),
            reasons: self
                .reasons
                .iter()
                .copied()
                .filter(|r| !r.is_empty())
                .collect(),
            destination: self.nav.dest.map(v),
            path_nodes: self.nav.path.len(),
            target: self.aim.target.map(|t| t.0),
            last_known: lead.map(|c| (c.id.0, v(c.pos), c.confidence)),
            reaction_ms: self
                .aim
                .target
                .and_then(|t| self.mem.get(t))
                .map(|c| c.reaction * 1000.0)
                .filter(|_| now >= 0.0),
            contacts: self.mem.contacts.len(),
            stuck_level: self.nav.stuck,
            navigation_blocks: self.nav.blocks,
        }
    }

    fn enemy_of(sim: &Sim, me: &Player, o: &Player) -> bool {
        o.id != me.id
            && o.alive
            && (sim.mode() == Mode::Deathmatch || (o.team != me.team && o.team.is_playing()))
    }

    fn command(sim: &Sim, me: &Player, buttons: Buttons, view: ViewAngles, select: u8) -> UserCmd {
        // Reload is edge-triggered: tap it like a player, never hold it
        // (a held key pressed during a deploy would never start the reload).
        let last = &me.last_cmd;
        let before = last.events.last().map_or(last.buttons_start, |e| e.buttons);
        let held = before.has(Buttons::RELOAD);
        let buttons = buttons.with(Buttons::RELOAD, buttons.has(Buttons::RELOAD) && !held);
        // Like a real client: the tick starts with the previous state and a
        // change is an event inside the tick (presses are edge-detected).
        let events = if buttons == before {
            Vec::new()
        } else {
            vec![ButtonEvent {
                frac: 1,
                buttons,
                view: me.view,
            }]
        };
        UserCmd {
            tick: sim.tick,
            buttons_start: before,
            view_start: me.view,
            view_end: view.normalized(),
            events,
            weapon_select: select,
            view_time: SimTime::new(sim.tick, 0.0),
        }
    }

    /// Movement keys toward `dir` (world, horizontal) relative to the view yaw.
    fn move_keys(view: ViewAngles, dir: Vec3) -> Buttons {
        let mut b = Buttons(0);
        let d = flat(dir).normalize_or_zero();
        if d == Vec3::ZERO {
            return b;
        }
        let f = view.forward_flat().dot(d);
        let r = view.right_flat().dot(d);
        if f > 0.38 {
            b = b.with(Buttons::FORWARD, true);
        } else if f < -0.38 {
            b = b.with(Buttons::BACK, true);
        }
        if r > 0.38 {
            b = b.with(Buttons::RIGHT, true);
        } else if r < -0.38 {
            b = b.with(Buttons::LEFT, true);
        }
        b
    }

    fn wanted_slot(me: &Player) -> Slot {
        if me.inv.primary.is_some() {
            Slot::Primary
        } else if me.inv.secondary.is_some() {
            Slot::Secondary
        } else {
            Slot::Melee
        }
    }

    fn slot_key(s: Slot) -> u8 {
        match s {
            Slot::Primary => 1,
            Slot::Secondary => 2,
            Slot::Melee => 3,
            Slot::Grenade => 4,
            Slot::Bomb => 5,
        }
    }

    fn mag(me: &Player) -> Option<(u16, u16, u16)> {
        let slot = me.active;
        let g = match slot {
            Slot::Primary => me.inv.primary.as_ref(),
            Slot::Secondary => me.inv.secondary.as_ref(),
            _ => None,
        }?;
        Some((g.1.mag, g.1.reserve, 0))
    }

    fn mag_frac(sim: &Sim, me: &Player) -> f32 {
        let Some((mag, _, _)) = Self::mag(me) else {
            return 1.0;
        };
        let size = me
            .active_def(&sim.data.catalog)
            .map(|d| d.mag_size)
            .unwrap_or(1)
            .max(1);
        mag as f32 / size as f32
    }

    /// Forgets the current life (memory, plan, aim): respawn or scenario reset.
    pub fn reset_life(&mut self) {
        self.aim.disengage();
        self.nav.path.clear();
        self.nav.dest = None;
        self.nav.stuck = 0;
        self.nade = None;
        self.intent = Intent::Idle;
        self.trig = Trigger::default();
        self.peek = None;
        self.wait_since = None;
        self.mem.clear();
        self.hold_spot = None;
        self.hold_watch = None;
    }

    fn site_center(sim: &Sim, i: usize) -> Option<Vec3> {
        sim.level
            .def
            .bomb_sites
            .get(i)
            .map(|z| z.aabb().center() - Vec3::Y * (z.aabb().half_extents().y - 1.0))
    }

    fn spawn_center(sim: &Sim, team: Team) -> Option<Vec3> {
        let pts: Vec<Vec3> = sim
            .level
            .def
            .spawns
            .iter()
            .filter(|s| s.team == team)
            .map(|s| s.pos)
            .collect();
        if pts.is_empty() {
            return None;
        }
        Some(pts.iter().copied().sum::<Vec3>() / pts.len() as f32)
    }

    /// Point on the attackers' route ~800 units before the site (staging).
    fn stage_point(&mut self, sim: &Sim, site: usize) -> Option<Vec3> {
        if let Some(p) = self.stage.get(site).copied().flatten() {
            return Some(p);
        }
        let c = Self::site_center(sim, site)?;
        let from = Self::spawn_center(sim, Team::Attack)?;
        if self.path_tokens == 0 {
            return None;
        }
        self.path_tokens -= 1;
        let path = sim.level.nav.path(from, c)?;
        let mut acc = 0.0;
        let mut pick = *path.first()?;
        for w in path.windows(2).rev() {
            acc += w[0].distance(w[1]);
            pick = w[0];
            if acc > 800.0 {
                break;
            }
        }
        if site < 2 {
            self.stage[site] = Some(pick);
        }
        Some(pick)
    }

    fn alive_count(sim: &Sim, team: Team) -> usize {
        sim.iter_players()
            .filter(|p| p.alive && p.team == team)
            .count()
    }

    // ------------------------------------------------------------------ think

    pub fn think(&mut self, sim: &Sim) -> Option<UserCmd> {
        let me = sim.player(self.id)?;
        if !me.alive || !me.team.is_playing() {
            if self.alive {
                self.reset_life();
            }
            self.alive = false;
            return None;
        }
        let now = sim.now();
        if !self.alive {
            self.reset_life();
            self.alive = true;
            self.last_health = me.health;
            self.mem = Memory::default();
            self.callouts_seen = now;
        }
        if sim.rules.round != self.round {
            self.round = sim.rules.round;
            self.utility_used = 0;
            self.hold_spot = None;
            self.hold_watch = None;
            self.roam = None;
            self.wait_since = None;
            self.mem.clear();
            self.site = self.rng.below(2) as u8;
        }
        let dt = sim.dt() as f32;
        let tick = sim.tick;
        let phase = self.id.0 as u32;
        let flash = me.flash_alpha(now);
        let hurt = me.health < self.last_health;
        let flashed_now = flash > self.last_flash + 0.3;
        self.last_health = me.health;
        self.last_flash = flash;

        let frozen = sim.mode().has_rounds() && sim.rules.players_frozen();
        let mut critical = hurt || flashed_now || std::mem::take(&mut self.redecide);
        if !frozen && ((tick + phase).is_multiple_of(PERCEPTION_DIV) || critical) {
            let holding = matches!(self.intent, Intent::Hold(_) | Intent::Regroup(_))
                && me.mv.horizontal_speed() < 40.0;
            let before = self.mem.contacts.iter().filter(|c| c.spotted).count();
            perception::perceive(
                &mut self.mem,
                sim,
                me,
                &self.skill,
                &mut self.rng,
                now,
                holding,
                |o| Self::enemy_of(sim, me, o),
            );
            let after = self.mem.contacts.iter().filter(|c| c.spotted).count();
            critical |= after > before;
            self.ingest_board(sim, me, now);
            self.publish(sim, me, now);
        }
        // A reaction delay elapsing is also a trigger.
        if !matches!(self.intent, Intent::Engage(_))
            && self
                .mem
                .contacts
                .iter()
                .any(|c| c.actionable(now) && now - c.react_at < dt as f64 * 1.5)
        {
            critical = true;
        }
        if !frozen && (tick + phase * 3).is_multiple_of(DECISION_DIV) || critical {
            self.decide(sim, me, now);
        }
        if (tick + phase * 7).is_multiple_of(TEAM_DIV) {
            self.team_plan(sim, me, now);
        }
        if frozen {
            let select = Self::slot_key(Self::wanted_slot(me));
            let select = if me.active == Self::wanted_slot(me) {
                0
            } else {
                select
            };
            return Some(Self::command(sim, me, Buttons(0), me.view, select));
        }
        Some(self.execute(sim, me, now, dt))
    }

    // ------------------------------------------------------------------ team

    fn board<'a>(sim: &'a Sim, me: &Player) -> Option<&'a TeamBoard> {
        if sim.mode() == Mode::Deathmatch {
            return None;
        }
        sim.bot_boards.get(me.team as usize)
    }

    fn ingest_board(&mut self, sim: &Sim, me: &Player, now: f64) {
        let Some(b) = Self::board(sim, me) else {
            return;
        };
        let since = self.callouts_seen;
        for c in b.delivered(self.id, since, now) {
            let conf = 0.35 + 0.25 * self.skill.team;
            self.mem.told(c.enemy, c.pos, conf, now, c.error);
        }
        for d in &b.deaths {
            if d.1 > since && d.1 <= now {
                self.mem.add_danger(d.0, now);
            }
        }
        self.callouts_seen = now;
    }

    fn publish(&mut self, sim: &Sim, me: &Player, now: f64) {
        if sim.mode() == Mode::Deathmatch {
            return;
        }
        let team = self.skill.team;
        for i in 0..self.mem.contacts.len() {
            let c = self.mem.contacts[i];
            if !(c.visible && c.spotted) || now - c.called < 2.5 {
                continue;
            }
            self.mem.contacts[i].called = now;
            if !self.rng.chance(0.3 + 0.7 * team) {
                continue;
            }
            let delay = self.rng.range_f32(0.45, 1.1) as f64 - 0.25 * team as f64;
            let error = 90.0 + 0.04 * c.pos.distance(me.mv.origin);
            let pos = c.pos + disc(&mut self.rng, error);
            self.outbox.callouts.push(Callout {
                enemy: c.id,
                pos,
                error,
                deliver_at: now + delay.max(0.3),
                from: self.id,
            });
        }
    }

    /// 1 Hz: attack site plan / execute call, defense pressure call.
    fn team_plan(&mut self, sim: &Sim, me: &Player, now: f64) {
        if sim.mode() != Mode::Competitive || sim.rules.phase != Phase::Live {
            return;
        }
        let Some(b) = Self::board(sim, me) else {
            return;
        };
        let bots_alive: Vec<&Player> = sim
            .iter_players()
            .filter(|p| {
                p.alive && p.team == me.team && (p.id == self.id || sim.bots.contains_key(&p.id))
            })
            .collect();
        let leader = bots_alive.iter().map(|p| p.id).min();
        let left = sim.rules.time_left(now);
        match me.team {
            Team::Attack => {
                if leader != Some(self.id) && leader.is_some() {
                    return;
                }
                let n_sites = sim.level.def.bomb_sites.len().max(1);
                let known_at = |mem: &Memory, s: usize| {
                    Self::site_center(sim, s).map_or(0, |c| {
                        mem.contacts
                            .iter()
                            .filter(|k| k.confidence > 0.3 && k.pos.distance(c) < 1100.0)
                            .count()
                    })
                };
                match b.plan_site {
                    None => {
                        let s = if n_sites > 1 && self.rng.chance(0.5) {
                            1
                        } else {
                            0
                        };
                        self.outbox.plan_site = Some(s as u8);
                    }
                    Some(s) if !b.execute && n_sites > 1 => {
                        // Rotate if the plan site looks stacked and time allows.
                        let here = known_at(&self.mem, s as usize);
                        let there = known_at(&self.mem, 1 - s as usize);
                        if here >= 2
                            && here > there
                            && left > 45.0
                            && self.rng.chance(self.skill.tact)
                        {
                            self.outbox.plan_site = Some(1 - s);
                        }
                    }
                    _ => {}
                }
                if !b.execute {
                    let site = b.plan_site.unwrap_or(0) as usize;
                    let stage = self.stage_point(sim, site);
                    let near = stage.map_or(0, |st| {
                        bots_alive
                            .iter()
                            .filter(|p| p.mv.origin.distance(st) < 600.0)
                            .count()
                    });
                    let need = bots_alive.len().clamp(1, 3);
                    if near >= need || left < 55.0 {
                        self.outbox.execute = true;
                    }
                }
            }
            Team::Defense => {
                for s in 0..sim.level.def.bomb_sites.len().min(2) {
                    let Some(c) = Self::site_center(sim, s) else {
                        continue;
                    };
                    let n = self
                        .mem
                        .contacts
                        .iter()
                        .filter(|k| k.confidence > 0.4 && k.pos.distance(c) < 1300.0)
                        .count();
                    if n >= 2 {
                        self.outbox.pressure = Some((s as u8, now));
                    }
                }
            }
            Team::Spectator => {}
        }
    }

    // ------------------------------------------------------------------ decisions

    #[allow(clippy::too_many_lines)]
    fn decide(&mut self, sim: &Sim, me: &Player, now: f64) {
        let cfg = &sim.data.movement;
        let eye = me.mv.eye(cfg);
        let fwd = me.view.forward();
        let s = self.skill;
        let hp = me.health as f32 / 100.0;
        let mag_frac = Self::mag_frac(sim, me);
        let reserve = Self::mag(me).map_or(0, |m| m.1);
        let reloading = me.hand.reload_until.is_some_and(|t| t > now);
        let visible = self.mem.visible_count();
        let allies_near = sim
            .iter_players()
            .filter(|p| {
                p.alive
                    && p.id != me.id
                    && p.team == me.team
                    && p.mv.origin.distance(me.mv.origin) < 900.0
            })
            .count()
            * (sim.mode() != Mode::Deathmatch) as usize;
        let blind = me.flash_alpha(now);
        let has_secondary = me.inv.secondary.as_ref().is_some_and(|g| g.1.mag > 0);
        let my_sniper = me
            .active_def(&sim.data.catalog)
            .is_some_and(|d| !d.zoom.levels.is_empty());

        let mut cands: Vec<(Intent, f32, [&'static str; 3])> = Vec::with_capacity(8);

        // Duels.
        if let Some(t) = self.mem.best_target(now, eye, fwd).copied() {
            let dist = t.pos.distance(me.mv.origin);
            let mut e = 0.62 + 0.25 * s.aggr + 0.12 * hp - 0.12 * (visible as f32 - 1.0).max(0.0)
                + 0.08 * (allies_near > 0) as u8 as f32;
            if mag_frac <= 0.0 && !has_secondary {
                e -= 0.6;
            }
            let low_far = mag_frac < 0.2 && reserve > 0 && dist > 900.0;
            if low_far {
                e -= 0.3;
            }
            // Long static duel: change angle instead of standing there.
            let stalemate =
                matches!(self.intent, Intent::Engage(_)) && now - self.intent_since > 5.0;
            if stalemate {
                e -= 0.15 + 0.25 * s.tact;
            }
            cands.push((Intent::Engage(t.id), e, ["enemy visible", "", ""]));
            let mut r = 0.0;
            let mut why = ["", "", ""];
            if hp < 0.4 {
                r += 0.3;
                why[0] = "low health";
            }
            if visible >= 2 && allies_near == 0 {
                r += 0.3;
                why[1] = "outnumbered";
            }
            if mag_frac < 0.12 && reserve > 0 && !has_secondary {
                r += 0.5;
                why[2] = "empty magazine";
            } else if low_far {
                r += 0.45;
                why[2] = "reload behind cover";
            }
            if stalemate {
                r += 0.4;
                why[0] = "stalemate, change angle";
            }
            if t.sniper && dist > 1300.0 && !my_sniper {
                r += 0.25;
                why[1] = "refuse sniper duel";
            }
            r += 0.4 * blind;
            let r = r * (0.3 + 0.7 * s.tact) - s.traits.risk * 0.3;
            if r > 0.35
                && let Some(c) = self.find_cover(sim, me, t.pos)
            {
                cands.push((Intent::Cover(c), r + 0.3, why));
            }
        } else if blind > 0.6 && s.tact > 0.4 {
            // Blind with an enemy probably around: back off.
            if let Some(l) = self.mem.best_lead(0.3).copied()
                && let Some(c) = self.find_cover(sim, me, l.pos)
            {
                cands.push((Intent::Cover(c), 0.8, ["flashed", "", ""]));
            }
        }

        // Leads (heard, told, lost from sight).
        let lead = self.mem.best_lead(0.25).copied();
        if let Some(l) = lead {
            let dist = l.pos.distance(me.mv.origin);
            let mut h =
                0.25 + 0.4 * s.aggr * l.confidence + 0.15 * (s.role == Role::Entry) as u8 as f32
                    - 0.35 * (hp < 0.4) as u8 as f32;
            if dist > 2200.0 {
                h -= 0.2;
            }
            if l.sniper && s.tact > 0.5 {
                h -= 0.15;
            }
            cands.push((Intent::Hunt(l.pos), h, ["enemy believed there", "", ""]));
            // Pop flash before taking the fight.
            if self.has_grenade(sim, me, GrenadeKind::Flash)
                && (350.0..1000.0).contains(&dist)
                && self.utility_used < 2
                && self.rng.chance(s.tact * s.traits.utility)
                && l.confidence > 0.4
            {
                cands.push((
                    Intent::Utility,
                    0.5 + 0.2 * s.tact,
                    ["flash before peek", "", ""],
                ));
                self.plan_nade(sim, me, GrenadeKind::Flash, l.pos + Vec3::Y * 120.0, now);
            }
            // Area denial when they are coming.
            for k in [GrenadeKind::Molotov, GrenadeKind::He] {
                if self.has_grenade(sim, me, k)
                    && (400.0..1300.0).contains(&dist)
                    && self.utility_used < 2
                    && self.mem.known(0.35) >= 2
                    && self.rng.chance(s.tact * s.traits.utility * 0.6)
                {
                    cands.push((Intent::Utility, 0.55, ["deny area", "", ""]));
                    self.plan_nade(sim, me, k, l.pos, now);
                    break;
                }
            }
        }

        // Reload when relatively safe.
        if mag_frac < 0.35 && reserve > 0 && !reloading && visible == 0 {
            let threat =
                lead.is_some_and(|l| l.confidence > 0.5 && l.pos.distance(me.mv.origin) < 1000.0);
            let r = 0.35 + 0.5 * (1.0 - mag_frac) - 0.35 * threat as u8 as f32 * s.tact;
            cands.push((
                Intent::Reload,
                r,
                ["magazine low", if threat { "threat near" } else { "" }, ""],
            ));
            if threat
                && s.tact > 0.5
                && let Some(l) = lead
                && let Some(c) = self.find_cover(sim, me, l.pos)
            {
                cands.push((Intent::Cover(c), 0.62, ["reload behind cover", "", ""]));
            }
        }

        // Teammate fighting: trade or support.
        if let Some(b) = Self::board(sim, me) {
            let fight = b
                .fights
                .iter()
                .filter(|f| f.ally != self.id && now - f.at < 1.0)
                .min_by(|a, b| {
                    a.pos
                        .distance(me.mv.origin)
                        .total_cmp(&b.pos.distance(me.mv.origin))
                });
            if let Some(f) = fight {
                let d = f.pos.distance(me.mv.origin);
                if d < 1600.0 && d > 150.0 {
                    let sc = 0.3 + 0.45 * s.team - d / 6000.0;
                    let toward = f.pos + flat(f.threat - f.pos).normalize_or_zero() * 120.0;
                    cands.push((Intent::Support(toward), sc, ["ally fighting", "trade", ""]));
                }
            }
        }

        self.objective_candidates(sim, me, now, &mut cands);

        let mut best = (Intent::Idle, 0.0f32, ["no plan", "", ""]);
        for (i, mut sc, why) in cands {
            if i.same_kind(&self.intent) {
                sc += 0.08;
            }
            if sc > best.1 {
                best = (i, sc, why);
            }
        }
        if !best.0.same_kind(&self.intent) {
            self.intent_since = now;
            if !matches!(best.0, Intent::Engage(_)) {
                self.aim.disengage();
            }
        }
        if !matches!(best.0, Intent::Utility) && !matches!(self.intent, Intent::Utility) {
            // A grenade plan is only kept if selected.
            if !matches!(best.0, Intent::Utility) {
                self.nade = None;
            }
        }
        self.intent = best.0;
        self.reasons = best.2;
        if !matches!(self.intent, Intent::Engage(_)) {
            self.look = self.pick_look(sim, me, now);
        }
    }

    fn objective_candidates(
        &mut self,
        sim: &Sim,
        me: &Player,
        now: f64,
        cands: &mut Vec<(Intent, f32, [&'static str; 3])>,
    ) {
        let s = self.skill;
        let obj = s.traits.objective;
        match sim.mode() {
            Mode::Deathmatch | Mode::Duel | Mode::Training => {
                cands.push((Intent::Objective, 0.3, ["roam", "", ""]));
            }
            Mode::Competitive => {
                let left = sim.rules.time_left(now) as f32;
                let in_site = sim
                    .level
                    .def
                    .bomb_sites
                    .iter()
                    .any(|z| z.aabb().contains(me.mv.origin + Vec3::Y));
                let visible = self.mem.visible_count();
                let carrying = me.inv.bomb && sim.bomb == BombState::Carried(me.id);
                match (&sim.bomb, me.team) {
                    (
                        BombState::Planted {
                            pos, explode_at, ..
                        },
                        Team::Attack,
                    ) => {
                        let _ = explode_at;
                        let spot = self.post_plant_spot(sim, *pos);
                        cands.push((
                            Intent::Hold(spot),
                            0.55 + 0.25 * s.tact,
                            ["post-plant", "play the bomb", ""],
                        ));
                    }
                    (BombState::Planted { pos, .. }, Team::Defense) => {
                        let bomb_left = sim.bomb_time_left().unwrap_or(0.0) as f32;
                        let bc = &sim.rules.cfg.bomb;
                        let defuse = if me.defuse_kit {
                            bc.defuse_time_kit
                        } else {
                            bc.defuse_time
                        };
                        let dist = pos.distance(me.mv.origin);
                        let travel = dist / 220.0;
                        let allies = Self::alive_count(sim, Team::Defense);
                        let enemies = Self::alive_count(sim, Team::Attack);
                        let hopeless = bomb_left < travel + defuse - 0.5
                            || (allies == 1 && enemies >= 3 && bomb_left < 22.0);
                        if hopeless {
                            let away =
                                Self::spawn_center(sim, Team::Defense).unwrap_or(me.mv.origin);
                            cands.push((
                                Intent::Save(away),
                                0.3 + 0.6 * s.tact,
                                ["round lost", "save weapon", ""],
                            ));
                        }
                        if dist < bc.defuse_range && (visible == 0 || bomb_left < defuse + 1.0) {
                            cands.push((Intent::Defuse, 0.9, ["defuse", "", ""]));
                        }
                        let near_allies = sim
                            .iter_players()
                            .filter(|p| {
                                p.alive
                                    && p.team == me.team
                                    && p.id != me.id
                                    && p.mv.origin.distance(*pos) < dist + 400.0
                                    && p.mv.origin.distance(me.mv.origin) < 700.0
                            })
                            .count();
                        let can_wait = bomb_left > travel + defuse + 8.0;
                        if can_wait
                            && allies > 1
                            && near_allies == 0
                            && dist < 1600.0
                            && dist > 700.0
                            && s.team > 0.4
                        {
                            cands.push((
                                Intent::Regroup(me.mv.origin),
                                0.45 + 0.3 * s.team,
                                ["retake", "wait for teammates", ""],
                            ));
                        }
                        cands.push((Intent::Objective, 0.5 + 0.2 * obj, ["retake", "", ""]));
                    }
                    (_, Team::Attack) => {
                        if carrying && in_site && visible == 0 {
                            cands.push((Intent::Plant, 0.95, ["plant", "site clear", ""]));
                        }
                        let pressure = if left < 40.0 { 0.3 } else { 0.0 };
                        cands.push((
                            Intent::Objective,
                            0.4 + 0.2 * obj + pressure,
                            [
                                "take site",
                                if pressure > 0.0 {
                                    "time running out"
                                } else {
                                    ""
                                },
                                "",
                            ],
                        ));
                        // Utility on the execute.
                        if let Some(b) = Self::board(sim, me)
                            && b.execute
                            && self.utility_used == 0
                            && let Some(site) =
                                Self::site_center(sim, b.plan_site.unwrap_or(0) as usize)
                        {
                            let d = site.distance(me.mv.origin);
                            if (500.0..1300.0).contains(&d) {
                                let stage = self
                                    .stage_point(sim, b.plan_site.unwrap_or(0) as usize)
                                    .unwrap_or(me.mv.origin);
                                let deep = site + flat(site - stage).normalize_or_zero() * 250.0;
                                let pick = if s.role == Role::Entry {
                                    Some((GrenadeKind::Flash, site + Vec3::Y * 150.0))
                                } else {
                                    Some((GrenadeKind::Smoke, deep))
                                };
                                if let Some((k, at)) = pick
                                    && self.has_grenade(sim, me, k)
                                    && self.rng.chance(0.3 + 0.7 * s.tact * s.traits.utility)
                                {
                                    self.plan_nade(sim, me, k, at, now);
                                    cands.push((
                                        Intent::Utility,
                                        0.75,
                                        ["execute utility", "", ""],
                                    ));
                                }
                            }
                        }
                    }
                    (_, Team::Defense) => {
                        let spot = self.defense_spot(sim, me);
                        cands.push((
                            Intent::Hold(spot),
                            0.45 + 0.25 * (s.role == Role::Anchor) as u8 as f32 + 0.1 * s.tact,
                            ["hold site", "", ""],
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Defender position: assigned site (rotations on team pressure calls),
    /// spot spread away from teammates' spots.
    fn defense_spot(&mut self, sim: &Sim, me: &Player) -> Vec3 {
        let n_sites = sim.level.def.bomb_sites.len();
        if n_sites == 0 {
            return me.mv.origin;
        }
        let mut site = (self.slot as usize) % n_sites;
        if let Some(b) = Self::board(sim, me)
            && let Some((p, t)) = b.pressure
            && sim.now() - t < 15.0
            && (p as usize) < n_sites
            && site != p as usize
            && self.skill.role != Role::Anchor
            && (self.slot % 2 == 1 || self.skill.role == Role::Lurker)
        {
            site = p as usize;
            self.reasons[1] = "rotate on call";
        }
        if self.site as usize != site {
            self.site = site as u8;
            self.hold_spot = None;
        }
        if let Some(p) = self.hold_spot {
            return p;
        }
        let z = &sim.level.def.bomb_sites[site];
        let bb = z.aabb();
        let lo = bb.center() - bb.half_extents() - Vec3::new(250.0, 0.0, 250.0);
        let hi = bb.center() + bb.half_extents() + Vec3::new(250.0, 0.0, 250.0);
        let center = Self::site_center(sim, site).unwrap_or(me.mv.origin);
        let nav = &sim.level.nav;
        let mut best: Option<(f32, Vec3)> = None;
        for _ in 0..24 {
            if nav.is_empty() {
                break;
            }
            let n = nav.nodes[self.rng.below(nav.len() as u32) as usize];
            let n = if n.x >= lo.x && n.x <= hi.x && n.z >= lo.z && n.z <= hi.z {
                n
            } else {
                // Sample around the centre instead.
                let q = center + disc(&mut self.rng, 450.0);
                match nav.nearest(q) {
                    Some(i) => nav.nodes[i as usize],
                    None => continue,
                }
            };
            // Spread out: stay away from teammates.
            let crowd = sim
                .iter_players()
                .filter(|p| p.alive && p.team == me.team && p.id != me.id)
                .map(|p| p.mv.origin.distance(n))
                .fold(f32::MAX, f32::min);
            let wall = self.wall_close(sim, n);
            let score = crowd.min(600.0) / 600.0 + 0.5 * wall + self.rng.next_f32() * 0.3;
            if best.is_none_or(|b| score > b.0) {
                best = Some((score, n));
            }
        }
        let spot = best.map(|b| b.1).unwrap_or(center);
        self.hold_spot = Some(spot);
        self.hold_watch = self.stage_point(sim, site);
        spot
    }

    /// 1 when a wall is within reach of `p` (cover nearby), 0 in the open.
    fn wall_close(&self, sim: &Sim, p: Vec3) -> f32 {
        let eye = p + Vec3::Y * 50.0;
        let mut close = 0.0;
        for k in 0..4 {
            let a = k as f32 * std::f32::consts::FRAC_PI_2;
            let d = Vec3::new(a.det_cos(), 0.0, a.det_sin());
            let tr = sim
                .level
                .world
                .trace_ray(eye, eye + d * 120.0, TraceMask::Bullets);
            if tr.fraction < 1.0 {
                close += 0.25;
            }
        }
        (close * 2.0f32).min(1.0)
    }

    fn post_plant_spot(&mut self, sim: &Sim, bomb: Vec3) -> Vec3 {
        if let Some(p) = self.hold_spot
            && p.distance(bomb) < 1300.0
        {
            return p;
        }
        let nav = &sim.level.nav;
        let start = self.rng.below(8);
        let mut out = bomb;
        for k in 0..8 {
            let a = (start + k) as f32 * std::f32::consts::TAU / 8.0;
            let r = 500.0 + 300.0 * self.rng.next_f32();
            let q = bomb + Vec3::new(a.det_cos() * r, 0.0, a.det_sin() * r);
            let Some(i) = nav.nearest(q) else { continue };
            let n = nav.nodes[i as usize];
            if n.distance(bomb) > 350.0
                && sim
                    .level
                    .world
                    .line_of_sight(n + Vec3::Y * 60.0, bomb + Vec3::Y * 10.0)
            {
                out = n;
                break;
            }
        }
        self.hold_spot = Some(out);
        self.hold_watch = Some(bomb);
        out
    }

    /// Nearby nav point out of line of sight from `threat` (believed position).
    fn find_cover(&mut self, sim: &Sim, me: &Player, threat: Vec3) -> Option<Vec3> {
        let nav = &sim.level.nav;
        let eye_h = sim.data.movement.eye_height;
        let t = threat + Vec3::Y * eye_h;
        let mut best: Option<(f32, Vec3)> = None;
        let away = flat(me.mv.origin - threat).normalize_or_zero();
        for k in 0..10 {
            let a = k as f32 * std::f32::consts::TAU / 10.0;
            let r = 180.0 + 140.0 * (k % 3) as f32;
            let q = me.mv.origin + Vec3::new(a.det_cos() * r, 0.0, a.det_sin() * r);
            let Some(i) = nav.nearest(q) else { continue };
            let n = nav.nodes[i as usize];
            if sim.level.world.line_of_sight(n + Vec3::Y * eye_h, t) {
                continue;
            }
            let d = n.distance(me.mv.origin);
            let score = d - 120.0 * flat(n - me.mv.origin).normalize_or_zero().dot(away);
            if best.is_none_or(|b| score < b.0) {
                best = Some((score, n));
            }
        }
        best.map(|b| b.1)
    }

    // ------------------------------------------------------------------ crosshair placement

    /// Where to keep the crosshair when not fighting: a believed enemy
    /// position, otherwise the most dangerous unchecked angle (geometry only).
    fn pick_look(&mut self, sim: &Sim, me: &Player, now: f64) -> Option<Vec3> {
        let cfg = &sim.data.movement;
        let eye = me.mv.eye(cfg);
        let eye_h = cfg.eye_height;
        if let Some(l) = self.mem.best_lead(0.3)
            && l.pos.distance(me.mv.origin) < 2600.0
        {
            return Some(l.pos + Vec3::Y * eye_h);
        }
        // Heading: hold watch direction, or the way the bot moves.
        let heading = match self.intent {
            Intent::Hold(_) | Intent::Regroup(_) => self
                .hold_watch
                .map(|w| flat(w - me.mv.origin))
                .unwrap_or(me.view.forward_flat()),
            Intent::Support(p) => flat(p - me.mv.origin),
            _ => self
                .nav
                .path
                .get(2)
                .or(self.nav.path.first())
                .map(|n| flat(*n - me.mv.origin))
                .unwrap_or(me.view.forward_flat()),
        }
        .normalize_or(me.view.forward_flat());
        let base = forward_to_angles(heading).yaw;
        const N: usize = 11;
        let mut dist = [0.0f32; N];
        let mut dirs = [Vec3::ZERO; N];
        let len = 2000.0;
        for (i, (d, dir)) in dist.iter_mut().zip(dirs.iter_mut()).enumerate() {
            let yaw = base - 75.0 + 15.0 * i as f32;
            *dir = ViewAngles::new(0.0, yaw).forward();
            let tr = sim
                .level
                .world
                .trace_ray(eye, eye + *dir * len, TraceMask::Bullets);
            *d = tr.fraction * len;
        }
        let mut best: Option<(f32, Vec3)> = None;
        for i in 0..N - 1 {
            let (a, b) = (dist[i], dist[i + 1]);
            if (a - b).abs() < 250.0 {
                continue;
            }
            // Corner: just past the near edge, into the opening.
            let (near, far_dir) = if a < b {
                (a, dirs[i + 1])
            } else {
                (b, dirs[i])
            };
            let p = eye + far_dir * (near + 60.0);
            let center = 1.0 - ((i as f32 + 0.5) - (N as f32 - 1.0) / 2.0).abs() / (N as f32 / 2.0);
            let mut sc = (1.0 / (1.0 + near / 700.0)) * (0.5 + 0.5 * center);
            if self.mem.was_checked(p, now, 6.0) {
                sc *= 0.3;
            }
            if self.mem.danger.iter().any(|(d, _)| d.distance(p) < 500.0) {
                sc *= 1.4;
            }
            if best.is_none_or(|x| sc > x.0) {
                best = Some((sc, p));
            }
        }
        match best {
            Some((_, p)) => Some(Vec3::new(p.x, eye.y, p.z)),
            None => {
                // Open ground: look along the longest line in front.
                let (i, d) = dist[3..8]
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.total_cmp(b.1))
                    .map(|(i, d)| (i + 3, *d))?;
                Some(eye + dirs[i] * d.min(1200.0))
            }
        }
    }

    // ------------------------------------------------------------------ grenades

    fn has_grenade(&self, sim: &Sim, me: &Player, k: GrenadeKind) -> bool {
        me.inv
            .grenades
            .iter()
            .any(|g| sim.data.catalog.get(*g).grenade == Some(k))
    }

    fn plan_nade(&mut self, sim: &Sim, me: &Player, kind: GrenadeKind, target: Vec3, now: f64) {
        if self.nade.is_some() {
            return;
        }
        let _ = me;
        let _ = sim;
        // Lineups are knowledge (tactical), the throw is execution (mechanical).
        let e = 1.5
            + 5.0 * (1.0 - self.skill.tact)
            + 2.5 * (1.0 - self.skill.mech)
            + 3.0 * self.skill.err;
        self.nade = Some(NadePlan {
            kind,
            target,
            error: (self.rng.range_f32(-e, e) * 0.6, self.rng.range_f32(-e, e)),
            started: now,
            armed_at: None,
            last_select: -1.0,
        });
    }

    /// View angles that land a full-strength throw near `target` (no bounces).
    fn throw_angles(sim: &Sim, me: &Player, target: Vec3) -> ViewAngles {
        let eye = me.mv.eye(&sim.data.movement);
        let g = sim.data.movement.gravity * sim.cfg.grenades.gravity_scale;
        let speed = sim.cfg.grenades.throw_speed * 0.9;
        let d = target - eye;
        let horiz = flat(d).length();
        let yaw = forward_to_angles(flat(d)).yaw;
        let mut best = (f32::MAX, 10.0f32);
        let mut p = -30.0f32;
        while p <= 70.0 {
            // Same mapping as `throw_params`: view pitch → throw pitch.
            let tp = (10.0 + p * 100.0 / 90.0).clamp(-89.0, 89.0).to_radians();
            let vy = speed * tp.det_sin();
            let vh = (speed * tp.det_cos()).max(1.0);
            // Height when the grenade reaches the target's horizontal distance.
            let t = horiz / vh;
            let y = vy * t - 0.5 * g * t * t;
            // Prefer the flatter of equivalent throws (shorter flight).
            let err = (y - d.y).abs() + t * 4.0;
            if err < best.0 {
                best = (err, p);
            }
            p += 2.5;
        }
        ViewAngles::new(best.1, yaw)
    }

    /// Runs the grenade plan; `None` when finished or abandoned.
    fn exec_nade(&mut self, sim: &Sim, me: &Player, now: f64, dt: f32) -> Option<UserCmd> {
        let plan = self.nade?;
        if now - plan.started > 3.5
            || !self.has_grenade(sim, me, plan.kind) && plan.armed_at.is_none()
        {
            self.nade = None;
            return None;
        }
        let cat = &sim.data.catalog;
        let holding = me
            .active_def(cat)
            .and_then(|d| me.active_weapon().map(|w| (d, w)));
        let right = holding.is_some_and(|(_, w)| cat.get(w).grenade == Some(plan.kind))
            && me.active == Slot::Grenade;
        if !right {
            let mut select = 0;
            if now - plan.last_select > 0.35 {
                select = 4;
                if let Some(p) = self.nade.as_mut() {
                    p.last_select = now;
                }
            }
            let view = self
                .aim
                .step(me.view, me.view, dt, &self.skill, &mut self.rng, false);
            return Some(Self::command(sim, me, Buttons(0), view, select));
        }
        let mut goal = Self::throw_angles(sim, me, plan.target);
        goal = ViewAngles::new(goal.pitch + plan.error.0, goal.yaw + plan.error.1);
        let view = self
            .aim
            .step(me.view, goal, dt, &self.skill, &mut self.rng, false);
        let ready = me.hand.deploy_until <= now && angle_between(view, goal) < 2.0;
        let mut b = Buttons(0);
        match plan.armed_at {
            None if ready => {
                b = b.with(Buttons::ATTACK, true);
                if let Some(p) = self.nade.as_mut() {
                    p.armed_at = Some(now);
                }
            }
            None => {}
            Some(t) if now - t < 0.15 => b = b.with(Buttons::ATTACK, true),
            Some(_) => {
                // Released: thrown.
                self.utility_used += 1;
                self.nade = None;
                if plan.kind == GrenadeKind::Flash
                    && plan.target.distance(me.mv.origin) < 900.0
                    && self.rng.chance(self.skill.tact)
                {
                    self.look_away_until = now + 1.1;
                }
                self.finish_intent();
            }
        }
        Some(Self::command(sim, me, b, view, 0))
    }

    // ------------------------------------------------------------------ execution

    fn finish_intent(&mut self) {
        self.intent = Intent::Idle;
        self.reasons = ["intent finished", "", ""];
        self.redecide = true;
    }

    fn execute(&mut self, sim: &Sim, me: &Player, now: f64, dt: f32) -> UserCmd {
        let wanted = Self::wanted_slot(me);
        match self.intent {
            Intent::Engage(id) => {
                if let Some(cmd) = self.exec_engage(sim, me, id, now, dt) {
                    return cmd;
                }
                self.finish_intent();
                self.aim.disengage();
            }
            Intent::Utility => {
                if let Some(cmd) = self.exec_nade(sim, me, now, dt) {
                    return cmd;
                }
                self.finish_intent();
            }
            Intent::Plant => {
                let carrying = me.inv.bomb && sim.bomb == BombState::Carried(me.id);
                if carrying && me.mv.on_ground {
                    if me.active != Slot::Bomb {
                        return Self::command(sim, me, Buttons(0), me.view, 5);
                    }
                    return Self::command(sim, me, Buttons(Buttons::ATTACK), me.view, 0);
                }
            }
            Intent::Defuse => {
                if let BombState::Planted { pos, .. } = sim.bomb
                    && (me.mv.origin - pos).length() < sim.rules.cfg.bomb.defuse_range
                {
                    let eye = me.mv.eye(&sim.data.movement);
                    let view = self.aim.step(
                        me.view,
                        angles_to(eye, pos),
                        dt,
                        &self.skill,
                        &mut self.rng,
                        false,
                    );
                    return Self::command(sim, me, Buttons(Buttons::USE), view, 0);
                }
            }
            _ => {}
        }
        let mut select = 0u8;
        if me.active != wanted && me.active != Slot::Bomb && self.nade.is_none() {
            select = Self::slot_key(wanted);
        }

        // Destination and movement style.
        let stealth = self.skill.traits.stealth * self.skill.tact;
        let (dest, style, stop) = match self.intent {
            Intent::Hunt(p) => {
                let d = p.distance(me.mv.origin);
                let walk = d < 1300.0 && self.rng_fixed(0.2 + 0.6 * self.skill.tact);
                if d < 90.0 {
                    // Nothing there: the lead goes cold.
                    for c in &mut self.mem.contacts {
                        if !c.visible && c.pos.distance(p) < 200.0 + c.uncertainty {
                            c.confidence *= 0.3;
                        }
                    }
                    self.mem.mark_checked(p, now);
                }
                (Some(p), if walk { Style::Walk } else { Style::Run }, false)
            }
            Intent::Hold(p) => {
                let d = p.distance(me.mv.origin);
                (
                    Some(p),
                    if d < 400.0 { Style::Walk } else { Style::Run },
                    d < 40.0,
                )
            }
            Intent::Cover(p) => (Some(p), Style::Run, p.distance(me.mv.origin) < 30.0),
            Intent::Support(p) => (Some(p), Style::Run, p.distance(me.mv.origin) < 120.0),
            Intent::Regroup(p) => (Some(p), Style::Walk, true),
            Intent::Save(p) => (Some(p), Style::Run, false),
            Intent::Reload => (self.nav.dest, Style::Walk, self.nav.dest.is_none()),
            Intent::Objective | Intent::Idle | Intent::Plant | Intent::Defuse => {
                let (d, walk) = self.objective_dest(sim, me, now);
                let walk = walk || stealth > 0.5 && self.mem.known(0.3) == 0;
                (d, if walk { Style::Walk } else { Style::Run }, d.is_none())
            }
            Intent::Engage(_) | Intent::Utility => (self.nav.dest, Style::Run, false),
        };

        // Reload when calm (or in cover).
        let mut b = Buttons(0);
        let mag_frac = Self::mag_frac(sim, me);
        let reserve = Self::mag(me).map_or(0, |m| m.1);
        let reloading = me.hand.reload_until.is_some_and(|t| t > now);
        if !reloading
            && reserve > 0
            && (matches!(self.intent, Intent::Reload)
                || (matches!(self.intent, Intent::Cover(_)) && stop && mag_frac < 0.6)
                || (mag_frac < 0.5 && self.mem.visible_count() == 0 && self.mem.known(0.5) == 0))
        {
            b = b.with(Buttons::RELOAD, true);
        }

        let cfg = &sim.data.movement;
        let eye = me.mv.eye(cfg);
        let next = if stop {
            None
        } else {
            dest.and_then(|d| self.follow(sim, me, d, now))
        };

        // View: crosshair placement (decision) or path direction.
        let mut want = if now < self.look_away_until {
            ViewAngles::new(0.0, me.view.yaw + 180.0)
        } else if let Some(l) = self.look {
            angles_to(eye, l)
        } else if let Some(n) = next {
            let look = self.nav.path.get(3).copied().unwrap_or(n);
            let mut a = angles_to(eye, look + Vec3::Y * cfg.eye_height);
            a.pitch = a.pitch.clamp(-10.0, 10.0);
            a
        } else {
            me.view
        };
        want.pitch = want.pitch.clamp(-25.0, 25.0);
        if self.look.is_some() && angle_between(me.view, want) < 4.0 && now - self.look_since > 0.6
        {
            if let Some(l) = self.look {
                self.mem.mark_checked(l, now);
            }
            self.look_since = now;
        }
        let view = self
            .aim
            .step(me.view, want, dt, &self.skill, &mut self.rng, false);

        if let Some(n) = next {
            b = Buttons(b.0 | Self::move_keys(view, n - me.mv.origin).0);
            b = self.avoid_allies(sim, me, view, n, b, now);
            if style == Style::Walk {
                b = b.with(Buttons::WALK, true);
            }
            if now < self.nav.strafe_until {
                b = b
                    .with(
                        if self.nav.strafe_dir > 0 {
                            Buttons::RIGHT
                        } else {
                            Buttons::LEFT
                        },
                        true,
                    )
                    .with(Buttons::JUMP, true);
            }
            // Jump up ledges higher than a step.
            if n.y - me.mv.origin.y > 20.0 && flat(n - me.mv.origin).length() < 80.0 {
                b = b.with(Buttons::JUMP, true);
            }
        } else if me.mv.horizontal_speed() > 30.0 {
            b = Buttons(b.0 | Self::stop_keys(view, me.mv.velocity).0);
        }
        Self::command(sim, me, b, view, select)
    }

    /// Stable per-decision coin (so walking does not flicker every tick).
    fn rng_fixed(&self, p: f32) -> bool {
        let h = (self.intent_since * 977.0) as u64 ^ (self.id.0 as u64 * 0x9E37);
        ((h % 1000) as f32 / 1000.0) < p
    }

    fn objective_dest(&mut self, sim: &Sim, me: &Player, now: f64) -> (Option<Vec3>, bool) {
        let def = &sim.level.def;
        match sim.mode() {
            Mode::Deathmatch | Mode::Duel | Mode::Training => {
                // Roam spawn points (no knowledge of the enemies' positions).
                let pts = if def.dm_spawns.is_empty() {
                    &def.spawns
                } else {
                    &def.dm_spawns
                };
                let renew = self
                    .roam
                    .is_none_or(|(p, t)| p.distance(me.mv.origin) < 120.0 || now - t > 15.0);
                if renew && !pts.is_empty() {
                    let p = pts[self.rng.below(pts.len() as u32) as usize].pos;
                    self.roam = Some((p, now));
                }
                (self.roam.map(|r| r.0), false)
            }
            Mode::Competitive => match (&sim.bomb, me.team) {
                (BombState::Planted { pos, .. }, Team::Defense) => (Some(*pos), false),
                (BombState::Planted { pos, .. }, Team::Attack) => {
                    (Some(self.post_plant_spot(sim, *pos)), true)
                }
                (BombState::Dropped(pos), Team::Attack) => (Some(*pos), false),
                (_, Team::Attack) => {
                    let b = Self::board(sim, me);
                    let plan = b.and_then(|b| b.plan_site).unwrap_or(self.site) as usize;
                    let execute = b.is_some_and(|b| b.execute);
                    let left = sim.rules.time_left(now);
                    let carrier = matches!(sim.bomb, BombState::Carried(c) if c == me.id);
                    if !execute && left > 45.0 {
                        // Lurker plays the other site while the team stages.
                        let site = if self.skill.role == Role::Lurker
                            && def.bomb_sites.len() > 1
                            && !carrier
                        {
                            1 - plan.min(1)
                        } else {
                            plan
                        };
                        let st = self.stage_point(sim, site);
                        return (
                            st,
                            self.skill.tact > 0.5
                                && st.is_some_and(|s| s.distance(me.mv.origin) < 900.0),
                        );
                    }
                    let c = Self::site_center(sim, plan);
                    // Spread inside the site: carrier to the centre, others around.
                    let target = c.map(|c| {
                        if carrier {
                            c
                        } else {
                            let a = self.slot as f32 * 1.3;
                            c + Vec3::new(a.det_cos(), 0.0, a.det_sin()) * 220.0
                        }
                    });
                    (target, false)
                }
                (_, Team::Defense) => (Some(self.defense_spot(sim, me)), false),
                _ => (None, false),
            },
        }
    }

    /// Counter-strafe: press the keys opposite to the current velocity.
    fn stop_keys(view: ViewAngles, vel: Vec3) -> Buttons {
        let v = flat(vel);
        if v.length() < 30.0 {
            return Buttons(0);
        }
        Self::move_keys(view, -v)
    }

    /// Local avoidance of teammates (no blocking, no stacking in doors).
    fn avoid_allies(
        &mut self,
        sim: &Sim,
        me: &Player,
        view: ViewAngles,
        next: Vec3,
        b: Buttons,
        now: f64,
    ) -> Buttons {
        if now < self.nav.yield_until {
            return Buttons(0);
        }
        let dir = flat(next - me.mv.origin).normalize_or_zero();
        for o in sim.iter_players() {
            if o.id == me.id || !o.alive || o.team != me.team || sim.mode() == Mode::Deathmatch {
                continue;
            }
            let d = flat(o.mv.origin - me.mv.origin);
            let dist = d.length();
            if dist > 70.0 || dist < 1.0 {
                continue;
            }
            if dir.dot(d / dist) > 0.5 {
                // Lower id passes first; the other sidesteps or yields.
                if o.id.0 < me.id.0
                    && o.mv.horizontal_speed() < 60.0
                    && now - self.nav.progress_at > 0.4
                {
                    self.nav.yield_until = now + 0.3;
                    return Buttons(0);
                }
                let side = view.right_flat().dot(d) > 0.0;
                let mut out = Buttons(b.0 & !(Buttons::LEFT | Buttons::RIGHT));
                out = out.with(if side { Buttons::LEFT } else { Buttons::RIGHT }, true);
                return out;
            }
        }
        b
    }

    /// Path following with tactical cost, stuck recovery, no teleport.
    fn follow(&mut self, sim: &Sim, me: &Player, dest: Vec3, now: f64) -> Option<Vec3> {
        let dest = match self.nav.detour {
            Some((d, until)) if now < until => d,
            _ => {
                self.nav.detour = None;
                dest
            }
        };
        let tick = sim.tick;
        let changed = self.nav.dest.is_none_or(|d| d.distance(dest) > 96.0);
        let stale = now - self.nav.path_at > 3.0;
        let may_plan = (tick + self.id.0 as u32).is_multiple_of(NAV_DIV)
            || self.nav.path.is_empty() && changed;
        if may_plan && (changed || stale || self.nav.path.is_empty()) && self.path_tokens > 0 {
            self.path_tokens -= 1;
            let safe = self.skill.tact > 0.4
                && !(sim.mode() == Mode::Competitive && sim.rules.time_left(now) < 30.0)
                && !matches!(sim.bomb, BombState::Planted { .. } if me.team == Team::Defense);
            let dangers: Vec<(Vec3, f32)> = if safe {
                self.mem
                    .contacts
                    .iter()
                    .filter(|c| !c.visible && c.confidence > 0.3)
                    .map(|c| (c.pos, 3.0 * c.confidence))
                    .chain(self.mem.danger.iter().map(|d| (d.0, 1.5)))
                    // Danger at the destination is the point of going there.
                    .filter(|(p, _)| p.distance(dest) > 800.0)
                    .take(10)
                    .collect()
            } else {
                Vec::new()
            };
            let path = if dangers.is_empty() {
                sim.level.nav.path(me.mv.origin, dest)
            } else {
                // Bounded search: a costly detour falls back to the plain path.
                let cost = |p: Vec3| {
                    dangers
                        .iter()
                        .filter(|(d, _)| d.distance_squared(p) < 700.0 * 700.0)
                        .map(|(_, w)| *w)
                        .sum()
                };
                sim.level
                    .nav
                    .path_with_cost(me.mv.origin, dest, cost, 6_000)
                    .or_else(|| sim.level.nav.path(me.mv.origin, dest))
            };
            self.nav.path = path.unwrap_or_default();
            self.nav.dest = Some(dest);
            self.nav.path_at = now;
            if !self.nav.path.is_empty() {
                self.nav.path.remove(0);
            }
        }
        while let Some(n) = self.nav.path.first() {
            if flat(*n - me.mv.origin).length() < 24.0 {
                self.nav.path.remove(0);
            } else {
                break;
            }
        }
        // Stuck detection and escalation.
        if (me.mv.origin - self.nav.last_pos).length() > 20.0 {
            self.nav.last_pos = me.mv.origin;
            self.nav.progress_at = now;
            self.nav.stuck = 0;
        }
        let since = now - self.nav.progress_at;
        if !self.nav.path.is_empty() && now >= self.nav.yield_until {
            if since > 0.8 && self.nav.stuck == 0 {
                self.nav.stuck = 1;
                self.nav.blocks += 1;
                self.nav.path.clear();
                self.nav.path_at = -10.0;
            } else if since > 1.6 && self.nav.stuck == 1 {
                self.nav.stuck = 2;
                self.nav.strafe_until = now + 0.45;
                self.nav.strafe_dir = if self.rng.chance(0.5) { 1 } else { -1 };
            } else if since > 3.0 && self.nav.stuck == 2 {
                self.nav.stuck = 3;
                let q = me.mv.origin + disc(&mut self.rng, 450.0);
                if let Some(i) = sim.level.nav.nearest(q) {
                    self.nav.detour = Some((sim.level.nav.nodes[i as usize], now + 2.5));
                }
                self.nav.path.clear();
                self.nav.path_at = -10.0;
            } else if since > 6.0 {
                // Give up this destination for now.
                self.nav.stuck = 0;
                self.nav.progress_at = now;
                self.nav.dest = None;
                self.hold_spot = None;
                self.roam = None;
                self.finish_intent();
            }
        }
        self.nav.path.first().copied()
    }

    // ------------------------------------------------------------------ combat

    #[allow(clippy::too_many_lines)]
    fn exec_engage(
        &mut self,
        sim: &Sim,
        me: &Player,
        id: PlayerId,
        now: f64,
        dt: f32,
    ) -> Option<UserCmd> {
        let c = *self.mem.get(id)?;
        let cfg = &sim.data.movement;
        let cat = &sim.data.catalog;
        let eye = me.mv.eye(cfg);
        if !c.visible && now - c.updated > 0.4 {
            return None;
        }
        let dist = (c.point - eye).length();
        let s = self.skill;
        if self.aim.target != Some(id) {
            let travel = angle_between(me.view, angles_to(eye, c.point));
            self.aim.engage(id, &s, &mut self.rng, now, dist, travel);
            let sloppy = self.rng.chance((1.0 - s.strafe) * 0.35 + s.err * 0.25);
            self.trig = Trigger {
                shots0: me.stats.shots,
                hits0: me.stats.hits,
                impatience: (0.3 * s.aggr + 0.6 * s.err * (1.0 - s.tact)).clamp(0.0, 1.0),
                sloppy_until: if sloppy {
                    now + self.rng.range_f32(0.12, 0.35) as f64
                } else {
                    0.0
                },
                comp: (s.recoil_ctrl + self.rng.range_f32(-0.15, 0.15) * (0.5 + s.err))
                    .clamp(0.0, 1.0),
                wait_from: now,
                ..Trigger::default()
            };
        }
        self.outbox.fight = Some(Fight {
            ally: self.id,
            pos: me.mv.origin,
            threat: c.pos,
            at: now,
        });
        let point = if self.aim.aim_head && c.head_visible && dist > 250.0 {
            c.head
        } else {
            c.point
        };
        if c.visible {
            self.aim.observe(point, c.vel, now, &s);
        }
        let mut select = 0u8;
        let wanted = Self::wanted_slot(me);
        // Switching to the pistol is faster than reloading in a duel.
        let mag = Self::mag(me).map_or(1, |m| m.0);
        let has_pistol = me.inv.secondary.as_ref().is_some_and(|g| g.1.mag > 0);
        if mag == 0 && me.active == Slot::Primary && has_pistol && dist < 1400.0 {
            select = 2;
        } else if me.active != wanted
            && me.active != Slot::Bomb
            && !(me.active == Slot::Secondary && mag > 0)
            || (me.active == Slot::Bomb && me.planting_since.is_none())
        {
            select = Self::slot_key(wanted);
        }
        let target_pt = self.aim.predicted(now);
        let mut goal = angles_to(eye, target_pt);
        let true_goal = goal;
        let (op, oy) = self.aim.offset_now(now, &s);
        goal.pitch += op;
        goal.yaw += oy;
        // Pull against the recoil like a player (imperfectly).
        let mut recoil = (0.0, 0.0);
        if let Some(w) = me.active_weapon() {
            recoil = me.hand.recoil_now(cat.get(w), now);
            goal.pitch -= recoil.0 * self.trig.comp;
            goal.yaw -= recoil.1 * self.trig.comp;
        }
        let view = self.aim.step(me.view, goal, dt, &s, &mut self.rng, true);
        // Crosshair over the target, as the bot perceives it.
        let compensated = ViewAngles::new(
            true_goal.pitch - recoil.0 * self.trig.comp,
            true_goal.yaw - recoil.1 * self.trig.comp,
        );
        let err = angle_between(view, compensated);
        let def = me.active_def(cat);
        let melee = def.is_some_and(|d| d.kind == WeaponKind::Knife);
        let mut b;
        if melee {
            b = Self::move_keys(view, c.pos - me.mv.origin);
            if dist < 70.0 {
                b = b.with(Buttons::ATTACK, true);
            }
            return Some(Self::command(sim, me, b, view, select));
        }
        // Movement: counter-strafe (with skill-dependent timing), or keep
        // moving for a sloppy start.
        let speed = me.mv.horizontal_speed();
        if now < self.trig.sloppy_until {
            b = Self::move_keys(view, me.mv.velocity);
        } else if speed >= 30.0 {
            b = Self::stop_keys(view, me.mv.velocity);
            self.trig.stopping = true;
        } else if self.trig.stopping {
            self.trig.stopping = false;
            let over = (1.0 - s.strafe) * 0.09 * self.rng.next_f32();
            self.trig.overrun_until = now + over as f64;
            b = Buttons(0);
        } else {
            b = Buttons(0);
        }
        if now < self.trig.overrun_until {
            // Held the counter key a bit too long.
            b = Self::move_keys(view, -me.view.right_flat());
        }
        let accurate = def.is_none_or(|d| speed <= d.max_speed * d.accurate_fraction + 1.0);
        let sniper = def.is_some_and(|d| !d.zoom.levels.is_empty());
        if sniper && me.hand.zoom == 0 && dist > 400.0 && !self.trig.pressed {
            b = b.with(Buttons::ATTACK2, true);
            self.trig.pressed = true;
            return Some(Self::command(sim, me, b, view, select));
        }
        let semi = def.is_some_and(|d| !d.automatic);
        let mode = if semi || sniper || dist > 1700.0 {
            FireMode::Tap
        } else if dist > 750.0 {
            FireMode::Burst
        } else {
            FireMode::Spray
        };
        let fired = me.stats.shots - self.trig.shots0;
        let hits = me.stats.hits - self.trig.hits0;
        // Angular size of the aimed part: torso ~13 u, head ~4.5 u.
        let half = if point == c.head { 4.5 } else { 13.0 };
        let size = (half / dist.max(50.0)).det_atan().to_degrees();
        // The longer the bot waits for a perfect picture, the less it waits.
        let waited = (now - self.trig.wait_from).clamp(0.0, 2.0) as f32;
        let tol = size * (0.9 + 1.2 * self.trig.impatience) * (1.0 + 0.6 * waited) + 0.2;
        let rec = (recoil.0.abs() + recoil.1.abs()) < 0.5;
        let moving_ok = now < self.trig.sloppy_until || accurate;
        let reacted = c.actionable(now);
        let mut press = false;
        if reacted
            && moving_ok
            && now >= self.trig.recover_until
            && (err < tol || fired > 0 && mode == FireMode::Spray)
        {
            match mode {
                FireMode::Tap => {
                    if rec && !self.trig.pressed {
                        press = true;
                    }
                }
                FireMode::Burst => {
                    if self.trig.burst == 0 {
                        self.trig.burst = 3 + self.rng.below(3);
                        self.trig.shots0 = me.stats.shots;
                        self.trig.hits0 = me.stats.hits;
                    }
                    press = true;
                }
                FireMode::Spray => press = true,
            }
        }
        // Burst end / spray abort.
        match mode {
            FireMode::Burst if self.trig.burst > 0 && fired >= self.trig.burst => {
                self.trig.burst = 0;
                self.trig.recover_until = now + self.rng.range_f32(0.22, 0.4) as f64;
                press = false;
            }
            FireMode::Spray if fired >= 7 && hits * 4 < fired => {
                // Badly engaged spray: stop, recover, maybe reposition.
                self.trig.shots0 = me.stats.shots;
                self.trig.hits0 = me.stats.hits;
                self.trig.recover_until = now + 0.35;
                self.trig.comp = (s.recoil_ctrl + self.rng.range_f32(-0.1, 0.1)).clamp(0.0, 1.0);
                press = false;
                if self.rng.chance(s.tact * 0.5)
                    && let Some(cv) = self.find_cover(sim, me, c.pos)
                {
                    self.intent = Intent::Cover(cv);
                    self.reasons = ["spray lost", "reposition", ""];
                }
            }
            FireMode::Spray if !press && fired > 0 && err > tol * 3.0 => {
                self.trig.shots0 = me.stats.shots;
                self.trig.hits0 = me.stats.hits;
            }
            _ => {}
        }
        // Don't empty the magazine at range: keep it for a reload in cover
        // (or reload right away when the enemy is far).
        let mag_size = def.map_or(1, |d| d.mag_size.max(1));
        let low = mag > 0 && (mag as f32) <= (mag_size as f32 * 0.15).max(2.0);
        if low && dist > 900.0 && s.tact > 0.5 {
            press = false;
            if dist > 1400.0 && select == 0 {
                b = b.with(Buttons::RELOAD, true);
            }
        }
        if mag == 0 && select == 0 {
            b = b.with(Buttons::RELOAD, true);
        }
        if press && semi && self.trig.pressed {
            press = false;
        }
        self.trig.pressed = press;
        if press || !reacted {
            self.trig.wait_from = now;
        }
        if press {
            b = b.with(Buttons::ATTACK, true);
        }
        Some(Self::command(sim, me, b, view, select))
    }
}

/// Bot purchases at the start of a round: team-aware economy, role utility.
pub fn bot_buy(sim: &mut Sim, id: PlayerId) {
    let Some(p) = sim.player(id) else { return };
    if !sim.rules.cfg.economy.enabled {
        return;
    }
    let team = p.team;
    let money = p.money;
    let has_primary = p.inv.primary.is_some();
    let (role, tact, mech) = sim
        .bots
        .get(&id)
        .map(|b| (b.skill.role, b.skill.tact, b.skill.mech))
        .unwrap_or((Role::Rifler, 0.5, 0.5));
    // Team economy as a player sees it (teammates' money is shared on the HUD).
    let mates: Vec<u32> = sim
        .iter_players()
        .filter(|o| o.team == team)
        .map(|o| o.money)
        .collect();
    let avg = mates.iter().sum::<u32>() as f32 / mates.len().max(1) as f32;
    let pistol_round = sim.rules.round <= 1
        || sim.rules.round == sim.rules.cfg.rounds_to_win().saturating_sub(1) + 1;
    // Eco when the team cannot buy together (smart bots save together).
    let eco = !has_primary && !pistol_round && tact > 0.4 && avg < 3000.0 && money < 4200;
    let mut list: Vec<&str> = Vec::new();
    if !has_primary && !eco {
        if role.traits().wants_sniper && money >= 4700 + 1000 && mech > 0.3 {
            list.push("sniper_heavy");
        } else if money >= 2700 + 650 {
            list.push("rifle");
        } else if (1250 + 650..2700).contains(&money) && tact < 0.6
            || (1250 + 650..2700).contains(&money) && avg > 2500.0
        {
            list.push("smg");
        }
    }
    let after_gun = !eco || money > 1500;
    if after_gun {
        list.push("kevlar_helmet");
        list.push("kevlar");
    }
    if team == Team::Defense && !eco {
        list.push("defuse_kit");
    }
    let t = role.traits();
    if !eco || tact < 0.4 {
        if t.utility >= 0.6 {
            list.push("smoke");
            list.push("flash");
        } else {
            list.push("flash");
        }
        if team == Team::Defense || role == Role::Support {
            list.push("molotov");
        }
        list.push("he");
    }
    for item in list {
        let _ = sim.buy(id, item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ps_sim_core::math::wrap_degrees;

    #[test]
    fn intent_names_are_stable() {
        assert_eq!(Intent::Hold(Vec3::ZERO).name(), "hold");
        assert!(Intent::Hunt(Vec3::ZERO).same_kind(&Intent::Hunt(Vec3::ONE)));
        assert!(!Intent::Hunt(Vec3::ZERO).same_kind(&Intent::Hold(Vec3::ZERO)));
    }

    #[test]
    fn wrap_is_used_for_yaw_errors() {
        assert!((wrap_degrees(350.0) + 10.0).abs() < 1e-4);
    }
}
