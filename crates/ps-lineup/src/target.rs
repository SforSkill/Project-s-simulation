//! What a lineup must achieve, and how well a trajectory achieves it.

use glam::Vec3;
use ps_sim::SmokeVolume;
use ps_weapons::GrenadeKind;
use serde::{Deserialize, Serialize};

use crate::throw::{Outcome, Trajectory};
use crate::world::LineupWorld;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Target {
    /// The grenade must end within `radius` of `pos` (3D distance).
    Point { pos: Vec3, radius: f32 },
    /// A zone to cover. For a smoke, the share of the zone filled by the real
    /// smoke volume (`SmokeVolume::fill`) once expanded must reach
    /// `min_coverage`; for other grenades, the end point must lie inside.
    Area {
        min: Vec3,
        max: Vec3,
        min_coverage: f32,
    },
}

/// Effect of one trajectory on a target.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    /// All hard constraints met: detonated, and close enough or covering enough.
    pub valid: bool,
    /// 0..1, 1 = dead centre (point) or full coverage (area).
    pub accuracy: f32,
    /// Distance from the end point to the target (0 inside an area).
    pub miss: f32,
    /// Smoke coverage of an area, when computed.
    pub coverage: Option<f32>,
}

/// Penalty added to the objective of a throw that never detonates usefully,
/// so that the search still sees which of two misses is closer.
const NOT_DETONATED: f32 = 100_000.0;

impl Target {
    pub fn center(&self) -> Vec3 {
        match *self {
            Target::Point { pos, .. } => pos,
            Target::Area { min, max, .. } => (min + max) * 0.5,
        }
    }

    /// Typical size, used to scale tolerances.
    pub fn size(&self) -> f32 {
        match *self {
            Target::Point { radius, .. } => radius,
            Target::Area { min, max, .. } => {
                ((max - min) * Vec3::new(1.0, 0.0, 1.0)).length() * 0.5
            }
        }
    }

    fn distance(&self, p: Vec3) -> f32 {
        match *self {
            Target::Point { pos, .. } => pos.distance(p),
            Target::Area { min, max, .. } => {
                let lo = min.min(max);
                let hi = min.max(max);
                p.distance(p.clamp(lo, hi))
            }
        }
    }

    pub fn evaluate(&self, world: &LineupWorld, kind: GrenadeKind, traj: &Trajectory) -> Effect {
        let miss = self.distance(traj.end);
        let detonated = traj.outcome == Outcome::Detonated;
        match *self {
            Target::Point { radius, .. } => {
                let accuracy = (1.0 - miss / radius.max(1.0)).clamp(0.0, 1.0);
                Effect {
                    valid: detonated && miss <= radius,
                    accuracy,
                    miss,
                    coverage: None,
                }
            }
            Target::Area {
                min,
                max,
                min_coverage,
            } => {
                if kind == GrenadeKind::Smoke {
                    // Only worth a flood fill when the smoke can reach the zone.
                    let coverage = if detonated && miss <= world.smoke.radius {
                        smoke_coverage(world, traj.end, min, max)
                    } else {
                        0.0
                    };
                    Effect {
                        valid: detonated && coverage >= min_coverage,
                        accuracy: coverage,
                        miss,
                        coverage: Some(coverage),
                    }
                } else {
                    let size = self.size().max(1.0);
                    Effect {
                        valid: detonated && miss == 0.0,
                        accuracy: (1.0 - miss / size).clamp(0.0, 1.0),
                        miss,
                        coverage: None,
                    }
                }
            }
        }
    }

    /// Search objective (lower is better).
    pub fn objective(&self, effect: &Effect, traj: &Trajectory) -> f32 {
        let base = match (self, effect.coverage) {
            (Target::Area { .. }, Some(c)) => effect.miss + (1.0 - c) * self.size(),
            _ => effect.miss,
        };
        if traj.outcome == Outcome::Detonated {
            base
        } else {
            NOT_DETONATED + base
        }
    }
}

/// Share of the zone `[min, max]` inside the smoke that detonates at `center`,
/// once fully expanded. Sampled on a grid of at most ~512 points.
pub fn smoke_coverage(world: &LineupWorld, center: Vec3, min: Vec3, max: Vec3) -> f32 {
    let lo = min.min(max);
    let hi = min.max(max);
    let size = (hi - lo).max(Vec3::splat(1.0));
    let vol = SmokeVolume::fill(1, center, &world.level.world, &world.smoke, 0.0);
    let t = world.smoke.expand_time as f64 + 0.05;
    let step = (size.x * size.y.max(16.0) * size.z / 512.0)
        .cbrt()
        .max(world.smoke.voxel * 0.5);
    let n = (size / step).ceil().max(Vec3::ONE);
    let (nx, ny, nz) = (n.x as u32, n.y as u32, n.z as u32);
    let mut inside = 0u32;
    let mut total = 0u32;
    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                let f = Vec3::new(
                    (ix as f32 + 0.5) / nx as f32,
                    (iy as f32 + 0.5) / ny as f32,
                    (iz as f32 + 0.5) / nz as f32,
                );
                let p = lo + size * f;
                // Points inside walls can never hold smoke: not counted.
                if world.level.world.point_in_solid(p) {
                    continue;
                }
                total += 1;
                if vol.contains(p, t, &world.smoke) {
                    inside += 1;
                }
            }
        }
    }
    inside as f32 / total.max(1) as f32
}
