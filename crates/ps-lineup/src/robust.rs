//! Does the lineup still work when a human reproduces it imperfectly?

use glam::Vec3;
use ps_sim_core::{DetRng, ViewAngles};
use serde::{Deserialize, Serialize};

use crate::target::Target;
use crate::throw::{ThrowSpec, simulate_end};
use crate::world::LineupWorld;

/// Human reproduction errors, as Gaussian standard deviations.
///
/// The defaults are assumptions, not measurements: they must be replaced by the
/// errors observed in reproduction tests (`docs/lineup-engine.md`, calibration).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ErrorModel {
    /// Horizontal placement error, world units.
    pub pos_sigma: f32,
    /// Aim error on yaw and on pitch, degrees.
    pub angle_sigma_deg: f32,
}

impl ErrorModel {
    /// Error for a placement anchored with `pos_tolerance` and an aim with or
    /// without a crosshair landmark.
    pub fn for_lineup(pos_tolerance: f32, has_crosshair_anchor: bool) -> Self {
        Self {
            pos_sigma: pos_tolerance.max(0.25),
            angle_sigma_deg: if has_crosshair_anchor { 0.25 } else { 1.0 },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Robustness {
    /// Perturbed reproductions counted in the rate: the throws performed, plus
    /// the placements that left the floor (a player stepping off a ledge does
    /// not throw from the intended spot: a reproduction failure).
    pub trials: u32,
    pub successes: u32,
    /// Perturbed placements that are physically impossible (hull inside a
    /// wall): the error model drew a spot no player can occupy. Reported, not
    /// counted in `trials`. A high share means the Gaussian model is a poor
    /// fit next to this wall, not that the lineup is robust.
    #[serde(default)]
    pub invalid: u32,
    pub rate: f32,
    /// 95 % Wilson score interval of the success rate.
    pub ci_low: f32,
    pub ci_high: f32,
    pub seed: u64,
}

/// 95 % Wilson score interval.
pub fn wilson(successes: u32, trials: u32) -> (f32, f32) {
    if trials == 0 {
        return (0.0, 1.0);
    }
    let n = trials as f64;
    let p = successes as f64 / n;
    let z = 1.959_964f64;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let centre = (p + z2 / (2.0 * n)) / denom;
    let half = z * ((p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt()) / denom;
    (
        ((centre - half).max(0.0)) as f32,
        ((centre + half).min(1.0)) as f32,
    )
}

fn gaussian(rng: &mut DetRng) -> f32 {
    // Box–Muller; `1 - u` keeps the logarithm finite.
    let u1 = 1.0 - rng.next_f32();
    let u2 = rng.next_f32();
    (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
}

/// Monte Carlo: perturbs placement and aim, runs the native simulation, counts
/// the throws that still meet the target. Stops early once the interval is
/// narrower than `ci_width` (after at least 32 trials), or at `max_trials`.
pub fn robustness(
    world: &LineupWorld,
    spec: &ThrowSpec,
    target: &Target,
    model: ErrorModel,
    max_trials: u32,
    ci_width: f32,
    seed: u64,
) -> Robustness {
    let mut rng = DetRng::for_key(seed, 0x6c69_6e65, 0x7570);
    let (mut trials, mut successes, mut invalid) = (0u32, 0u32, 0u32);
    while trials < max_trials && trials + invalid < max_trials * 4 {
        let off = Vec3::new(gaussian(&mut rng), 0.0, gaussian(&mut rng)) * model.pos_sigma;
        let dp = gaussian(&mut rng) * model.angle_sigma_deg;
        let dy = gaussian(&mut rng) * model.angle_sigma_deg;
        let lifted = spec.feet + off + Vec3::Y * 8.0;
        if world.in_solid(lifted + Vec3::Y, spec.stance) {
            // Inside a wall: a spot no player can occupy.
            invalid += 1;
            continue;
        }
        // No floor within reach (stepped off a ledge) or no standing there:
        // the player does not throw from the intended spot, a failure.
        let Some(feet) = world
            .snap_to_floor(lifted, spec.stance, 24.0)
            .filter(|&f| world.can_stand(f, spec.stance))
        else {
            trials += 1;
            continue;
        };
        let s = ThrowSpec {
            feet,
            view: ViewAngles::new(spec.view.pitch + dp, spec.view.yaw + dy),
            ..*spec
        };
        let traj = simulate_end(world, &s);
        trials += 1;
        if target.evaluate(world, s.kind, &traj).valid {
            successes += 1;
        }
        if trials >= 32 {
            let (lo, hi) = wilson(successes, trials);
            if hi - lo < ci_width {
                break;
            }
        }
    }
    let (ci_low, ci_high) = wilson(successes, trials);
    Robustness {
        trials,
        successes,
        invalid,
        rate: if trials == 0 {
            0.0
        } else {
            successes as f32 / trials as f32
        },
        ci_low,
        ci_high,
        seed,
    }
}

/// Success over a yaw × pitch grid around the nominal aim (placement exact).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToleranceMap {
    /// Half width of the grid, degrees.
    pub range_deg: f32,
    pub step_deg: f32,
    /// Cells per side (odd: the nominal aim is the centre cell).
    pub size: u32,
    /// Row major, pitch rows from low to high, yaw columns from low to high.
    pub ok: Vec<bool>,
    /// Contiguous working yaw interval through the centre, degrees.
    pub yaw_tolerance: f32,
    /// Contiguous working pitch interval through the centre, degrees.
    pub pitch_tolerance: f32,
}

pub fn tolerance_map(
    world: &LineupWorld,
    spec: &ThrowSpec,
    target: &Target,
    range_deg: f32,
    step_deg: f32,
) -> ToleranceMap {
    let half = (range_deg / step_deg).round().max(1.0) as i32;
    let size = (2 * half + 1) as u32;
    let mut ok = Vec::with_capacity((size * size) as usize);
    for ip in -half..=half {
        for iy in -half..=half {
            let s = ThrowSpec {
                view: ViewAngles::new(
                    spec.view.pitch + ip as f32 * step_deg,
                    spec.view.yaw + iy as f32 * step_deg,
                ),
                ..*spec
            };
            let traj = simulate_end(world, &s);
            ok.push(target.evaluate(world, s.kind, &traj).valid);
        }
    }
    let at = |ip: i32, iy: i32| ok[((ip + half) * size as i32 + (iy + half)) as usize];
    let run = |f: &dyn Fn(i32) -> bool| -> f32 {
        if !f(0) {
            return 0.0;
        }
        let mut lo = 0;
        while lo > -half && f(lo - 1) {
            lo -= 1;
        }
        let mut hi = 0;
        while hi < half && f(hi + 1) {
            hi += 1;
        }
        (hi - lo + 1) as f32 * step_deg
    };
    let yaw_tolerance = run(&|i| at(0, i));
    let pitch_tolerance = run(&|i| at(i, 0));
    ToleranceMap {
        range_deg,
        step_deg,
        size,
        ok,
        yaw_tolerance,
        pitch_tolerance,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wilson_matches_reference_values() {
        // Reference: Wilson (1927), n = 10, x = 10 → [0.7225, 1.0].
        let (lo, hi) = wilson(10, 10);
        assert!((lo - 0.7225).abs() < 1e-3, "{lo}");
        assert_eq!(hi, 1.0);
        // x = 5, n = 10 → [0.2366, 0.7634].
        let (lo, hi) = wilson(5, 10);
        assert!((lo - 0.2366).abs() < 1e-3 && (hi - 0.7634).abs() < 1e-3);
        assert_eq!(wilson(0, 0), (0.0, 1.0));
    }

    #[test]
    fn gaussian_is_centred_and_unit() {
        let mut rng = DetRng::for_key(1, 2, 3);
        let n = 20_000;
        let xs: Vec<f32> = (0..n).map(|_| gaussian(&mut rng)).collect();
        let mean = xs.iter().sum::<f32>() / n as f32;
        let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n as f32;
        assert!(mean.abs() < 0.03, "{mean}");
        assert!((var - 1.0).abs() < 0.05, "{var}");
    }
}
