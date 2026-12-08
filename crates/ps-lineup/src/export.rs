//! Saved lineups: console commands, dependency fingerprint, revalidation.

use glam::Vec3;
use ps_sim::training::Teleport;
use serde::{Deserialize, Serialize};

use crate::anchors::{PlacementStep, PositionAnchor, crosshair_anchors};
use crate::robust::Robustness;
use crate::score::Scores;
use crate::search::{CrosshairRef, Solution};
use crate::target::Target;
use crate::throw::{Stance, ThrowSpec, simulate};
use crate::world::LineupWorld;

/// Record format version (bump on an incompatible change).
pub const RECORD_SCHEMA: u32 = 1;

/// FNV-1a 64: stable across platforms and releases (unlike `DefaultHasher`).
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// What a lineup depends on. Any change sends it back to revalidation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineupDeps {
    pub map: String,
    pub map_version: u32,
    /// Collision geometry (planes, bounds, flags, materials of every brush).
    pub collision_hash: String,
    /// Grenade, smoke and movement settings that shape a throw, and the tick.
    pub physics_hash: String,
    /// Version of the simulation workspace that computed it.
    pub simulation: String,
}

impl LineupDeps {
    pub fn of(world: &LineupWorld) -> Self {
        let def = &world.level.def;
        // `Debug` of floats prints the shortest exact representation: stable.
        let geo = format!("{:?}", world.level.world.brushes);
        let m = &world.movement;
        let phys = format!(
            "{:?}|{:?}|{}|{}|{}|{}|{}",
            world.grenades,
            world.smoke,
            m.gravity,
            m.eye_height,
            m.duck_eye_height,
            m.hull_half_width,
            world.dt
        );
        Self {
            map: def.name.clone(),
            map_version: def.version,
            collision_hash: format!("{:016x}", fnv1a(geo.as_bytes())),
            physics_hash: format!("{:016x}", fnv1a(phys.as_bytes())),
            simulation: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationStatus {
    /// Dependencies unchanged, or replayed with the same result.
    Valid,
    /// Still works, but the trajectory or landing moved.
    Modified,
    /// A landmark or the spot changed: a human must check the instructions.
    ToRevalidate,
    /// No longer reaches the target.
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineupRecord {
    pub schema: u32,
    /// Content address: same throw on the same dependencies = same id.
    pub id: String,
    pub spec: ThrowSpec,
    pub target: Target,
    pub position: PositionAnchor,
    pub placement: Vec<PlacementStep>,
    pub crosshair: Option<CrosshairRef>,
    pub end: Vec3,
    pub flight_time: f32,
    pub robustness: Robustness,
    pub scores: Scores,
    pub deps: LineupDeps,
    pub status: ValidationStatus,
}

impl LineupRecord {
    pub fn from_solution(world: &LineupWorld, target: &Target, s: &Solution) -> Self {
        let deps = LineupDeps::of(world);
        let key = format!("{:?}|{}|{}", s.spec, deps.collision_hash, deps.physics_hash);
        Self {
            schema: RECORD_SCHEMA,
            id: format!("{:016x}", fnv1a(key.as_bytes())),
            spec: s.spec,
            target: *target,
            position: s.position.clone(),
            placement: s.placement.clone(),
            crosshair: s.crosshair.clone(),
            end: s.trajectory.end,
            flight_time: s.trajectory.flight_time,
            robustness: s.robustness,
            scores: s.scores,
            deps,
            status: ValidationStatus::Valid,
        }
    }

    /// Console block reproducing the throw position and aim (practice only:
    /// the game must refuse these commands outside training sessions).
    pub fn commands(&self) -> String {
        console_commands(&self.spec)
    }
}

/// `setpos` (feet), `setang` (pitch yaw roll, degrees, Project S convention:
/// Y up, yaw 0 = −Z, positive pitch looks up) and `setstance`, in the format
/// of the training commands (`ps_sim::training`): exact numbers, so the
/// commands reproduce the lineup bit for bit.
pub fn console_commands(spec: &ThrowSpec) -> String {
    Teleport {
        feet: spec.feet,
        view: spec.view,
        crouched: spec.stance == Stance::Crouched,
    }
    .console()
}
/// Replays a saved lineup on the current map and rules.
pub fn revalidate(world: &LineupWorld, rec: &LineupRecord) -> ValidationStatus {
    let deps = LineupDeps::of(world);
    if deps == rec.deps {
        return ValidationStatus::Valid;
    }
    if deps.map != rec.deps.map || !world.can_stand(rec.spec.feet, rec.spec.stance) {
        return ValidationStatus::Incompatible;
    }
    let traj = simulate(world, &rec.spec);
    if !rec.target.evaluate(world, rec.spec.kind, &traj).valid {
        return ValidationStatus::Incompatible;
    }
    // The landmark must still be a visible convex corner at the same place.
    if let Some(x) = &rec.crosshair {
        let eye = world.eye(rec.spec.feet, rec.spec.stance);
        let still = crosshair_anchors(world, eye, x.anchor.distance + 64.0)
            .iter()
            .any(|a| a.point.distance(x.anchor.point) < 0.5);
        if !still {
            return ValidationStatus::ToRevalidate;
        }
    }
    if traj.end.distance(rec.end) <= 2.0 {
        ValidationStatus::Valid
    } else {
        ValidationStatus::Modified
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ps_sim_core::ViewAngles;
    use ps_weapons::GrenadeKind;

    #[test]
    fn fnv_reference_vectors() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn command_block_uses_engine_convention() {
        let spec = ThrowSpec {
            kind: GrenadeKind::Smoke,
            feet: Vec3::new(120.5, 0.0, -340.25),
            view: ViewAngles::new(18.4, 92.1),
            stance: Stance::Crouched,
            mode: crate::throw::ThrowMode::Full,
            motion: Default::default(),
        };
        assert_eq!(
            console_commands(&spec),
            "setpos 120.5 0 -340.25\nsetang 18.4 92.1 0\nsetstance crouched\n"
        );
    }
}
