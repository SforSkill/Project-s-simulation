//! Individual perception: what one bot can see and hear, and what it remembers.
//!
//! This module is the only place where bot code reads other players' true
//! state, and only through human-like sensors (field of view, line of sight,
//! smoke, flash, audible range). Decisions read [`Memory`], never the world.

use super::tuning::Skill;
use crate::player::Player;
use crate::sim::Sim;
use glam::Vec3;
use ps_sim_core::DetMath;
use ps_sim_core::{DetRng, PlayerId, Team};

/// Kind of an audible event recorded for the bots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundKind {
    Footstep,
    /// Footstep at walking-run speed (quieter).
    SoftStep,
    Jump,
    Shot,
    Reload,
    Explosion,
    Bomb,
    /// Damage taken: rough direction of the attacker (victim only).
    Hurt,
}

impl SoundKind {
    /// Audible distance (units), aligned on the server's event relevance
    /// (footsteps 1100, shots 3500, reloads 600).
    pub fn range(self) -> f32 {
        match self {
            SoundKind::Footstep | SoundKind::Jump => 1100.0,
            SoundKind::SoftStep => 700.0,
            SoundKind::Shot => 3500.0,
            SoundKind::Reload => 600.0,
            SoundKind::Explosion => 2500.0,
            SoundKind::Bomb => 1800.0,
            SoundKind::Hurt => f32::MAX,
        }
    }
}

/// A sound emitted in the world (kept ~1.5 s by the simulation).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoundCue {
    pub kind: SoundKind,
    pub pos: Vec3,
    pub time: f64,
    /// Emitter (for team filtering and contact fusion).
    pub source: Option<PlayerId>,
    pub team: Team,
    /// Only this player hears it (`Hurt`).
    pub only: Option<PlayerId>,
}

/// Where a belief comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Seen,
    Heard,
    Told,
}

/// What the bot believes about one enemy.
#[derive(Debug, Clone, Copy)]
pub struct Contact {
    pub id: PlayerId,
    /// Believed position (exact only while visible).
    pub pos: Vec3,
    /// Estimated velocity (lags behind reality).
    pub vel: Vec3,
    pub updated: f64,
    pub confidence: f32,
    pub uncertainty: f32,
    pub source: Source,
    /// Visible at the last perception tick.
    pub visible: bool,
    /// Visible body point to aim at, and the head.
    pub point: Vec3,
    pub head: Vec3,
    pub head_visible: bool,
    /// Exposure accumulated toward being noticed (≥ 1: spotted).
    pub exposure: f32,
    pub spotted: bool,
    /// The bot may act on this contact from this time (reaction delay).
    pub react_at: f64,
    pub reaction: f32,
    pub lost_at: f64,
    /// Weapon kind in hand (visible information).
    pub sniper: bool,
    /// Already told to the team.
    pub called: f64,
}

impl Contact {
    fn new(id: PlayerId, pos: Vec3, now: f64, source: Source) -> Contact {
        Contact {
            id,
            pos,
            vel: Vec3::ZERO,
            updated: now,
            confidence: 0.0,
            uncertainty: 400.0,
            source,
            visible: false,
            point: pos,
            head: pos,
            head_visible: false,
            exposure: 0.0,
            spotted: false,
            react_at: f64::MAX,
            reaction: 0.0,
            lost_at: now,
            sniper: false,
            called: f64::MIN,
        }
    }

    /// Spotted, visible and past the reaction delay.
    pub fn actionable(&self, now: f64) -> bool {
        self.visible && self.spotted && now >= self.react_at
    }
}

/// Individual memory.
#[derive(Debug, Clone, Default)]
pub struct Memory {
    pub contacts: Vec<Contact>,
    /// Angles already checked (point, time).
    pub checked: Vec<(Vec3, f64)>,
    /// Places where teammates died or took damage (point, time).
    pub danger: Vec<(Vec3, f64)>,
    last_sound: f64,
    last_tick: f64,
    pub last_hurt_seen: f64,
}

impl Memory {
    pub fn get(&self, id: PlayerId) -> Option<&Contact> {
        self.contacts.iter().find(|c| c.id == id)
    }

    fn slot(&mut self, id: PlayerId, pos: Vec3, now: f64, src: Source) -> &mut Contact {
        if let Some(i) = self.contacts.iter().position(|c| c.id == id) {
            return &mut self.contacts[i];
        }
        self.contacts.push(Contact::new(id, pos, now, src));
        self.contacts.last_mut().unwrap()
    }

    pub fn clear(&mut self) {
        self.contacts.clear();
        self.checked.clear();
        self.danger.clear();
    }

    /// Most relevant actionable target (closest to the crosshair and near).
    pub fn best_target(&self, now: f64, eye: Vec3, fwd: Vec3) -> Option<&Contact> {
        self.contacts
            .iter()
            .filter(|c| c.actionable(now))
            .min_by(|a, b| {
                let s = |c: &Contact| {
                    let d = c.point - eye;
                    let dist = d.length().max(1.0);
                    dist * (2.0 - fwd.dot(d / dist))
                };
                s(a).total_cmp(&s(b))
            })
    }

    /// Strongest non-visible belief (for crosshair placement and hunting).
    pub fn best_lead(&self, min_conf: f32) -> Option<&Contact> {
        self.contacts
            .iter()
            .filter(|c| !c.visible && c.confidence >= min_conf)
            .max_by(|a, b| a.confidence.total_cmp(&b.confidence))
    }

    pub fn known(&self, min_conf: f32) -> usize {
        self.contacts
            .iter()
            .filter(|c| c.confidence >= min_conf)
            .count()
    }

    pub fn visible_count(&self) -> usize {
        self.contacts
            .iter()
            .filter(|c| c.visible && c.spotted)
            .count()
    }

    /// Believes an enemy was recently near `p`.
    pub fn expects_near(&self, p: Vec3, radius: f32) -> bool {
        self.contacts
            .iter()
            .any(|c| c.confidence > 0.25 && c.pos.distance(p) < radius + c.uncertainty)
    }

    pub fn was_checked(&self, p: Vec3, now: f64, within: f64) -> bool {
        self.checked
            .iter()
            .any(|(q, t)| now - t < within && q.distance(p) < 200.0)
    }

    pub fn mark_checked(&mut self, p: Vec3, now: f64) {
        if self.checked.len() >= 12 {
            self.checked.remove(0);
        }
        self.checked.push((p, now));
    }

    pub fn add_danger(&mut self, p: Vec3, now: f64) {
        if self.danger.len() >= 8 {
            self.danger.remove(0);
        }
        self.danger.push((p, now));
    }

    /// Information from a teammate (already delayed and imprecise).
    pub fn told(&mut self, id: PlayerId, pos: Vec3, conf: f32, now: f64, err: f32) {
        let c = self.slot(id, pos, now, Source::Told);
        if c.visible || (c.confidence >= conf && now - c.updated < 1.0) {
            return;
        }
        c.pos = pos;
        c.vel = Vec3::ZERO;
        c.updated = now;
        c.confidence = conf;
        c.uncertainty = err;
        c.source = Source::Told;
    }
}

fn disc(rng: &mut DetRng, r: f32) -> Vec3 {
    let a = rng.range_f32(0.0, std::f32::consts::TAU);
    let d = r * rng.next_f32().sqrt();
    Vec3::new(a.det_cos() * d, 0.0, a.det_sin() * d)
}

/// Field of view: full attention inside ~10°, peripheral to ~62°.
const FOV_COS: f32 = 0.47;
const FOCUS_COS: f32 = 0.985;
const MAX_SIGHT: f32 = 3500.0;

/// One perception update (vision, hearing, memory decay) over `dt` seconds.
#[allow(clippy::too_many_arguments)]
pub fn perceive(
    mem: &mut Memory,
    sim: &Sim,
    me: &Player,
    skill: &Skill,
    rng: &mut DetRng,
    now: f64,
    holding: bool,
    enemy_of: impl Fn(&Player) -> bool,
) {
    let dt = (now - mem.last_tick).clamp(0.0, 0.25) as f32;
    mem.last_tick = now;
    let cfg = &sim.data.movement;
    let eye = me.mv.eye(cfg);
    let fwd = me.view.forward();
    let blind = me.flash_alpha(now).clamp(0.0, 1.0);

    for c in &mut mem.contacts {
        c.visible = false;
    }

    // --- vision
    if blind < 0.9 {
        for o in sim.iter_players() {
            if !enemy_of(o) {
                continue;
            }
            let head = o.mv.eye(cfg);
            // Centre mass (sternum): players aim the torso, not the collarbone.
            let chest = o.mv.origin + glam::Vec3::Y * (o.mv.eye_height(cfg) - 22.0);
            let pelvis = o.mv.origin + glam::Vec3::Y * (o.mv.eye_height(cfg) * 0.55);
            let d = chest - eye;
            let dist = d.length().max(1.0);
            let range = MAX_SIGHT * (1.0 - 0.7 * blind);
            if dist > range {
                continue;
            }
            let cos = fwd.dot(d / dist);
            if cos < FOV_COS {
                continue;
            }
            let hv = sim.visible(eye, head);
            let cv = sim.visible(eye, chest);
            let pv = !cv && !hv && sim.visible(eye, pelvis);
            let parts = hv as u8 + cv as u8 + pv as u8;
            if parts == 0 {
                continue;
            }
            let point = if cv {
                chest
            } else if hv {
                head
            } else {
                pelvis
            };
            let speed = o.mv.horizontal_speed();
            let prior = mem.expects_near(o.mv.origin, 300.0);
            let others = mem_visible_others(&mem.contacts, o.id);
            let c = mem.slot(o.id, o.mv.origin, now, Source::Seen);
            // Noticing: faster for big, central, moving, expected targets.
            let central = ((cos - FOV_COS) / (FOCUS_COS - FOV_COS)).clamp(0.0, 1.0);
            let angle_f = 0.3 + 0.7 * central;
            let size_f = 0.45 + 0.55 * (parts as f32 / 2.0).min(1.0);
            let dist_f = 1.0 / (1.0 + dist / 1800.0);
            let move_f = if speed > 120.0 { 1.35 } else { 1.0 };
            let prior_f = if prior || holding { 1.6 } else { 1.0 };
            let gain = 16.0 * angle_f * size_f * dist_f * move_f * prior_f * (1.0 - blind);
            c.exposure = (c.exposure + gain * dt.max(1.0 / 32.0)).min(2.0);
            let observed = o.mv.origin;
            if c.visible_prev_update(now) && dt > 0.0 {
                let v = (observed - c.pos) / dt.max(1e-3);
                c.vel = c.vel.lerp(v, (dt / skill.track_lag.max(0.02)).min(1.0));
            } else {
                c.vel = Vec3::ZERO;
            }
            c.pos = observed;
            c.point = point;
            c.head = head;
            c.head_visible = hv;
            c.updated = now;
            c.confidence = 1.0;
            c.uncertainty = 0.0;
            c.source = Source::Seen;
            c.visible = true;
            c.sniper = o
                .active_def(&sim.data.catalog)
                .is_some_and(|w| !w.zoom.levels.is_empty());
            if !c.spotted && c.exposure >= 1.0 {
                c.spotted = true;
                // Reaction: sampled once per sighting, then shaped by the situation.
                let base = rng.range_f32(skill.react_lo, skill.react_hi);
                let mut k = 1.0;
                if holding && central > 0.8 {
                    k *= 0.85;
                }
                if prior {
                    k *= 0.85;
                } else {
                    k *= 1.12;
                }
                k *= 1.0 + 0.45 * (1.0 - central);
                k *= 1.0 + (dist / 3000.0) * 0.25;
                k *= 1.0 + 0.12 * others as f32;
                if me.mv.horizontal_speed() > 150.0 {
                    k *= 1.08;
                }
                let r = base * k + 0.35 * blind;
                c.reaction = r;
                c.react_at = now + r as f64;
            }
        }
    }

    // --- forgetting
    let tau = 2.5 + 3.5 * skill.tact;
    let keep = (-dt / tau).det_exp();
    for c in &mut mem.contacts {
        if c.visible {
            continue;
        }
        if c.spotted && now - c.updated > 0.35 {
            // Lost from sight: next sighting needs a new (shorter) reaction.
            c.spotted = false;
            c.lost_at = now;
        }
        c.exposure = (c.exposure - 3.0 * dt).max(0.0);
        c.confidence *= keep;
        let age = (now - c.updated) as f32;
        // Anticipate a little along the last movement, then stop trusting it.
        if age < 0.8 {
            c.pos += c.vel * dt;
        }
        c.vel *= (1.0 - 2.0 * dt).max(0.0);
        c.uncertainty += 150.0 * dt;
    }
    mem.contacts.retain(|c| c.confidence > 0.04 || c.visible);

    // --- hearing
    let ear = eye;
    let since = mem.last_sound;
    mem.last_sound = now;
    for s in &sim.bot_sounds {
        if s.time <= since || s.time > now {
            continue;
        }
        if s.only.is_some_and(|o| o != me.id) {
            continue;
        }
        if s.source == Some(me.id) {
            continue;
        }
        if s.kind != SoundKind::Hurt
            && (s.team == me.team && sim.mode() != ps_rules::Mode::Deathmatch)
        {
            continue;
        }
        let d = ear.distance(s.pos);
        let occluded = s.kind != SoundKind::Hurt && !sim.level.world.line_of_sight(ear, s.pos);
        let range = s.kind.range() * if occluded { 0.75 } else { 1.0 } * (1.0 - 0.5 * blind);
        if d > range {
            continue;
        }
        let clarity = if s.kind == SoundKind::Hurt {
            0.6
        } else {
            1.0 - d / range
        };
        let sigma = (60.0 + 0.12 * d.min(3000.0))
            * if occluded { 1.6 } else { 1.0 }
            * (1.25 - 0.45 * skill.tact);
        let est = s.pos + disc(rng, sigma);
        let Some(src) = s.source else {
            mem.add_danger(est, now);
            continue;
        };
        let conf = (0.3 + 0.45 * clarity).min(0.8);
        let c = mem.slot(src, est, now, Source::Heard);
        if c.visible || (c.source == Source::Seen && now - c.updated < 0.5) {
            continue;
        }
        if c.confidence <= conf || c.uncertainty > sigma {
            c.pos = est;
            c.vel = Vec3::ZERO;
            c.uncertainty = sigma;
        }
        c.updated = now;
        c.confidence = c.confidence.max(conf);
        c.source = Source::Heard;
        if s.kind == SoundKind::Hurt {
            mem.last_hurt_seen = now;
        }
    }
}

fn mem_visible_others(contacts: &[Contact], id: PlayerId) -> usize {
    contacts
        .iter()
        .filter(|c| c.id != id && c.visible && c.spotted)
        .count()
}

impl Contact {
    /// Was visible at the previous perception update (for velocity estimates).
    fn visible_prev_update(&self, now: f64) -> bool {
        self.source == Source::Seen && self.confidence >= 0.99 && now - self.updated < 0.2
    }
}
