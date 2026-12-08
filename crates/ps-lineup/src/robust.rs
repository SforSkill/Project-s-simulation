//! Does the lineup still work when a human reproduces it imperfectly?

use glam::Vec3;
use ps_sim_core::{DetRng, ViewAngles};
use serde::{Deserialize, Serialize};

use crate::target::Target;
use crate::throw::{Motion, Stance, ThrowMode, ThrowSpec, simulate_end};
use crate::world::LineupWorld;

/// Human reproduction errors.
///
/// Gaussian standard deviations for the continuous errors, probabilities for
/// the discrete slips. The defaults are assumptions, not measurements: they
/// are documented in `docs/lineup-engine.md` (« Modèle d'erreur ») and must be
/// replaced by the errors fitted on reproduction attempts ([`calibrate`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ErrorModel {
    /// Horizontal placement error, world units, on X and on Z.
    pub pos_sigma: f32,
    /// Aim error, degrees: yaw and pitch (unless `pitch_sigma_deg` is set).
    pub angle_sigma_deg: f32,
    /// Pitch error when it differs from the yaw error, degrees.
    #[serde(default)]
    pub pitch_sigma_deg: Option<f32>,
    /// Release timing error for running and jump throws, milliseconds.
    #[serde(default)]
    pub timing_sigma_ms: f32,
    /// Probability of throwing in the other stance (forgot to crouch, or
    /// released before standing up).
    #[serde(default)]
    pub stance_slip: f32,
    /// Probability of pressing the wrong buttons (full / mid / lob).
    #[serde(default)]
    pub mode_slip: f32,
}

impl Default for ErrorModel {
    fn default() -> Self {
        Self::for_lineup(4.0, false)
    }
}

impl ErrorModel {
    /// Error for a placement anchored with `pos_tolerance` and an aim with or
    /// without a crosshair landmark, for a still throw.
    pub fn for_lineup(pos_tolerance: f32, has_crosshair_anchor: bool) -> Self {
        Self {
            pos_sigma: pos_tolerance.max(0.25),
            angle_sigma_deg: if has_crosshair_anchor { 0.25 } else { 1.0 },
            pitch_sigma_deg: None,
            timing_sigma_ms: 0.0,
            stance_slip: 0.01,
            mode_slip: 0.01,
        }
    }

    /// Same, with the timing error of `motion` (assumptions: 16 ms for a
    /// jump release, 40 ms for the end of a run, 0 when standing still).
    pub fn for_motion(pos_tolerance: f32, has_crosshair_anchor: bool, motion: &Motion) -> Self {
        let timing = match motion {
            Motion::Still | Motion::Release { .. } => 0.0,
            Motion::Jump { .. } => 16.0,
            Motion::Run { .. } | Motion::RunJump { .. } => 40.0,
        };
        Self {
            timing_sigma_ms: timing,
            ..Self::for_lineup(pos_tolerance, has_crosshair_anchor)
        }
    }

    pub fn pitch_sigma(&self) -> f32 {
        self.pitch_sigma_deg.unwrap_or(self.angle_sigma_deg)
    }

    /// Finite, non-negative, probabilities in 0..=1.
    pub fn validate(&self) -> Result<(), String> {
        let ok = |v: f32| v.is_finite() && v >= 0.0;
        if !(ok(self.pos_sigma)
            && ok(self.angle_sigma_deg)
            && ok(self.pitch_sigma())
            && ok(self.timing_sigma_ms)
            && (0.0..=1.0).contains(&self.stance_slip)
            && (0.0..=1.0).contains(&self.mode_slip))
        {
            return Err("modèle d'erreur invalide".into());
        }
        Ok(())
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
    /// Root mean square distance between the perturbed landing points and the
    /// nominal one, over the throws performed, units (precision).
    #[serde(default)]
    pub spread: f32,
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

/// One perturbed reproduction of `spec`: `None` when the error model drew a
/// spot no player can occupy (hull inside a wall), `Some(None)` when the
/// player cannot throw from there (stepped off a ledge: a failure), else the
/// perturbed throw.
fn perturb(
    world: &LineupWorld,
    spec: &ThrowSpec,
    model: &ErrorModel,
    rng: &mut DetRng,
) -> Option<Option<ThrowSpec>> {
    let off = Vec3::new(gaussian(rng), 0.0, gaussian(rng)) * model.pos_sigma;
    let dp = gaussian(rng) * model.pitch_sigma();
    let dy = gaussian(rng) * model.angle_sigma_deg;
    let dt_ticks =
        (gaussian(rng) * model.timing_sigma_ms / 1000.0 / world.dt as f32).round() as i32;
    let stance = if rng.next_f32() < model.stance_slip {
        match spec.stance {
            Stance::Standing => Stance::Crouched,
            Stance::Crouched => Stance::Standing,
        }
    } else {
        spec.stance
    };
    let mode = if rng.next_f32() < model.mode_slip {
        // One of the two other button combinations, evenly.
        let others: Vec<ThrowMode> = ThrowMode::ALL
            .into_iter()
            .filter(|&m| m != spec.mode)
            .collect();
        others[(rng.next_f32() * others.len() as f32) as usize % others.len()]
    } else {
        spec.mode
    };
    let lifted = spec.feet + off + Vec3::Y * 8.0;
    if world.in_solid(lifted + Vec3::Y, stance) {
        return None;
    }
    let Some(feet) = world
        .snap_to_floor(lifted, stance, 24.0)
        .filter(|&f| world.can_stand(f, stance))
    else {
        return Some(None);
    };
    Some(Some(ThrowSpec {
        feet,
        view: ViewAngles::new(spec.view.pitch + dp, spec.view.yaw + dy),
        stance,
        mode,
        motion: if dt_ticks != 0 {
            spec.motion.shifted(dt_ticks)
        } else {
            spec.motion
        },
        ..*spec
    }))
}

/// Monte Carlo: perturbs placement, aim, timing, stance and buttons, runs the
/// native simulation, counts the throws that still meet the target. Every
/// plausible reproduction counts: a perturbed throw that fails is a failure,
/// none is discarded except the physically impossible spots (reported in
/// `invalid`). Stops early once the interval is narrower than `ci_width`
/// (after at least 32 trials), or at `max_trials`.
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
    let nominal = if max_trials > 0 {
        simulate_end(world, spec).end
    } else {
        spec.feet
    };
    let (mut sq, mut thrown) = (0.0f64, 0u32);
    while trials < max_trials && trials + invalid < max_trials * 4 {
        let Some(s) = perturb(world, spec, &model, &mut rng) else {
            // Inside a wall: a spot no player can occupy.
            invalid += 1;
            continue;
        };
        trials += 1;
        // No floor within reach (stepped off a ledge): the player does not
        // throw from the intended spot, a failure.
        if let Some(s) = s {
            let traj = simulate_end(world, &s);
            sq += traj.end.distance_squared(nominal) as f64;
            thrown += 1;
            if target.evaluate(world, s.kind, &traj).valid {
                successes += 1;
            }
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
        spread: if thrown == 0 {
            0.0
        } else {
            (sq / thrown as f64).sqrt() as f32
        },
    }
}

/// One error dimension of the sensitivity analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dim {
    /// Feet along world X, units.
    X,
    /// Feet height, units: the floor is re-found under the shifted spot, so
    /// only steps, slopes and ledges change it.
    Y,
    /// Feet along world Z, units.
    Z,
    /// Degrees.
    Yaw,
    /// Degrees.
    Pitch,
    /// Release timing, ticks.
    Timing,
}

impl Dim {
    pub const ALL: [Dim; 6] = [Dim::X, Dim::Y, Dim::Z, Dim::Yaw, Dim::Pitch, Dim::Timing];
}

/// Contiguous working interval of one dimension through the nominal throw
/// (all other dimensions exact), and the Monte Carlo rate when only this
/// dimension varies with the error model.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DimSensitivity {
    pub dim: Dim,
    /// Lowest and highest offsets that still work (0, 0 if the nominal fails).
    pub lo: f32,
    pub hi: f32,
    /// Success rate with only this dimension perturbed (None when the model
    /// has no error on it).
    pub rate: Option<f32>,
}

impl DimSensitivity {
    pub fn width(&self) -> f32 {
        self.hi - self.lo
    }
}

/// Tolerances a player gets, read from the sensitivity analysis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sensitivity {
    pub dims: Vec<DimSensitivity>,
    /// Working yaw interval, degrees (horizontal aim tolerance).
    pub horizontal_deg: f32,
    /// Working pitch interval, degrees (vertical aim tolerance).
    pub vertical_deg: f32,
    /// Smallest working interval of X and Z, units (placement tolerance).
    pub placement: f32,
    /// Working release interval, milliseconds (0 for a still throw).
    pub timing_ms: f32,
    /// Dimension with the lowest single-dimension rate: what fails first.
    pub weakest: Option<Dim>,
}

fn shifted(world: &LineupWorld, spec: &ThrowSpec, dim: Dim, v: f32) -> Option<ThrowSpec> {
    let mut s = *spec;
    match dim {
        Dim::X | Dim::Z | Dim::Y => {
            let d = match dim {
                Dim::X => Vec3::X * v,
                Dim::Z => Vec3::Z * v,
                _ => Vec3::Y * v,
            };
            let p = spec.feet + d;
            if dim == Dim::Y {
                // A height offset alone is not a place a player can be: the
                // player stands on whatever floor is there.
                if !world.can_stand(p, spec.stance) {
                    return None;
                }
                s.feet = p;
            } else {
                let lifted = p + Vec3::Y * 8.0;
                s.feet = world
                    .snap_to_floor(lifted, spec.stance, 24.0)
                    .filter(|&f| world.can_stand(f, spec.stance))?;
            }
        }
        Dim::Yaw => s.view.yaw += v,
        Dim::Pitch => s.view.pitch += v,
        Dim::Timing => {
            if spec.motion.ticks() == 0 {
                return None;
            }
            s.motion = spec.motion.shifted(v.round() as i32);
        }
    }
    Some(s)
}

fn works(world: &LineupWorld, spec: &ThrowSpec, target: &Target) -> bool {
    target
        .evaluate(world, spec.kind, &simulate_end(world, spec))
        .valid
}

/// Walks away from the nominal value in `step` increments up to `max`, then
/// bisects the last step: the first failing offset on each side.
fn interval(
    world: &LineupWorld,
    spec: &ThrowSpec,
    target: &Target,
    dim: Dim,
    step: f32,
    max: f32,
) -> (f32, f32) {
    let ok = |v: f32| shifted(world, spec, dim, v).is_some_and(|s| works(world, &s, target));
    let side = |sign: f32| {
        let mut good = 0.0f32;
        let mut v = step;
        while v <= max + 1e-6 {
            if !ok(sign * v) {
                break;
            }
            good = v;
            v += step;
        }
        if good + step > max + 1e-6 || dim == Dim::Timing {
            return sign * good;
        }
        // Bisect between the last working and the first failing offset.
        let (mut a, mut b) = (good, good + step);
        for _ in 0..6 {
            let m = 0.5 * (a + b);
            if ok(sign * m) {
                a = m;
            } else {
                b = m;
            }
        }
        sign * a
    };
    (side(-1.0), side(1.0))
}

/// Sensitivity analysis: for each dimension, the working interval around the
/// nominal throw and the Monte Carlo rate with only that error. Deterministic
/// for a given `seed`.
pub fn sensitivity(
    world: &LineupWorld,
    spec: &ThrowSpec,
    target: &Target,
    model: &ErrorModel,
    trials: u32,
    seed: u64,
) -> Sensitivity {
    let nominal = works(world, spec, target);
    let tick_ms = world.dt as f32 * 1000.0;
    let mut dims = Vec::new();
    for dim in Dim::ALL {
        if dim == Dim::Timing && spec.motion.ticks() == 0 {
            continue;
        }
        let (step, max) = match dim {
            Dim::X | Dim::Z => (1.0, 32.0),
            Dim::Y => (1.0, 16.0),
            Dim::Yaw | Dim::Pitch => (0.1, 6.0),
            Dim::Timing => (1.0, 24.0),
        };
        let (lo, hi) = if nominal {
            interval(world, spec, target, dim, step, max)
        } else {
            (0.0, 0.0)
        };
        let only = match dim {
            Dim::X | Dim::Z => ErrorModel {
                angle_sigma_deg: 0.0,
                pitch_sigma_deg: Some(0.0),
                timing_sigma_ms: 0.0,
                stance_slip: 0.0,
                mode_slip: 0.0,
                ..*model
            },
            Dim::Yaw => ErrorModel {
                pos_sigma: 0.0,
                pitch_sigma_deg: Some(0.0),
                timing_sigma_ms: 0.0,
                stance_slip: 0.0,
                mode_slip: 0.0,
                ..*model
            },
            Dim::Pitch => ErrorModel {
                pos_sigma: 0.0,
                angle_sigma_deg: 0.0,
                pitch_sigma_deg: Some(model.pitch_sigma()),
                timing_sigma_ms: 0.0,
                stance_slip: 0.0,
                mode_slip: 0.0,
            },
            Dim::Timing => ErrorModel {
                pos_sigma: 0.0,
                angle_sigma_deg: 0.0,
                pitch_sigma_deg: Some(0.0),
                stance_slip: 0.0,
                mode_slip: 0.0,
                ..*model
            },
            Dim::Y => ErrorModel {
                pos_sigma: 0.0,
                angle_sigma_deg: 0.0,
                pitch_sigma_deg: Some(0.0),
                timing_sigma_ms: 0.0,
                stance_slip: 0.0,
                mode_slip: 0.0,
            },
        };
        let has_error = match dim {
            Dim::X | Dim::Z => model.pos_sigma > 0.0,
            Dim::Yaw => model.angle_sigma_deg > 0.0,
            Dim::Pitch => model.pitch_sigma() > 0.0,
            Dim::Timing => model.timing_sigma_ms > 0.0,
            Dim::Y => false,
        };
        // X and Z share one horizontal error draw: the rate is reported on X
        // (both axes perturbed), Z repeats it.
        let rate = (has_error && trials > 0 && dim != Dim::Z)
            .then(|| robustness(world, spec, target, only, trials, 0.0, seed ^ dim as u64).rate);
        let (lo, hi) = if dim == Dim::Timing {
            (lo * tick_ms, hi * tick_ms)
        } else {
            (lo, hi)
        };
        dims.push(DimSensitivity { dim, lo, hi, rate });
    }
    if let Some(x) = dims.iter().find(|d| d.dim == Dim::X).map(|d| d.rate)
        && let Some(z) = dims.iter_mut().find(|d| d.dim == Dim::Z)
    {
        z.rate = x;
    }
    let width = |d: Dim| dims.iter().find(|s| s.dim == d).map_or(0.0, |s| s.width());
    let weakest = dims
        .iter()
        .filter_map(|d| d.rate.map(|r| (d.dim, r)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(d, _)| d);
    Sensitivity {
        horizontal_deg: width(Dim::Yaw),
        vertical_deg: width(Dim::Pitch),
        placement: width(Dim::X).min(width(Dim::Z)),
        timing_ms: width(Dim::Timing),
        weakest,
        dims,
    }
}

/// One reproduction attempt by a human, as recorded by `lineup_test`
/// (the game) or the Lineup Mastery exercises (the site): the offsets from the
/// lineup's nominal placement and aim at the release.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub dx: f32,
    pub dz: f32,
    pub dpitch: f32,
    pub dyaw: f32,
    /// Release timing offset, milliseconds (None for a still throw).
    #[serde(default)]
    pub dt_ms: Option<f32>,
    /// Thrown in the stance the lineup asks for.
    #[serde(default = "yes")]
    pub stance_ok: bool,
    /// Thrown with the buttons the lineup asks for.
    #[serde(default = "yes")]
    pub mode_ok: bool,
}

fn yes() -> bool {
    true
}

/// Error model fitted on human attempts, with the sample sizes behind it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Calibration {
    pub model: ErrorModel,
    pub attempts: u32,
    pub timed_attempts: u32,
    /// Fewer attempts than [`MIN_CALIBRATION_ATTEMPTS`]: the fit is shown,
    /// never used in place of the documented assumptions.
    pub sufficient: bool,
}

/// Attempts needed before a fitted error model replaces the assumptions
/// (about ±10 % on a standard deviation at 95 %).
pub const MIN_CALIBRATION_ATTEMPTS: u32 = 200;

/// Fits the error model on attempts: root mean square of the offsets
/// (maximum likelihood σ of a centred Gaussian; X and Z pooled), and the
/// observed slip frequencies. A bias (mean offset) is kept in the σ on
/// purpose: a systematic error is still an error the lineup must absorb.
pub fn calibrate(attempts: &[Attempt]) -> Option<Calibration> {
    if attempts.is_empty() {
        return None;
    }
    let n = attempts.len() as f32;
    let rms = |f: &dyn Fn(&Attempt) -> f32, k: f32| -> f32 {
        (attempts.iter().map(|a| f(a).powi(2)).sum::<f32>() / (n * k)).sqrt()
    };
    let timed: Vec<f32> = attempts.iter().filter_map(|a| a.dt_ms).collect();
    let timing = if timed.is_empty() {
        0.0
    } else {
        (timed.iter().map(|t| t * t).sum::<f32>() / timed.len() as f32).sqrt()
    };
    let yaw = rms(&|a| a.dyaw, 1.0);
    let pitch = rms(&|a| a.dpitch, 1.0);
    Some(Calibration {
        model: ErrorModel {
            pos_sigma: rms(&|a| (a.dx * a.dx + a.dz * a.dz).sqrt(), 2.0),
            angle_sigma_deg: yaw,
            pitch_sigma_deg: Some(pitch),
            timing_sigma_ms: timing,
            stance_slip: attempts.iter().filter(|a| !a.stance_ok).count() as f32 / n,
            mode_slip: attempts.iter().filter(|a| !a.mode_ok).count() as f32 / n,
        },
        attempts: attempts.len() as u32,
        timed_attempts: timed.len() as u32,
        sufficient: attempts.len() as u32 >= MIN_CALIBRATION_ATTEMPTS,
    })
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
