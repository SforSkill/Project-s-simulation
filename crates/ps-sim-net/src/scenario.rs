//! Training scenarios: a situation of a real match turned into a playable
//! exercise, run by the real simulation (training rules), in the game or
//! headless.
//!
//! A [`Scenario`] says where the player stands, what they hold, who they
//! face and how, how long they have, what counts as success and which
//! metrics are measured. It is plain data (JSON), produced by the Scenario
//! Generator of Project-s-analytics from real mistakes, and checked here
//! against the game data ([`Scenario::validate`]).
//!
//! Set-up goes through the same replay inputs as everything else (`Join`,
//! `Teleport`, `Loadout`, `Control`), so every attempt is recorded as a
//! `.psrp` replay with an `Origin::Scenario`, and replays to the same state.
//!
//! Opponents are either **bots** (they react, with an optional skill
//! profile) or **scripted**: they play recorded commands, for example the
//! real opponent's movement in the source match (a historical trajectory,
//! blind to the player). A delay keeps an opponent still before it starts.

use crate::record::{Origin, OriginKind, Recorder, ReplayHeader, SimInput, apply};
use ps_sim::GameEvent;
use ps_sim::bots::BotTuning;
use ps_sim::data::GameData;
use ps_sim::level::Level;
use ps_sim::sim::{Sim, SimConfig};
use ps_sim::training::{Loadout, Teleport};
use ps_sim_core::cmd::UserCmd;
use ps_sim_core::{MAX_PLAYERS, PlayerId, Team, Vec3, ViewAngles};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const VERSION: u32 = 1;
/// Most opponents in one scenario.
pub const MAX_OPPONENTS: usize = 9;
/// Longest scenario (s).
pub const MAX_TIME_S: f32 = 120.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    pub version: u32,
    pub id: String,
    pub title: String,
    pub map: String,
    /// The real situation it comes from, if any.
    pub source: Option<Source>,
    pub player: Actor,
    pub opponents: Vec<Opponent>,
    pub time_limit_s: f32,
    pub success: Success,
    /// Metric ids of the analytics registry evaluated on the attempt.
    pub metrics: Vec<String>,
    /// 0 (easy) to 1 (hard): the tuning of bots without an explicit one.
    pub difficulty: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// SHA-256 of the source replay, hexadecimal.
    pub replay_digest: Option<String>,
    pub match_id: Option<String>,
    pub tick: u32,
    pub slot: u8,
    /// What the scenario trains, e.g. `death_cause.multiple_exposure`.
    pub finding: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Actor {
    /// Feet position (game units, Y up).
    pub feet: [f32; 3],
    /// Pitch and yaw (degrees).
    pub view: [f32; 2],
    pub crouched: bool,
    pub loadout: Loadout,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Control {
    /// A bot that reacts; `None` uses the scenario's difficulty.
    Bot { tuning: Option<BotTuning> },
    /// Recorded commands, one per tick from the start (or the delay).
    Scripted { cmds: Vec<UserCmd> },
    /// Stands still where placed (a target).
    Still,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Opponent {
    pub actor: Actor,
    pub control: Control,
    /// Seconds the opponent stays still before it starts.
    pub delay_s: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Success {
    /// Every opponent must be killed.
    pub kill_all: bool,
    /// The player must be alive at the end.
    pub survive: bool,
    /// At most this much damage taken.
    pub max_damage_taken: Option<u32>,
    /// At least this many hits.
    pub min_hits: Option<u32>,
}

/// Result of one attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub scenario: String,
    pub success: bool,
    /// `all_killed`, `died`, `time_up`, `damage`, `hits`.
    pub reason: String,
    pub ticks: u32,
    pub kills: u32,
    pub damage_dealt: u32,
    pub damage_taken: u32,
    pub shots: u32,
    pub hits: u32,
    pub headshots: u32,
    /// Seconds from the start to the first kill.
    pub time_to_first_kill_s: Option<f32>,
}

fn finite(v: &[f32]) -> bool {
    v.iter().all(|x| x.is_finite())
}

impl Scenario {
    /// Checks the scenario against the game data: version, map, weapons,
    /// limits, and that every actor fits where it is placed.
    pub fn validate(&self, data: &GameData) -> Result<(), String> {
        if self.version != VERSION {
            return Err(format!(
                "version de scénario {} non prise en charge",
                self.version
            ));
        }
        if self.id.is_empty() || self.id.len() > 96 {
            return Err("identifiant de scénario invalide".into());
        }
        let def = data
            .maps
            .get(&self.map)
            .ok_or_else(|| format!("carte inconnue {}", self.map))?;
        if self.opponents.len() > MAX_OPPONENTS {
            return Err(format!("au plus {MAX_OPPONENTS} adversaires"));
        }
        if !(self.time_limit_s > 0.0 && self.time_limit_s <= MAX_TIME_S) {
            return Err(format!("durée hors limites (0–{MAX_TIME_S} s)"));
        }
        if !(0.0..=1.0).contains(&self.difficulty) {
            return Err("difficulté hors de [0, 1]".into());
        }
        let level = Level::build(def.clone(), &data.materials, &data.movement)
            .map_err(|e| e.to_string())?;
        let actors = std::iter::once(&self.player).chain(self.opponents.iter().map(|o| &o.actor));
        for (i, a) in actors.enumerate() {
            if !finite(&a.feet) || !finite(&a.view) {
                return Err(format!("acteur {i} : valeurs non finies"));
            }
            for w in &a.loadout.weapons {
                data.catalog
                    .by_name(w)
                    .ok_or_else(|| format!("acteur {i} : arme inconnue {w}"))?;
            }
            let feet = Vec3::from_array(a.feet);
            if !level.def.bounds().contains(feet) {
                return Err(format!("acteur {i} : hors de la carte"));
            }
            let (mins, maxs) = ps_movement::controller::hull_for(&data.movement, a.crouched);
            if level.world.box_in_solid(feet, mins, maxs) {
                return Err(format!("acteur {i} : position dans un mur"));
            }
        }
        for o in &self.opponents {
            if !(0.0..=MAX_TIME_S).contains(&o.delay_s) {
                return Err("délai hors limites".into());
            }
            if let Control::Bot { tuning: Some(t) } = &o.control {
                t.validate()?;
            }
            if let Control::Scripted { cmds } = &o.control
                && cmds.len() > (MAX_TIME_S * 128.0) as usize
            {
                return Err("script trop long".into());
            }
        }
        Ok(())
    }

    /// Header of the attempt replays (training rules on the scenario's map).
    pub fn header(&self, data: &GameData, game_version: &str) -> Result<ReplayHeader, String> {
        let rules = data.rules_profile("training")?;
        Ok(ReplayHeader {
            game_version: game_version.to_string(),
            map: self.map.clone(),
            profile: "training".into(),
            rules,
            sim: SimConfig {
                bots: Some(BotTuning::from_difficulty(self.difficulty)),
                ..SimConfig::default()
            },
            seed: fnv64(self.id.as_bytes()),
            data_fingerprint: data.fingerprint(),
            started_unix: 0,
        })
    }

    fn actor_inputs(slot: u8, a: &Actor) -> [SimInput; 2] {
        [
            SimInput::Teleport {
                slot,
                to: Teleport {
                    feet: Vec3::from_array(a.feet),
                    view: ViewAngles::new(a.view[0], a.view[1]),
                    crouched: a.crouched,
                },
            },
            SimInput::Loadout {
                slot,
                loadout: a.loadout.clone(),
            },
        ]
    }
}

fn fnv64(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// A scenario being played, step by step (the game's local server, or a
/// headless policy).
pub struct Run {
    pub scenario: Scenario,
    pub sim: Sim,
    rec: Recorder<Vec<u8>>,
    cmds: Vec<Option<UserCmd>>,
    start: u32,
    /// Opponent slots and whether they have started.
    opponents: Vec<(u8, bool)>,
    /// Opponents killed (training respawns them: count each once).
    killed: Vec<bool>,
    first_kill: Option<u32>,
    taken: u32,
    done: Option<Attempt>,
    out_events: Vec<(u32, GameEvent)>,
    out_shots: Vec<ps_sim::ShotReport>,
}

/// The slot of the player in a scenario.
pub const PLAYER_SLOT: u8 = 0;

impl Run {
    pub fn start(
        data: Arc<GameData>,
        scenario: Scenario,
        game_version: &str,
    ) -> Result<Run, String> {
        scenario.validate(&data)?;
        let header = scenario.header(&data, game_version)?;
        let def = data.maps[&scenario.map].clone();
        let level = Arc::new(
            Level::build(def, &data.materials, &data.movement).map_err(|e| e.to_string())?,
        );
        let mut sim = Sim::new(
            data.clone(),
            level,
            header.rules.clone(),
            header.sim.clone(),
            header.seed,
        )?;
        let origin = Origin {
            kind: OriginKind::Scenario,
            parent_digest: None,
            parent_tick: scenario.source.as_ref().map_or(0, |s| s.tick),
            slot: Some(PLAYER_SLOT),
            note: scenario.id.clone(),
        };
        let mut rec =
            Recorder::with_origin(Vec::new(), &header, Some(&origin)).map_err(|e| e.to_string())?;
        let mut inputs = vec![SimInput::Join {
            slot: PLAYER_SLOT,
            name: "Joueur".into(),
            bot: false,
            team: Some(Team::Attack),
        }];
        let mut opponents = Vec::new();
        for i in 0..scenario.opponents.len() {
            let slot = 1 + i as u8;
            // Every opponent joins as a human (still), and is handed to a bot
            // when its delay is over.
            inputs.push(SimInput::Join {
                slot,
                name: format!("Adversaire {}", i + 1),
                bot: false,
                team: Some(Team::Defense),
            });
            opponents.push((slot, false));
        }
        for i in &inputs {
            apply(&mut sim, i)?;
            rec.input(sim.tick, i.clone());
        }
        // Players spawn on the first step; place them right after it.
        let mut cmds: Vec<Option<UserCmd>> = (0..MAX_PLAYERS).map(|_| None).collect();
        rec.step_sim(&sim, &cmds).map_err(|e| e.to_string())?;
        sim.step(&mut cmds);
        sim.drain();
        let mut place = Scenario::actor_inputs(PLAYER_SLOT, &scenario.player).to_vec();
        for (i, o) in scenario.opponents.iter().enumerate() {
            place.extend(Scenario::actor_inputs(1 + i as u8, &o.actor));
        }
        for i in &place {
            apply(&mut sim, i)?;
            rec.input(sim.tick, i.clone());
        }
        let start = sim.tick;
        Ok(Run {
            scenario,
            sim,
            rec,
            cmds,
            start,
            killed: vec![false; opponents.len()],
            opponents,
            first_kill: None,
            taken: 0,
            done: None,
            out_events: Vec::new(),
            out_shots: Vec::new(),
        })
    }

    pub fn tick(&self) -> u32 {
        self.sim.tick - self.start
    }

    pub fn result(&self) -> Option<&Attempt> {
        self.done.as_ref()
    }

    /// Simulates one tick with the player's live command (`None` holds the
    /// last one). Returns the attempt once it is over.
    pub fn step(&mut self, live: Option<UserCmd>) -> Result<Option<&Attempt>, String> {
        if self.done.is_some() {
            return Ok(self.done.as_ref());
        }
        let rate = self.sim.rate.hz() as f32;
        let t = self.tick();
        for (k, o) in self.scenario.opponents.iter().enumerate() {
            let (slot, started) = self.opponents[k];
            let begin = (o.delay_s * rate).round() as u32;
            if t < begin {
                continue;
            }
            match &o.control {
                Control::Bot { tuning } if !started => {
                    let i = SimInput::Control {
                        slot,
                        bot: true,
                        tuning: *tuning,
                    };
                    apply(&mut self.sim, &i)?;
                    self.rec.input(self.sim.tick, i);
                    self.opponents[k].1 = true;
                }
                Control::Scripted { cmds } => {
                    if let Some(c) = cmds.get((t - begin) as usize) {
                        let mut c = c.clone();
                        c.tick = self.sim.tick;
                        self.cmds[slot as usize] = Some(c);
                    }
                }
                _ => {}
            }
        }
        if let Some(mut c) = live {
            c.tick = self.sim.tick;
            self.cmds[PLAYER_SLOT as usize] = Some(c);
        }
        self.rec
            .step_sim(&self.sim, &self.cmds)
            .map_err(|e| e.to_string())?;
        let tick = self.sim.tick;
        self.sim.step(&mut self.cmds);
        let (events, shots) = self.sim.drain();
        self.out_events
            .extend(events.iter().cloned().map(|e| (tick, e)));
        self.out_shots.extend(shots);
        let me = PlayerId(PLAYER_SLOT);
        let mut died = false;
        for e in &events {
            match e {
                GameEvent::Damage { victim, amount, .. } if *victim == me => {
                    self.taken += *amount as u32
                }
                GameEvent::Kill { victim, killer, .. } => {
                    if *victim == me {
                        died = true;
                    } else {
                        if let Some(k) = self
                            .opponents
                            .iter()
                            .position(|(s, _)| PlayerId(*s) == *victim)
                        {
                            self.killed[k] = true;
                        }
                        if *killer == Some(me) && self.first_kill.is_none() {
                            self.first_kill = Some(self.tick());
                        }
                    }
                }
                _ => {}
            }
        }
        let opponents_alive = self.killed.iter().filter(|k| !**k).count();
        let limit = (self.scenario.time_limit_s * rate) as u32;
        let s = &self.scenario.success;
        let over = if died {
            Some("died")
        } else if s.kill_all && opponents_alive == 0 {
            Some("all_killed")
        } else if self.tick() >= limit {
            Some("time_up")
        } else {
            None
        };
        if let Some(why) = over {
            let p = self.sim.player(me).cloned();
            let (kills, dealt, shots, hits, hs) = p
                .as_ref()
                .map(|p| {
                    (
                        p.stats.kills,
                        p.stats.damage,
                        p.stats.shots,
                        p.stats.hits,
                        p.stats.headshots,
                    )
                })
                .unwrap_or_default();
            let mut reason = why.to_string();
            let mut ok = !(s.kill_all && opponents_alive > 0) && !(s.survive && died);
            if ok && s.max_damage_taken.is_some_and(|m| self.taken > m) {
                ok = false;
                reason = "damage".into();
            }
            if ok && s.min_hits.is_some_and(|m| hits < m) {
                ok = false;
                reason = "hits".into();
            }
            self.rec.finish(self.sim.tick).map_err(|e| e.to_string())?;
            self.done = Some(Attempt {
                scenario: self.scenario.id.clone(),
                success: ok,
                reason,
                ticks: self.tick(),
                kills,
                damage_dealt: dealt,
                damage_taken: self.taken,
                shots,
                hits,
                headshots: hs,
                time_to_first_kill_s: self.first_kill.map(|t| t as f32 / rate),
            });
        }
        Ok(self.done.as_ref())
    }

    /// Events and shots simulated since the last call (for a viewer).
    pub fn take_output(&mut self) -> (Vec<(u32, GameEvent)>, Vec<ps_sim::ShotReport>) {
        (
            std::mem::take(&mut self.out_events),
            std::mem::take(&mut self.out_shots),
        )
    }

    /// The attempt's replay (complete once the attempt is over).
    pub fn replay(self) -> Vec<u8> {
        self.rec.into_inner()
    }
}

/// Plays a scenario headless with `policy` until it is over.
pub fn run(
    data: Arc<GameData>,
    scenario: Scenario,
    mut policy: impl FnMut(&Sim, u32) -> Option<UserCmd>,
) -> Result<(Attempt, Vec<u8>), String> {
    let mut r = Run::start(data, scenario, "headless")?;
    loop {
        let live = policy(&r.sim, r.tick());
        if let Some(a) = r.step(live)? {
            let a = a.clone();
            return Ok((a, r.replay()));
        }
    }
}
