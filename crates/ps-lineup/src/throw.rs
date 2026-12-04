//! One throw, simulated tick by tick with the server's grenade code.

use glam::Vec3;
use ps_sim::grenades::{Grenade, GrenadeStep, throw_params};
use ps_sim_core::{PlayerId, Team, ViewAngles};
use ps_weapons::GrenadeKind;
use serde::{Deserialize, Serialize};

use crate::world::LineupWorld;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stance {
    Standing,
    Crouched,
}

/// Mouse buttons released to throw (`ps_weapons::controller::update_grenade`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThrowMode {
    /// Primary attack: strength 1.0.
    Full,
    /// Both buttons: strength 0.5.
    Mid,
    /// Secondary attack: strength 0.0 (underhand).
    Lob,
}

impl ThrowMode {
    pub const ALL: [ThrowMode; 3] = [ThrowMode::Full, ThrowMode::Mid, ThrowMode::Lob];

    pub fn strength(self) -> f32 {
        match self {
            ThrowMode::Full => 1.0,
            ThrowMode::Mid => 0.5,
            ThrowMode::Lob => 0.0,
        }
    }
}

/// A throw from a standing-still player.
///
/// Running and jump throws need the movement simulation to place the eye; they
/// are not supported yet (see `docs/lineup-engine.md`, limits).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ThrowSpec {
    pub kind: GrenadeKind,
    /// Feet position (bottom centre of the hull), as `setpos`.
    pub feet: Vec3,
    pub view: ViewAngles,
    pub stance: Stance,
    pub mode: ThrowMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Detonated (smoke, flash, HE) or lit on the ground (molotov).
    Detonated,
    /// Molotov burst in the air: no fire.
    Fizzled,
    /// Left the map bounds.
    OutOfBounds,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trajectory {
    /// Grenade position at the end of every tick, starting with the release point.
    pub points: Vec<Vec3>,
    /// Positions after each contact (wall, floor, ceiling).
    pub bounces: Vec<Vec3>,
    pub end: Vec3,
    /// Seconds from release to `end`.
    pub flight_time: f32,
    pub outcome: Outcome,
}

/// Tick at which [`simulate`] releases the grenade. The value only shifts the
/// clock; `tests/fidelity.rs` proves the result matches a `Sim` at any tick.
pub const DEFAULT_THROW_TICK: u32 = 1024;

/// Simulates `spec`, released at the start of tick [`DEFAULT_THROW_TICK`].
pub fn simulate(world: &LineupWorld, spec: &ThrowSpec) -> Trajectory {
    simulate_at(world, spec, DEFAULT_THROW_TICK, true)
}

/// Same as [`simulate`] without recording the per-tick points (faster).
pub fn simulate_end(world: &LineupWorld, spec: &ThrowSpec) -> Trajectory {
    simulate_at(world, spec, DEFAULT_THROW_TICK, false)
}

/// Mirrors `Sim::throw_grenade` then `Sim::update_grenades`: the grenade is
/// created at the start of tick `tick` and stepped the same tick.
pub fn simulate_at(world: &LineupWorld, spec: &ThrowSpec, tick: u32, record: bool) -> Trajectory {
    let eye = world.eye(spec.feet, spec.stance);
    let t0 = tick as f64 * world.dt;
    let (pos, vel) = throw_params(
        eye,
        spec.view,
        Vec3::ZERO,
        spec.mode.strength(),
        &world.grenades,
        &world.level.world,
    );
    let mut g = Grenade {
        id: 1,
        kind: spec.kind,
        thrower: PlayerId(0),
        team: Team::Attack,
        pos,
        vel,
        thrown_at: t0,
        rest_since: None,
        bounces: 0,
    };
    let dt = world.dt as f32;
    let gravity = world.movement.gravity;
    let mut points = Vec::new();
    if record {
        points.push(pos);
    }
    let mut bounces = Vec::new();
    // Every kind ends on its own (fuse, molotov air time, smoke 6 s cap); the
    // limit only guards against a configuration that would never end.
    let max_ticks = (30.0 / world.dt).ceil() as u32;
    let mut outcome = Outcome::OutOfBounds;
    let mut k = 0;
    while k < max_ticks {
        let now = (tick + k) as f64 * world.dt;
        k += 1;
        if !world.bounds.contains(g.pos) {
            outcome = Outcome::OutOfBounds;
            break;
        }
        let before = g.bounces;
        let step = g.step(
            dt,
            now + dt as f64,
            &world.grenades,
            gravity,
            &world.level.world,
        );
        if record {
            points.push(g.pos);
        }
        if g.bounces != before {
            bounces.push(g.pos);
        }
        match step {
            GrenadeStep::Flying => continue,
            GrenadeStep::Detonate => {
                outcome = Outcome::Detonated;
                break;
            }
            GrenadeStep::Fizzle => {
                outcome = Outcome::Fizzled;
                break;
            }
        }
    }
    Trajectory {
        points,
        bounces,
        end: g.pos,
        flight_time: (k as f64 * world.dt) as f32,
        outcome,
    }
}
