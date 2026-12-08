//! Replay & Retry: take back control of a player at any instant of a
//! recorded match and play on, in the same simulation.
//!
//! A retry starts from the **exact** recorded state at the chosen tick
//! (positions, velocities, aim, health, armour, inventory, ammunition, recoil,
//! flash, grenades in flight, smokes, fires, bomb, round timers, random
//! stream): it is the cursor of [`Timeline::at`], not a picture of the match.
//! From there:
//! - the retried player is driven by live commands (a human in the game, or a
//!   policy in tests and analyses);
//! - the other recorded humans follow one of the [`Opponents`] policies;
//! - recorded bots keep re-deciding, since they are part of the simulation.
//!
//! Historical trajectories and adaptive behaviour are kept apart on purpose:
//! [`Opponents::Recorded`] replays what the other humans really did (a
//! *ghost* of the past: they do not react to the new action), while
//! [`Opponents::Reactive`] and [`Opponents::Behaviour`] hand them to bots that
//! react to it. Neither reproduces how those humans would have reacted to an
//! action that never happened; the result says which policy produced it.
//!
//! Every retry can be written as its own replay ([`Retry::finish`]), with an
//! [`Origin`] that points to the parent replay, which stays untouched.

use crate::branch::{Cursor, Timeline};
use crate::record::{
    Origin, OriginKind, ReplayFrame, SimInput, apply, encode_frame, encode_header,
};
use ps_replay::ReplayWriter;
use ps_sim::GameEvent;
use ps_sim::bots::BotTuning;
use ps_sim::player::Controller;
use ps_sim_core::cmd::UserCmd;
use ps_sim_core::{DetRng, PlayerId, Vec3, ViewAngles};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// What the other recorded humans do after the hand-over.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Opponents {
    /// Ghost replay: they play their recorded commands, blind to the change
    /// (historical trajectories). Once their recording ends, they hold still.
    Recorded,
    /// Reactive bots: each one is handed to a bot of the match's tuning, which
    /// re-decides from its current state.
    Reactive,
    /// Behaviour simulation: bots tuned on each player's measured behaviour
    /// (`BotTuning::from_measured`), by slot; slots not listed get the match's
    /// tuning.
    Behaviour(Vec<(u8, BotTuning)>),
}

impl Opponents {
    pub fn label(&self) -> &'static str {
        match self {
            Opponents::Recorded => "recorded",
            Opponents::Reactive => "reactive",
            Opponents::Behaviour(_) => "behaviour",
        }
    }
}

/// Where and how to retry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetryPlan {
    pub tick: u32,
    pub slot: u8,
    pub opponents: Opponents,
}

/// A recorded pose, to draw the past next to the new attempt.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GhostPose {
    pub tick: u32,
    pub feet: Vec3,
    pub view: ViewAngles,
    pub alive: bool,
    pub crouched: bool,
    pub health: i32,
}

/// The recorded poses of `slot` on `from..to`, every `every` ticks: the ghost
/// of the original attempt.
pub fn ghost(
    tl: &Timeline,
    slot: u8,
    from: u32,
    to: u32,
    every: u32,
) -> Result<Vec<GhostPose>, String> {
    let every = every.max(1);
    let to = to.min(tl.end());
    let mut c = tl.at(from.min(to))?;
    let mut out = Vec::new();
    let mut noop = |_: u32, _: &mut [Option<UserCmd>]| {};
    while c.sim.tick <= to {
        if (c.sim.tick - from.min(to)).is_multiple_of(every)
            && let Some(p) = c.sim.player(PlayerId(slot))
        {
            out.push(GhostPose {
                tick: c.sim.tick,
                feet: p.mv.origin,
                view: p.view,
                alive: p.alive,
                crouched: p.mv.ducked,
                health: p.health,
            });
        }
        if c.sim.tick == to {
            break;
        }
        tl.step(&mut c, &mut noop, true)?;
    }
    Ok(out)
}

/// A retry in progress.
pub struct Retry {
    tl: Arc<Timeline>,
    pub plan: RetryPlan,
    pub cursor: Cursor,
    /// Slots handed to bots (their recorded commands are dropped).
    bots: Vec<u8>,
    /// The hand-over inputs, applied at the start tick.
    pub handover: Vec<SimInput>,
    frames: Vec<ReplayFrame>,
    pub events: Vec<(u32, GameEvent)>,
}

impl Retry {
    /// Builds the start state: the recorded match at `plan.tick`, then the
    /// hand-over (`SimInput::Control`) of the retried player and, for
    /// reactive or behaviour opponents, of every other recorded human.
    pub fn start(tl: Arc<Timeline>, plan: RetryPlan) -> Result<Retry, String> {
        let mut cursor = tl.at(plan.tick)?;
        let me = cursor
            .sim
            .player(PlayerId(plan.slot))
            .ok_or_else(|| format!("aucun joueur dans l'emplacement {}", plan.slot))?;
        if me.controller == Controller::Dummy {
            return Err("une cible d'entraînement ne se reprend pas".into());
        }
        let mut handover = Vec::new();
        if me.controller == Controller::Bot {
            handover.push(SimInput::Control {
                slot: plan.slot,
                bot: false,
                tuning: None,
            });
        }
        let humans: Vec<u8> = cursor
            .sim
            .iter_players()
            .filter(|p| p.controller == Controller::Human && p.id.0 != plan.slot)
            .map(|p| p.id.0)
            .collect();
        let mut bots = Vec::new();
        match &plan.opponents {
            Opponents::Recorded => {}
            Opponents::Reactive => {
                for s in &humans {
                    handover.push(SimInput::Control {
                        slot: *s,
                        bot: true,
                        tuning: None,
                    });
                    bots.push(*s);
                }
            }
            Opponents::Behaviour(t) => {
                for s in &humans {
                    let tuning = t.iter().find(|(x, _)| x == s).map(|(_, t)| *t);
                    handover.push(SimInput::Control {
                        slot: *s,
                        bot: true,
                        tuning,
                    });
                    bots.push(*s);
                }
            }
        }
        for i in &handover {
            apply(&mut cursor.sim, i)?;
        }
        // The retried player starts from their last recorded command (held
        // buttons and aim), like a client that has not sent anything yet.
        for s in &bots {
            cursor.cmds[*s as usize] = None;
        }
        Ok(Retry {
            tl,
            plan,
            cursor,
            bots,
            handover,
            frames: Vec::new(),
            events: Vec::new(),
        })
    }

    pub fn tick(&self) -> u32 {
        self.cursor.sim.tick
    }

    pub fn timeline(&self) -> &Timeline {
        &self.tl
    }

    /// Simulates one tick: recorded inputs and commands for the ghosts, no
    /// command for the slots handed to bots (they decide), `live` for the
    /// retried player (`None` holds their last command).
    pub fn step(&mut self, live: Option<UserCmd>) -> Result<Vec<GameEvent>, String> {
        let slot = self.plan.slot as usize;
        let bots = self.bots.clone();
        let tick = self.cursor.sim.tick;
        let first = self.frames.is_empty();
        // The retried player's recorded commands are ignored: the live
        // command, or else their last one, held.
        let mine = live.or_else(|| self.cursor.cmds[slot].clone());
        let mut edit = |_: u32, cmds: &mut [Option<UserCmd>]| {
            cmds[slot] = mine.clone();
            for b in &bots {
                cmds[*b as usize] = None;
            }
        };
        let tl = self.tl.clone();
        let ev = tl.step(&mut self.cursor, &mut edit, false)?;
        self.frames.push(ReplayFrame {
            tick,
            inputs: if first {
                self.handover.clone()
            } else {
                Vec::new()
            },
            cmds: self.cursor.last_cmds.clone(),
        });
        self.events.extend(ev.iter().cloned().map(|e| (tick, e)));
        Ok(ev)
    }

    /// Ends the retry and writes it as a replay: the parent's frames up to the
    /// hand-over, then what was simulated, with an `Origin::Retry`. It plays
    /// back on its own (`record::play`), to the same state.
    pub fn finish(&self, note: &str) -> Result<Vec<u8>, String> {
        let tl = &self.tl;
        let origin = Origin {
            kind: OriginKind::Retry,
            parent_digest: tl.digest,
            parent_tick: self.plan.tick,
            slot: Some(self.plan.slot),
            note: format!("{}; {note}", self.plan.opponents.label()),
        };
        let mut w = ReplayWriter::new(Vec::new(), &encode_header(&tl.header, Some(&origin)))
            .map_err(|e| e.to_string())?;
        for f in tl.frames().iter().filter(|f| f.tick < self.plan.tick) {
            w.frame(f.tick, &encode_frame(f, None))
                .map_err(|e| e.to_string())?;
        }
        // The hand-over inputs are applied before the first step: if no step
        // was simulated, write them in a frame of their own.
        if self.frames.is_empty() && !self.handover.is_empty() {
            let f = ReplayFrame {
                tick: self.plan.tick,
                inputs: self.handover.clone(),
                cmds: Vec::new(),
            };
            w.frame(f.tick, &encode_frame(&f, None))
                .map_err(|e| e.to_string())?;
        }
        for f in &self.frames {
            w.frame(f.tick, &encode_frame(f, None))
                .map_err(|e| e.to_string())?;
        }
        let end = ReplayFrame {
            tick: self.cursor.sim.tick,
            inputs: Vec::new(),
            cmds: Vec::new(),
        };
        w.frame(end.tick, &encode_frame(&end, None))
            .map_err(|e| e.to_string())?;
        w.finish(None).map_err(|e| e.to_string())?;
        Ok(w.into_inner())
    }
}

/// Outcome of one retry run, from the retried player's point of view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub variant: u32,
    /// Ticks the retried player waited before acting (variation of timing).
    pub delay: u32,
    pub survived: bool,
    pub kills: u32,
    pub damage_dealt: u32,
    pub damage_taken: u32,
    /// Tick of the retried player's death, if any.
    pub died_at: Option<u32>,
}

/// Summary of a set of variations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Variations {
    pub plan: RetryPlan,
    pub ticks: u32,
    pub runs: Vec<Outcome>,
    pub survival_rate: f64,
    pub mean_kills: f64,
}

/// Scenario variations: replays the same retry `n` times with controlled
/// changes, and counts the outcomes. Variant `i` waits `delay(i)` ticks
/// (0, 8, 16... up to `max_delay`) before following `policy`, and, for
/// reactive or behaviour opponents, gives the bots a per-variant personality
/// spread (seeded, so the set is reproducible). `policy` drives the retried
/// player: it sees the simulation and the tick, and returns a command
/// (`None` holds the last one).
pub fn variations(
    tl: Arc<Timeline>,
    plan: &RetryPlan,
    ticks: u32,
    n: u32,
    max_delay: u32,
    seed: u64,
    mut policy: impl FnMut(&ps_sim::Sim, u32) -> Option<UserCmd>,
) -> Result<Variations, String> {
    let n = n.clamp(1, 64);
    let mut runs = Vec::new();
    for i in 0..n {
        let mut p = plan.clone();
        let mut rng = DetRng::for_key(seed, 0x7A71, i as u64);
        if i > 0 {
            let jitter = |t: BotTuning, r: &mut DetRng| BotTuning {
                mechanical_skill: (t.mechanical_skill + r.range_f32(-0.1, 0.1)).clamp(0.0, 1.0),
                aggressiveness: (t.aggressiveness + r.range_f32(-0.2, 0.2)).clamp(0.0, 1.0),
                ..t
            };
            p.opponents = match &plan.opponents {
                Opponents::Recorded => Opponents::Recorded,
                Opponents::Reactive => {
                    let base = tl_tuning(&tl);
                    let slots = human_slots(&tl, plan)?;
                    Opponents::Behaviour(
                        slots
                            .into_iter()
                            .map(|s| (s, jitter(base, &mut rng)))
                            .collect(),
                    )
                }
                Opponents::Behaviour(v) => Opponents::Behaviour(
                    v.iter().map(|(s, t)| (*s, jitter(*t, &mut rng))).collect(),
                ),
            };
        }
        let delay = if n > 1 {
            (max_delay * i / (n - 1)) / 8 * 8
        } else {
            0
        };
        let mut r = Retry::start(tl.clone(), p)?;
        let me = PlayerId(plan.slot);
        let (k0, d0) = r
            .cursor
            .sim
            .player(me)
            .map(|p| (p.stats.kills, p.stats.damage))
            .unwrap_or((0, 0));
        let mut taken = 0u32;
        let mut died_at = None;
        for k in 0..ticks {
            let live = if k < delay {
                None
            } else {
                policy(&r.cursor.sim, r.tick())
            };
            let ev = r.step(live)?;
            for e in &ev {
                match e {
                    GameEvent::Damage { victim, amount, .. } if *victim == me => {
                        taken += *amount as u32
                    }
                    GameEvent::Kill { victim, .. } if *victim == me && died_at.is_none() => {
                        died_at = Some(r.tick())
                    }
                    _ => {}
                }
            }
        }
        let (k1, d1, alive) = r
            .cursor
            .sim
            .player(me)
            .map(|p| (p.stats.kills, p.stats.damage, p.alive))
            .unwrap_or((k0, d0, false));
        runs.push(Outcome {
            variant: i,
            delay,
            survived: alive && died_at.is_none(),
            kills: k1.saturating_sub(k0),
            damage_dealt: d1.saturating_sub(d0),
            damage_taken: taken,
            died_at,
        });
    }
    let survival_rate = runs.iter().filter(|r| r.survived).count() as f64 / runs.len() as f64;
    let mean_kills = runs.iter().map(|r| r.kills as f64).sum::<f64>() / runs.len() as f64;
    Ok(Variations {
        plan: plan.clone(),
        ticks,
        runs,
        survival_rate,
        mean_kills,
    })
}

fn tl_tuning(tl: &Timeline) -> BotTuning {
    tl.header
        .sim
        .bots
        .unwrap_or_else(|| BotTuning::from_difficulty(tl.header.sim.bot_difficulty))
}

fn human_slots(tl: &Timeline, plan: &RetryPlan) -> Result<Vec<u8>, String> {
    let c = tl.at(plan.tick)?;
    Ok(c.sim
        .iter_players()
        .filter(|p| p.controller == Controller::Human && p.id.0 != plan.slot)
        .map(|p| p.id.0)
        .collect())
}
