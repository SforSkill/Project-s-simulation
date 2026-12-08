//! One throw, simulated tick by tick with the server's grenade code.

use glam::Vec3;
use ps_movement::MoveState;
use ps_movement::controller::{MoveInput, simulate_segment};
use ps_sim::collide::PlayerWorld;
use ps_sim::grenades::{Grenade, GrenadeStep, throw_params};
use ps_sim_core::cmd::Buttons;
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

/// Movement keys held, on the player's own axes: each in {-1, 0, 1}.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct MoveKeys {
    /// 1 = forward (W), -1 = back (S).
    pub forward: i8,
    /// 1 = right (D), -1 = left (A).
    pub right: i8,
}

impl MoveKeys {
    pub const FORWARD: MoveKeys = MoveKeys {
        forward: 1,
        right: 0,
    };

    pub fn buttons(self) -> u32 {
        let mut b = 0;
        match self.forward.signum() {
            1 => b |= Buttons::FORWARD,
            -1 => b |= Buttons::BACK,
            _ => {}
        }
        match self.right.signum() {
            1 => b |= Buttons::RIGHT,
            -1 => b |= Buttons::LEFT,
            _ => {}
        }
        b
    }

    pub fn is_none(self) -> bool {
        self.forward == 0 && self.right == 0
    }
}

/// What the thrower does before the release. Every motion starts from rest at
/// [`ThrowSpec::feet`], aim fixed on [`ThrowSpec::view`], and is simulated by
/// the server's own movement code (`ps_movement::controller::simulate_segment`).
/// Times are whole ticks: the release happens at the start of a tick, the way
/// `tests/fidelity.rs` proves bit-identical.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Motion {
    /// Standing still (the default, and every lineup saved before schema 2).
    #[default]
    Still,
    /// Keys held for `ticks` ticks, then the release while moving.
    Run {
        keys: MoveKeys,
        walk: bool,
        ticks: u32,
    },
    /// Jump from rest; release `release_tick` ticks after the jump key
    /// (0 = same tick, the "jumpthrow" bind).
    Jump { release_tick: u32 },
    /// Keys held `run_ticks` ticks, jump (keys still held), release
    /// `release_tick` ticks after the jump.
    RunJump {
        keys: MoveKeys,
        run_ticks: u32,
        release_tick: u32,
    },
    /// A release state taken as it is (import from the game's `getstate` or
    /// from a replay): the player is at `feet` with this velocity. Not a
    /// reproducible instruction by itself.
    Release { velocity: Vec3 },
}

/// Longest scripted motion, ticks (4 s at 128 Hz): beyond it nobody times a throw.
pub const MAX_MOTION_TICKS: u32 = 512;

impl Motion {
    /// Ticks between the start of the motion and the release.
    pub fn ticks(&self) -> u32 {
        match *self {
            Motion::Still | Motion::Release { .. } => 0,
            Motion::Run { ticks, .. } => ticks,
            Motion::Jump { release_tick } => release_tick,
            Motion::RunJump {
                run_ticks,
                release_tick,
                ..
            } => run_ticks + release_tick,
        }
    }

    pub fn jumps(&self) -> bool {
        matches!(self, Motion::Jump { .. } | Motion::RunJump { .. })
    }

    pub fn moves(&self) -> bool {
        match *self {
            Motion::Run { keys, .. } | Motion::RunJump { keys, .. } => !keys.is_none(),
            Motion::Release { velocity } => velocity != Vec3::ZERO,
            _ => false,
        }
    }

    /// Bounded and finite (checked on anything coming from outside).
    pub fn validate(&self) -> Result<(), String> {
        if let Motion::Release { velocity } = self
            && !velocity.is_finite()
        {
            return Err("vitesse non finie".into());
        }
        if self.ticks() > MAX_MOTION_TICKS {
            return Err(format!(
                "mouvement trop long ({} ticks, maximum {MAX_MOTION_TICKS})",
                self.ticks()
            ));
        }
        Ok(())
    }

    /// Same motion with the release moved by `delta` ticks (timing error).
    pub fn shifted(self, delta: i32) -> Motion {
        let sh = |t: u32| (t as i64 + delta as i64).clamp(0, MAX_MOTION_TICKS as i64) as u32;
        match self {
            Motion::Run { keys, walk, ticks } => Motion::Run {
                keys,
                walk,
                ticks: sh(ticks).max(1),
            },
            Motion::Jump { release_tick } => Motion::Jump {
                release_tick: sh(release_tick),
            },
            Motion::RunJump {
                keys,
                run_ticks,
                release_tick,
            } => Motion::RunJump {
                keys,
                run_ticks,
                release_tick: sh(release_tick),
            },
            m => m,
        }
    }
}

/// A throw: where the player starts, the aim, the stance, the buttons and the
/// motion before the release.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ThrowSpec {
    pub kind: GrenadeKind,
    /// Feet position (bottom centre of the hull), as `setpos`.
    pub feet: Vec3,
    pub view: ViewAngles,
    pub stance: Stance,
    pub mode: ThrowMode,
    #[serde(default)]
    pub motion: Motion,
}

impl ThrowSpec {
    /// A throw from a standing-still player.
    pub fn still(
        kind: GrenadeKind,
        feet: Vec3,
        view: ViewAngles,
        stance: Stance,
        mode: ThrowMode,
    ) -> Self {
        Self {
            kind,
            feet,
            view,
            stance,
            mode,
            motion: Motion::Still,
        }
    }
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
    /// Thrower's feet at the end of every tick of the motion, from the start
    /// position to the release (empty for a still throw or when not recorded).
    #[serde(default)]
    pub thrower: Vec<Vec3>,
    /// Ticks of motion before the release (0 for a still throw).
    #[serde(default)]
    pub release_tick: u32,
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

/// Where and how the grenade leaves the hand: the eye and the player's
/// velocity at the start of the release tick, the ticks of motion before it,
/// and the feet after every tick (when `record`).
///
/// Mirrors `Sim::run_cmd`: one command per tick, constant buttons and aim, the
/// speed cap of the grenade in hand, no other player. `None` when the motion
/// cannot start (no floor under `feet`).
pub fn release_state(
    world: &LineupWorld,
    spec: &ThrowSpec,
    record: bool,
) -> Option<(Vec3, Vec3, u32, Vec<Vec3>)> {
    let crouch = spec.stance == Stance::Crouched;
    match spec.motion {
        Motion::Still => return Some((world.eye(spec.feet, spec.stance), Vec3::ZERO, 0, vec![])),
        Motion::Release { velocity } => {
            return Some((world.eye(spec.feet, spec.stance), velocity, 0, vec![]));
        }
        _ => {}
    }
    let mut mv = rest_state(world, spec.feet, spec.stance)?;
    let duck = if crouch { Buttons::DUCK } else { 0 };
    let attack = match spec.mode {
        ThrowMode::Full => Buttons::ATTACK,
        ThrowMode::Mid => Buttons::ATTACK | Buttons::ATTACK2,
        ThrowMode::Lob => Buttons::ATTACK2,
    };
    // Buttons of each tick before the release.
    let (keys, walk, run, jump_at, total) = match spec.motion {
        Motion::Run { keys, walk, ticks } => (keys, walk, ticks, None, ticks),
        Motion::Jump { release_tick } => (MoveKeys::default(), false, 0, Some(0), release_tick),
        Motion::RunJump {
            keys,
            run_ticks,
            release_tick,
        } => (
            keys,
            false,
            run_ticks + release_tick,
            Some(run_ticks),
            run_ticks + release_tick,
        ),
        Motion::Still | Motion::Release { .. } => unreachable!(),
    };
    let speed = world.carry_speed(spec.kind);
    let pw = PlayerWorld {
        world: &world.level.world,
        boxes: &[],
    };
    let mut path = Vec::new();
    for k in 0..total {
        let mut b = duck | attack;
        if k < run {
            b |= keys.buttons();
            if walk {
                b |= Buttons::WALK;
            }
        }
        if jump_at.is_some_and(|j| k >= j) {
            b |= Buttons::JUMP;
        }
        let input = MoveInput {
            buttons: Buttons(b),
            view: spec.view,
            max_speed: speed,
            frozen: false,
            dt: world.dt as f32,
        };
        simulate_segment(&mut mv, &input, &world.movement, &pw);
        if record {
            path.push(mv.origin);
        }
    }
    // A "jumpthrow" (release on the jump tick) jumps in the release tick
    // itself: the weapon reads the position at the start of the tick, before
    // the jump is integrated, as `Sim::run_cmd` does.
    Some((mv.eye(&world.movement), mv.velocity, total, path))
}

/// A player at rest at `feet`: the state `Sim` reaches once a player stops,
/// lands and finishes crouching (8 idle ticks of the movement code).
pub fn rest_state(world: &LineupWorld, feet: Vec3, stance: Stance) -> Option<MoveState> {
    let crouch = stance == Stance::Crouched;
    let mut mv = MoveState::new(feet);
    mv.ducked = crouch;
    mv.duck_amount = if crouch { 1.0 } else { 0.0 };
    let pw = PlayerWorld {
        world: &world.level.world,
        boxes: &[],
    };
    for _ in 0..8 {
        let input = MoveInput {
            buttons: Buttons(if crouch { Buttons::DUCK } else { 0 }),
            view: ViewAngles::default(),
            max_speed: 250.0,
            frozen: false,
            dt: world.dt as f32,
        };
        simulate_segment(&mut mv, &input, &world.movement, &pw);
    }
    (mv.on_ground && mv.velocity.length() < 1e-3).then_some(mv)
}

/// Mirrors `Sim::throw_grenade` then `Sim::update_grenades`: after the motion
/// (if any) the grenade is created at the start of tick `tick + motion ticks`
/// and stepped the same tick. A motion that cannot start gives an
/// `OutOfBounds` trajectory with no point (never valid).
pub fn simulate_at(world: &LineupWorld, spec: &ThrowSpec, tick: u32, record: bool) -> Trajectory {
    let Some((eye, player_vel, motion_ticks, thrower)) = release_state(world, spec, record) else {
        return Trajectory {
            points: vec![],
            thrower: vec![],
            release_tick: 0,
            bounces: vec![],
            end: spec.feet,
            flight_time: 0.0,
            outcome: Outcome::OutOfBounds,
        };
    };
    let tick = tick + motion_ticks;
    let t0 = tick as f64 * world.dt;
    let (pos, vel) = throw_params(
        eye,
        spec.view,
        player_vel,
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
        thrower,
        release_tick: motion_ticks,
        bounces,
        end: g.pos,
        flight_time: (k as f64 * world.dt) as f32,
        outcome,
    }
}
