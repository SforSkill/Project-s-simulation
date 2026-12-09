//! The simulation of Project S for the browser.
//!
//! Same code as the game server, compiled to `wasm32-unknown-unknown`: the
//! site re-implements no game mechanic. Three uses:
//!
//! - **Replay reconstruction**: a `.psrp` replay is re-simulated from its
//!   inputs, progressively (a keyframe every [`KEYFRAME_EVERY`] ticks while
//!   it advances), and the page asks for the exact state of every tick
//!   (positions, velocities, aim, health, armour, weapon, ammunition, recoil,
//!   flash), the shots (origin, direction, end, hit, damage), the grenades,
//!   smokes, fires and events. The deep state hashes recorded by the server
//!   are checked on the way ([`ReplayInfo::state_checks`]).
//! - **Training scenarios** (Academy, generated exercises): a
//!   `ps_sim_net::scenario::Scenario` run tick by tick with the commands of
//!   the page (mouse and keyboard), with the game's movement, weapons, spread,
//!   recoil and hit registration.
//! - **Weapon data**: recoil patterns and sensitivity conversions of the
//!   game's configuration.
//!
//! Interface: like `ps-lineup-wasm`, one shared input buffer, an operation
//! number, a JSON answer (`ps_buffer`, `ps_call`, `ps_output_ptr`,
//! `ps_output_len`). Requests are JSON, except [`Op::ReplayLoad`] whose input
//! is the raw `.psrp` file.

use ps_sim::data::GameData;
use ps_sim::player::Controller;
use ps_sim::{DataSources, GameEvent, Sim};
use ps_sim_core::cmd::{Buttons, UserCmd};
use ps_sim_core::{MAX_PLAYERS, ViewAngles};
use ps_sim_net::record::{Origin, ReplayFrame, ReplayHeader, apply, deep_state_hash, read_replay};
use ps_sim_net::scenario::{Attempt, Run, Scenario};
use ps_weapons::WeaponKind;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::sync::Arc;

/// Keyframe spacing of the replay reconstruction (10 s at 128 Hz).
pub const KEYFRAME_EVERY: u32 = 1280;
/// Most keyframes kept (each one is a whole simulation state).
pub const MAX_KEYFRAMES: usize = 400;
/// Most ticks returned by one [`Op::ReplayFrames`] call.
pub const MAX_FRAMES_PER_CALL: u32 = 128 * 20;
/// Largest input accepted (a replay of several hours fits).
pub const MAX_INPUT: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Op {
    /// [`InitRequest`] → [`InitAnswer`].
    Init = 0,
    /// Raw `.psrp` bytes → [`ReplayInfo`].
    ReplayLoad = 1,
    /// [`FramesRequest`] → [`FramesAnswer`].
    ReplayFrames = 2,
    /// [`Scenario`] → [`ScenarioState`] (the start).
    ScenarioStart = 3,
    /// [`StepRequest`] → [`ScenarioState`].
    ScenarioStep = 4,
    /// [`RecoilRequest`] → [`RecoilAnswer`].
    Recoil = 5,
    /// [`SensRequest`] → [`SensAnswer`].
    Sensitivity = 6,
    /// Nothing → the attempt replay of the finished scenario, base64.
    ScenarioReplay = 7,
    /// [`DamageRequest`] → [`DamageAnswer`]: one bullet through one wall into
    /// one body part, with the server's own damage rules (`ps-weapons::damage`).
    Damage = 8,
}

impl Op {
    pub fn from_u32(op: u32) -> Option<Op> {
        Some(match op {
            0 => Op::Init,
            1 => Op::ReplayLoad,
            2 => Op::ReplayFrames,
            3 => Op::ScenarioStart,
            4 => Op::ScenarioStep,
            5 => Op::Recoil,
            6 => Op::Sensitivity,
            7 => Op::ScenarioReplay,
            8 => Op::Damage,
            _ => return None,
        })
    }
}

/// The game's content files, verbatim (same as `ps-lineup-wasm`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitRequest {
    pub weapons: String,
    pub materials: String,
    pub movement: String,
    pub rules: String,
    pub maps: Vec<(String, String)>,
}

impl InitRequest {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_dir(dir: &std::path::Path) -> Result<InitRequest, String> {
        let read = |p: std::path::PathBuf| {
            std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))
        };
        let cfg = dir.join("configs");
        let mdir = dir.join("maps");
        let mut paths: Vec<_> = std::fs::read_dir(&mdir)
            .map_err(|e| format!("{}: {e}", mdir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("ron"))
            .collect();
        paths.sort();
        let mut maps = Vec::new();
        for p in paths {
            let label = p.file_name().map(|n| n.to_string_lossy().into_owned());
            maps.push((label.unwrap_or_default(), read(p)?));
        }
        Ok(InitRequest {
            weapons: read(cfg.join("weapons.toml"))?,
            materials: read(cfg.join("materials.toml"))?,
            movement: read(cfg.join("movement.toml"))?,
            rules: read(cfg.join("rules.toml"))?,
            maps,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WeaponInfo {
    pub index: u8,
    pub id: String,
    pub name: String,
    pub kind: String,
    /// Cumulative recoil pattern (pitch up, yaw left), degrees.
    pub recoil_pattern: Vec<[f32; 2]>,
    pub fire_interval: f32,
    pub accurate_speed: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitAnswer {
    pub data_fingerprint: String,
    pub maps: Vec<String>,
    pub weapons: Vec<WeaponInfo>,
    pub tick_rate: u32,
    pub eye_height: f32,
    pub duck_eye_height: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlayerInfo {
    pub slot: u8,
    pub name: String,
    pub team: String,
    pub bot: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplayInfo {
    pub version: u32,
    pub status: String,
    pub map: String,
    pub profile: String,
    pub game_version: String,
    pub seed: u64,
    pub started_unix: u64,
    pub end: u32,
    pub tick_rate: u32,
    pub origin: Option<Origin>,
    /// SHA-256 of the file, hexadecimal, when it was complete.
    pub digest: Option<String>,
    pub signed: bool,
    /// Recorded state hashes in the file (checked as the replay advances).
    pub recorded_states: u32,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct FramesRequest {
    pub from: u32,
    pub to: u32,
    /// Return one state every `every` ticks (events and shots of every tick).
    #[serde(default = "one")]
    pub every: u32,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize)]
pub struct PlayerView {
    pub slot: u8,
    pub name: String,
    pub team: String,
    pub bot: bool,
    pub alive: bool,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub pitch: f32,
    pub yaw: f32,
    pub ducked: bool,
    pub on_ground: bool,
    pub health: i32,
    pub armor: u8,
    pub helmet: bool,
    pub money: u32,
    pub weapon: Option<String>,
    pub mag: Option<u16>,
    pub reserve: Option<u16>,
    pub grenades: Vec<String>,
    pub recoil_index: f32,
    /// Flash alpha (0–1).
    pub flash: f32,
    pub kills: u32,
    pub deaths: u32,
    pub damage: u32,
    pub planting: bool,
    pub defusing: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GrenadeView {
    pub id: u16,
    pub kind: String,
    pub thrower: u8,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
}

#[derive(Debug, Clone, Serialize)]
pub struct AreaView {
    pub id: u16,
    pub kind: String,
    pub center: [f32; 3],
    /// Half extents of the smoke's voxel box, or the radius of the fire's cells.
    pub size: [f32; 3],
}

#[derive(Debug, Clone, Serialize)]
pub struct TickState {
    pub tick: u32,
    pub players: Vec<PlayerView>,
    pub grenades: Vec<GrenadeView>,
    pub areas: Vec<AreaView>,
    pub bomb: String,
    pub bomb_pos: Option<[f32; 3]>,
    pub phase: String,
    pub round: u16,
    pub scores: [u16; 2],
}

#[derive(Debug, Clone, Serialize)]
pub struct ShotView {
    pub tick: u32,
    pub shooter: u8,
    pub weapon: String,
    pub origin: [f32; 3],
    pub dir: [f32; 3],
    pub end: [f32; 3],
    pub recoil: [f32; 2],
    pub recoil_index: f32,
    pub spread_deg: f32,
    pub speed: f32,
    pub on_ground: bool,
    pub surfaces: usize,
    pub hit: Option<HitView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HitView {
    pub victim: u8,
    pub group: String,
    pub distance: f32,
    pub health_damage: u32,
    pub armor_damage: u32,
    pub point: [f32; 3],
    pub killed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FramesAnswer {
    pub states: Vec<TickState>,
    pub shots: Vec<ShotView>,
    pub events: Vec<(u32, GameEvent)>,
    /// Native-state checks done so far, and the first tick that failed.
    pub state_checks: u32,
    pub first_state_mismatch: Option<u32>,
    /// Ticks simulated to answer (seek cost).
    pub simulated: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LiveCmd {
    #[serde(default)]
    pub buttons: u32,
    pub pitch: f32,
    pub yaw: f32,
    #[serde(default)]
    pub weapon_select: u8,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StepRequest {
    /// One command per tick to simulate.
    pub cmds: Vec<LiveCmd>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioState {
    pub tick: u32,
    pub state: TickState,
    pub shots: Vec<ShotView>,
    pub events: Vec<(u32, GameEvent)>,
    pub attempt: Option<Attempt>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecoilRequest {
    pub weapon: String,
    pub shots: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoilAnswer {
    pub weapon: String,
    pub fire_interval: f32,
    /// (pitch up, yaw left) degrees, per bullet (the official pattern).
    pub pattern: Vec<[f32; 2]>,
    /// Movement spread half-angle (degrees) standing still and at running speed.
    pub spread_still: f32,
    pub spread_running: f32,
    pub recovery_delay: f32,
}

/// A bullet of `weapon`, through `thickness` units of `material` (none when
/// `thickness` is 0), hitting `group` at `distance` units.
#[derive(Debug, Clone, Deserialize)]
pub struct DamageRequest {
    pub weapon: String,
    #[serde(default)]
    pub material: Option<String>,
    #[serde(default)]
    pub thickness: f32,
    pub distance: f32,
    /// head, chest, stomach, arms or legs.
    pub group: String,
    #[serde(default)]
    pub armor: u8,
    #[serde(default)]
    pub helmet: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DamageAnswer {
    /// Damage and penetration power after the wall (`ps_weapons::damage::penetrate`).
    pub damage_after_wall: f32,
    pub power_after_wall: f32,
    /// False when the bullet stops in the wall.
    pub passed: bool,
    /// Thickness of this material the weapon's full power goes through.
    pub max_thickness: f32,
    pub multiplier: f32,
    pub falloff: f32,
    /// `damage_after_wall × multiplier × falloff`, as the server computes it.
    pub raw: f32,
    pub health: u32,
    pub armor: u32,
}

/// Same order as `Sim::fire` (ps-sim): walls first, then hit group and range.
pub fn damage(data: &GameData, r: &DamageRequest) -> Result<DamageAnswer, String> {
    use ps_weapons::damage::{
        HitGroup, PENETRATION_UNIT, PenetrationInput, apply_armor, distance_falloff, penetrate,
    };
    let wid = data
        .catalog
        .by_name(&r.weapon)
        .ok_or_else(|| format!("arme inconnue : {}", r.weapon))?;
    let w = data.catalog.get(wid);
    let group = match r.group.as_str() {
        "head" => HitGroup::Head,
        "chest" => HitGroup::Chest,
        "stomach" => HitGroup::Stomach,
        "arms" => HitGroup::Arms,
        "legs" => HitGroup::Legs,
        g => return Err(format!("zone inconnue : {g}")),
    };
    if !(r.distance.is_finite()
        && r.thickness.is_finite()
        && r.distance >= 0.0
        && r.thickness >= 0.0)
    {
        return Err("distance et épaisseur doivent être positives".into());
    }
    let mut damage = w.damage;
    let mut power = w.penetration;
    let mut passed = true;
    let mut max_thickness = 0.0;
    if let Some(name) = &r.material {
        let id = data
            .materials
            .id_of(name)
            .ok_or_else(|| format!("matériau inconnu : {name}"))?;
        let m = data.materials.get(id);
        if m.penetration_modifier > 0.0 {
            max_thickness = w.penetration * PENETRATION_UNIT / m.penetration_modifier;
        }
        if r.thickness > 0.0 {
            passed = penetrate(
                &mut damage,
                &mut power,
                PenetrationInput {
                    thickness: r.thickness,
                    modifier: m.penetration_modifier,
                    retention_per_unit: m.damage_retention_per_unit,
                    entry_loss: m.entry_loss,
                },
            );
        }
    }
    if !passed {
        damage = 0.0;
    }
    let multiplier = group.multiplier(w);
    let falloff = distance_falloff(w, r.distance);
    let raw = damage * multiplier * falloff;
    let (health, armor) = if passed {
        apply_armor(raw, group, r.armor, r.helmet, w.armor_ratio)
    } else {
        (0, 0)
    };
    Ok(DamageAnswer {
        damage_after_wall: damage,
        power_after_wall: power,
        passed,
        max_thickness,
        multiplier,
        falloff,
        raw,
        health,
        armor,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct SensRequest {
    pub sensitivity: f32,
    pub dpi: f32,
    #[serde(default)]
    pub m_yaw: Option<f32>,
    #[serde(default)]
    pub fov43: Option<f32>,
    #[serde(default)]
    pub aspect: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SensAnswer {
    pub cm_per_360: f32,
    pub deg_per_count: f32,
    pub horizontal_fov: Option<f32>,
    pub vertical_fov: Option<f32>,
}

fn v3(v: glam::Vec3) -> [f32; 3] {
    v.to_array()
}

fn team(t: ps_sim_core::Team) -> String {
    format!("{t:?}").to_lowercase()
}

/// The visible state of a simulation at its current tick.
pub fn tick_state(sim: &Sim) -> TickState {
    let cat = &sim.data.catalog;
    let players = sim
        .iter_players()
        .map(|p| {
            let w = p.inv.weapon_in(p.active, p.grenade_index);
            let gun = match p.active {
                ps_weapons::Slot::Primary => p.inv.primary.map(|g| g.1),
                ps_weapons::Slot::Secondary => p.inv.secondary.map(|g| g.1),
                _ => None,
            };
            let now = sim.now();
            let flash = if now < p.flash.0 {
                p.flash.1.max(p.flash.2)
            } else {
                0.0
            };
            PlayerView {
                slot: p.id.0,
                name: p.name.clone(),
                team: team(p.team),
                bot: p.controller == Controller::Bot,
                alive: p.alive,
                pos: v3(p.mv.origin),
                vel: v3(p.mv.velocity),
                pitch: p.view.pitch,
                yaw: p.view.yaw,
                ducked: p.mv.ducked,
                on_ground: p.mv.on_ground,
                health: p.health,
                armor: p.armor,
                helmet: p.helmet,
                money: p.money,
                weapon: w.map(|w| cat.get(w).id.clone()),
                mag: gun.map(|g| g.mag),
                reserve: gun.map(|g| g.reserve),
                grenades: p
                    .inv
                    .grenades
                    .iter()
                    .map(|g| cat.get(*g).id.clone())
                    .collect(),
                recoil_index: p.hand.recoil_index,
                flash: flash.clamp(0.0, 1.0),
                kills: p.stats.kills,
                deaths: p.stats.deaths,
                damage: p.stats.damage,
                planting: p.planting_since.is_some(),
                defusing: p.defusing_since.is_some(),
            }
        })
        .collect();
    let grenades = sim
        .grenades
        .iter()
        .map(|g| GrenadeView {
            id: g.id,
            kind: format!("{:?}", g.kind).to_lowercase(),
            thrower: g.thrower.0,
            pos: v3(g.pos),
            vel: v3(g.vel),
        })
        .collect();
    let mut areas: Vec<AreaView> = sim
        .smokes
        .iter()
        .map(|s| AreaView {
            id: s.id,
            kind: "smoke".into(),
            center: v3(s.center),
            size: v3(s.dims.as_vec3() * s.voxel * 0.5),
        })
        .collect();
    areas.extend(sim.fires.iter().map(|f| {
        let n = f.cells.len().max(1) as f32;
        let c = f.cells.iter().fold(glam::Vec3::ZERO, |a, b| a + *b) / n;
        let r = f.cells.iter().map(|x| x.distance(c)).fold(0.0f32, f32::max) + 32.0;
        AreaView {
            id: f.id,
            kind: "fire".into(),
            center: v3(c),
            size: [r, 16.0, r],
        }
    }));
    let (bomb, bomb_pos) = match sim.bomb {
        ps_sim::BombState::Carried(id) => (
            format!("carried:{}", id.0),
            sim.player(id).map(|p| v3(p.mv.origin)),
        ),
        ps_sim::BombState::Dropped(p) => ("dropped".into(), Some(v3(p))),
        ref other => {
            let s = format!("{other:?}");
            let kind = s.split(['(', ' ', '{']).next().unwrap_or("").to_lowercase();
            (kind, None)
        }
    };
    TickState {
        tick: sim.tick,
        players,
        grenades,
        areas,
        bomb,
        bomb_pos,
        phase: format!("{:?}", sim.rules.phase).to_lowercase(),
        round: sim.rules.round,
        scores: sim.rules.scores,
    }
}

fn shot_views(sim: &Sim, shots: &[ps_sim::ShotReport]) -> Vec<ShotView> {
    shots
        .iter()
        .map(|s| ShotView {
            tick: s.tick,
            shooter: s.shooter.0,
            weapon: sim.data.catalog.get(s.weapon).id.clone(),
            origin: v3(s.origin),
            dir: v3(s.dir),
            end: v3(s.end),
            recoil: [s.recoil.0, s.recoil.1],
            recoil_index: s.recoil_index,
            spread_deg: s.spread_deg,
            speed: s.speed,
            on_ground: s.on_ground,
            surfaces: s.surfaces.len(),
            hit: s.hit.as_ref().map(|h| HitView {
                victim: h.victim.0,
                group: format!("{:?}", h.group).to_lowercase(),
                distance: h.distance,
                health_damage: h.health_damage,
                armor_damage: h.armor_damage,
                point: v3(h.point),
                killed: h.killed,
            }),
        })
        .collect()
}

/// A replay being reconstructed: frames, the cursor, keyframes.
pub struct ReplayPlayer {
    header: ReplayHeader,
    frames: Vec<ReplayFrame>,
    states: Vec<Option<u64>>,
    end: u32,
    sim: Sim,
    cmds: Vec<Option<UserCmd>>,
    next: usize,
    keys: Vec<(Sim, usize)>,
    pub state_checks: u32,
    pub first_state_mismatch: Option<u32>,
}

impl ReplayPlayer {
    pub fn load(data: Arc<GameData>, bytes: &[u8]) -> Result<(ReplayPlayer, ReplayInfo), String> {
        let rd = read_replay(bytes)?;
        if rd.header.data_fingerprint != data.fingerprint() {
            return Err("les données de jeu diffèrent de celles de l'enregistrement".into());
        }
        let end = rd.frames.last().map_or(0, |f| {
            f.tick + u32::from(!f.inputs.is_empty() || !f.cmds.is_empty())
        });
        if end >= ps_sim_net::branch::MAX_TICKS {
            return Err("replay trop long".into());
        }
        let def = data
            .maps
            .get(&rd.header.map)
            .ok_or_else(|| format!("carte inconnue {}", rd.header.map))?
            .clone();
        let level = Arc::new(
            ps_sim::Level::build(def, &data.materials, &data.movement)
                .map_err(|e| e.to_string())?,
        );
        let sim = Sim::new(
            data,
            level,
            rd.header.rules.clone(),
            rd.header.sim.clone(),
            rd.header.seed,
        )?;
        let info = ReplayInfo {
            version: rd.version,
            status: format!("{:?}", rd.status).to_lowercase(),
            map: rd.header.map.clone(),
            profile: rd.header.profile.clone(),
            game_version: rd.header.game_version.clone(),
            seed: rd.header.seed,
            started_unix: rd.header.started_unix,
            end,
            tick_rate: sim.rate.hz(),
            origin: rd.origin.clone(),
            digest: rd
                .digest
                .map(|d| d.iter().map(|b| format!("{b:02x}")).collect()),
            signed: rd.signature.is_some(),
            recorded_states: rd.states.iter().filter(|s| s.is_some()).count() as u32,
        };
        let p = ReplayPlayer {
            header: rd.header,
            frames: rd.frames,
            states: rd.states,
            end,
            keys: vec![(sim.clone(), 0)],
            sim,
            cmds: (0..MAX_PLAYERS).map(|_| None).collect(),
            next: 0,
            state_checks: 0,
            first_state_mismatch: None,
        };
        Ok((p, info))
    }

    pub fn header(&self) -> &ReplayHeader {
        &self.header
    }

    pub fn end(&self) -> u32 {
        self.end
    }

    pub fn sim(&self) -> &Sim {
        &self.sim
    }

    /// Moves the cursor to `tick` (back to the nearest keyframe if needed).
    /// Returns the number of ticks simulated.
    pub fn seek(&mut self, tick: u32) -> Result<u32, String> {
        let tick = tick.min(self.end);
        if tick < self.sim.tick {
            let k = self
                .keys
                .iter()
                .rposition(|(s, _)| s.tick <= tick)
                .unwrap_or(0);
            let (s, n) = self.keys[k].clone();
            self.sim = s;
            self.next = n;
            self.cmds.iter_mut().for_each(|c| *c = None);
        }
        let mut n = 0;
        while self.sim.tick < tick {
            self.step()?;
            n += 1;
        }
        Ok(n)
    }

    /// One recorded tick; returns its events and shots.
    pub fn step(&mut self) -> Result<(Vec<GameEvent>, Vec<ps_sim::ShotReport>), String> {
        let tick = self.sim.tick;
        if tick.is_multiple_of(KEYFRAME_EVERY)
            && self.keys.last().is_none_or(|(s, _)| s.tick < tick)
            && self.keys.len() < MAX_KEYFRAMES
        {
            self.keys.push((self.sim.clone(), self.next));
        }
        while let Some(f) = self.frames.get(self.next).filter(|f| f.tick <= tick) {
            let i = self.next;
            self.next += 1;
            if f.tick < tick {
                continue;
            }
            for input in &f.inputs {
                apply(&mut self.sim, input).map_err(|e| format!("tick {tick} : {e}"))?;
            }
            for (slot, c) in &f.cmds {
                if let Some(x) = self.cmds.get_mut(*slot as usize) {
                    *x = Some(c.clone());
                }
            }
            if let Some(Some(h)) = self.states.get(i) {
                self.state_checks += 1;
                if self.first_state_mismatch.is_none() && deep_state_hash(&self.sim) != *h {
                    self.first_state_mismatch = Some(tick);
                }
            }
        }
        self.sim.step(&mut self.cmds);
        Ok(self.sim.drain())
    }

    pub fn frames(&mut self, r: FramesRequest) -> Result<FramesAnswer, String> {
        let from = r.from.min(self.end);
        let to = r.to.min(self.end).min(from + MAX_FRAMES_PER_CALL);
        let every = r.every.max(1);
        let mut simulated = self.seek(from)?;
        let mut states = vec![tick_state(&self.sim)];
        let mut shots = Vec::new();
        let mut events = Vec::new();
        while self.sim.tick < to {
            let t = self.sim.tick;
            let (ev, sh) = self.step()?;
            simulated += 1;
            shots.extend(shot_views(&self.sim, &sh));
            events.extend(ev.into_iter().map(|e| (t, e)));
            if (self.sim.tick - from).is_multiple_of(every) || self.sim.tick == to {
                states.push(tick_state(&self.sim));
            }
        }
        Ok(FramesAnswer {
            states,
            shots,
            events,
            state_checks: self.state_checks,
            first_state_mismatch: self.first_state_mismatch,
            simulated,
        })
    }
}

/// The engine: game data, the loaded replay and the running scenario.
pub struct Engine {
    data: Arc<GameData>,
    replay: Option<ReplayPlayer>,
    scenario: Option<Run>,
    scenario_replay: Option<Vec<u8>>,
}

fn json<T: Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

fn parse<'a, T: Deserialize<'a>>(s: &'a [u8]) -> Result<T, String> {
    serde_json::from_slice(s).map_err(|e| format!("requête JSON invalide : {e}"))
}

impl Engine {
    pub fn init(req: &InitRequest) -> Result<(Engine, InitAnswer), String> {
        let maps: Vec<(&str, &str)> = req
            .maps
            .iter()
            .map(|(l, t)| (l.as_str(), t.as_str()))
            .collect();
        let data = Arc::new(GameData::from_sources(&DataSources {
            weapons: &req.weapons,
            materials: &req.materials,
            movement: &req.movement,
            rules: &req.rules,
            maps: &maps,
        })?);
        let mut names: Vec<String> = data.maps.keys().cloned().collect();
        names.sort();
        let answer = InitAnswer {
            data_fingerprint: format!("{:016x}", data.fingerprint()),
            maps: names,
            weapons: data
                .catalog
                .weapons
                .iter()
                .enumerate()
                .map(|(i, w)| WeaponInfo {
                    index: i as u8,
                    id: w.id.clone(),
                    name: w.name.clone(),
                    kind: format!("{:?}", w.kind).to_lowercase(),
                    recoil_pattern: w.recoil_pattern.clone(),
                    fire_interval: w.cycle_time,
                    accurate_speed: w.max_speed * w.accurate_fraction,
                })
                .collect(),
            tick_rate: 128,
            eye_height: data.movement.eye_height,
            duck_eye_height: data.movement.duck_eye_height,
        };
        Ok((
            Engine {
                data,
                replay: None,
                scenario: None,
                scenario_replay: None,
            },
            answer,
        ))
    }

    pub fn data(&self) -> &Arc<GameData> {
        &self.data
    }

    pub fn call(&mut self, op: Op, input: &[u8]) -> Result<String, String> {
        match op {
            Op::Init => Err("Init se fait par Engine::init".into()),
            Op::ReplayLoad => {
                let (p, info) = ReplayPlayer::load(self.data.clone(), input)?;
                self.replay = Some(p);
                json(&info)
            }
            Op::ReplayFrames => {
                let r: FramesRequest = parse(input)?;
                let p = self.replay.as_mut().ok_or("aucun replay chargé")?;
                json(&p.frames(r)?)
            }
            Op::ScenarioStart => {
                let s: Scenario = parse(input)?;
                let run = Run::start(self.data.clone(), s, "web")?;
                let state = ScenarioState {
                    tick: run.tick(),
                    state: tick_state(&run.sim),
                    shots: Vec::new(),
                    events: Vec::new(),
                    attempt: None,
                };
                self.scenario = Some(run);
                self.scenario_replay = None;
                json(&state)
            }
            Op::ScenarioStep => {
                let r: StepRequest = parse(input)?;
                if r.cmds.len() > 128 {
                    return Err("au plus 128 commandes par appel".into());
                }
                let run = self.scenario.as_mut().ok_or("aucun scénario en cours")?;
                let mut shots = Vec::new();
                let mut events = Vec::new();
                let mut attempt = None;
                for c in &r.cmds {
                    if !(c.pitch.is_finite() && c.yaw.is_finite()) {
                        return Err("angles non finis".into());
                    }
                    let view = ViewAngles::new(c.pitch, c.yaw).normalized();
                    let cmd = UserCmd {
                        buttons_start: Buttons(c.buttons & Buttons::ALL),
                        view_start: view,
                        view_end: view,
                        weapon_select: c.weapon_select,
                        ..Default::default()
                    };
                    let done = run.step(Some(cmd))?.cloned();
                    if let Some(a) = done {
                        attempt = Some(a);
                        break;
                    }
                }
                let (ev, sh) = run.take_output();
                shots.extend(shot_views(&run.sim, &sh));
                events.extend(ev);
                let state = ScenarioState {
                    tick: run.tick(),
                    state: tick_state(&run.sim),
                    shots,
                    events,
                    attempt: attempt.clone(),
                };
                if attempt.is_some()
                    && let Some(run) = self.scenario.take()
                {
                    self.scenario_replay = Some(run.replay());
                }
                json(&state)
            }
            Op::ScenarioReplay => {
                let b = self
                    .scenario_replay
                    .as_ref()
                    .ok_or("aucune tentative terminée")?;
                json(&serde_json::json!({ "psrp_base64": base64(b), "bytes": b.len() }))
            }
            Op::Recoil => {
                let r: RecoilRequest = parse(input)?;
                let cat = &self.data.catalog;
                let w = cat
                    .by_name(&r.weapon)
                    .ok_or_else(|| format!("arme inconnue {}", r.weapon))?;
                let def = cat.get(w);
                if matches!(
                    def.kind,
                    WeaponKind::Grenade | WeaponKind::Knife | WeaponKind::Bomb
                ) {
                    return Err("pas de recul pour cette arme".into());
                }
                let n = r.shots.clamp(1, 120);
                let pattern = (0..n)
                    .map(|i| {
                        let (p, y) = ps_weapons::recoil_offset(def, i as f32);
                        [p, y]
                    })
                    .collect();
                json(&RecoilAnswer {
                    weapon: def.id.clone(),
                    fire_interval: def.cycle_time,
                    pattern,
                    spread_still: ps_weapons::movement_spread_deg(def, 0.0, true, 0),
                    spread_running: ps_weapons::movement_spread_deg(def, def.max_speed, true, 0),
                    recovery_delay: def.recoil_recovery_delay,
                })
            }
            Op::Damage => {
                let r: DamageRequest = parse(input)?;
                json(&damage(&self.data, &r)?)
            }
            Op::Sensitivity => {
                let r: SensRequest = parse(input)?;
                if !(r.sensitivity > 0.0 && r.dpi > 0.0) {
                    return Err("sensibilité et DPI doivent être positifs".into());
                }
                let mut s = ps_sim_core::sensitivity::Sensitivity {
                    sensitivity: r.sensitivity,
                    ..Default::default()
                };
                if let Some(m) = r.m_yaw.filter(|m| *m > 0.0) {
                    s.m_yaw = m;
                    s.m_pitch = m;
                }
                let aspect = r.aspect.unwrap_or(16.0 / 9.0);
                json(&SensAnswer {
                    cm_per_360: s.cm_per_360(r.dpi),
                    deg_per_count: s.sensitivity * s.m_yaw,
                    horizontal_fov: r
                        .fov43
                        .map(|f| ps_sim_core::sensitivity::horizontal_fov(f, aspect)),
                    vertical_fov: r
                        .fov43
                        .map(ps_sim_core::sensitivity::vertical_fov_from_fov43),
                })
            }
        }
    }
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Runs operation `op` on the input buffer; 0 on success, 1 on error.
pub fn dispatch(op: u32) -> u32 {
    let input = INPUT.with(|b| std::mem::take(&mut *b.borrow_mut()));
    let result = match Op::from_u32(op) {
        None => Err(format!("opération inconnue {op}")),
        Some(Op::Init) => parse::<InitRequest>(&input)
            .and_then(|r| Engine::init(&r))
            .and_then(|(e, a)| {
                ENGINE.with(|g| *g.borrow_mut() = Some(e));
                json(&a)
            }),
        Some(op) => ENGINE.with(|g| match g.borrow_mut().as_mut() {
            Some(e) => e.call(op, &input),
            None => Err("moteur non initialisé (appeler Init)".into()),
        }),
    };
    let (code, out) = match result {
        Ok(s) => (0, s),
        Err(e) => (
            1,
            json(&serde_json::json!({ "error": e })).unwrap_or_default(),
        ),
    };
    OUTPUT.with(|o| *o.borrow_mut() = out);
    code
}

pub fn buffer(len: usize) -> *mut u8 {
    if len > MAX_INPUT {
        return std::ptr::null_mut();
    }
    INPUT.with(|b| {
        let mut b = b.borrow_mut();
        b.clear();
        b.resize(len, 0);
        b.as_mut_ptr()
    })
}

pub fn set_input(bytes: &[u8]) {
    INPUT.with(|b| *b.borrow_mut() = bytes.to_vec());
}

pub fn output() -> String {
    OUTPUT.with(|o| o.borrow().clone())
}

#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
mod exports {
    #[unsafe(no_mangle)]
    pub extern "C" fn ps_buffer(len: usize) -> *mut u8 {
        super::buffer(len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ps_call(op: u32) -> u32 {
        super::dispatch(op)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ps_output_ptr() -> *const u8 {
        super::OUTPUT.with(|o| o.borrow().as_ptr())
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ps_output_len() -> usize {
        super::OUTPUT.with(|o| o.borrow().len())
    }
}
