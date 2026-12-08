//! Lineup Quality Score, difficulty, memorization and Pareto front.
//!
//! Hard constraints (reachable spot, valid throw, sufficient effect) are checked
//! before scoring: an invalid lineup is never scored, so no component can make
//! up for it. The weights are a starting point to calibrate with player tests
//! (`docs/lineup-engine.md`, « Score »): the profiles below are choices, not
//! measurements.

use serde::{Deserialize, Serialize};

use crate::anchors::PlacementStep;
use crate::throw::{Motion, Stance, ThrowMode};

/// Weights of the ten components. Fields added in schema 2 default to 0 so
/// that a request written for the five-component score keeps its meaning.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct QualityWeights {
    /// Efficacité: accuracy on a point, coverage of a zone.
    pub effect: f32,
    pub robustness: f32,
    /// Simplicité du placement (Position Anchor Score).
    pub position: f32,
    /// Qualité du repère de visée.
    pub crosshair: f32,
    /// Simplicité d'exécution (stance, buttons, motion).
    pub execution: f32,
    /// Précision: landing spread under the error model.
    #[serde(default)]
    pub precision: f32,
    /// Couverture: share of a zone covered (smoke), else the accuracy.
    #[serde(default)]
    pub coverage: f32,
    /// Mémorisation: few, simple steps.
    #[serde(default)]
    pub memorization: f32,
    /// Accessibilité: walking distance from the spawns.
    #[serde(default)]
    pub accessibility: f32,
    /// Temps: preparation and flight time.
    #[serde(default)]
    pub time: f32,
}

impl Default for QualityWeights {
    fn default() -> Self {
        Profile::Balanced.weights()
    }
}

/// Ready-made weightings (search profiles). `Reproducible` is the default of
/// the Simple mode: it ranks a slightly less precise but much easier lineup
/// first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Balanced,
    Reproducible,
    Precise,
    Fast,
}

impl Profile {
    pub const ALL: [Profile; 4] = [
        Profile::Balanced,
        Profile::Reproducible,
        Profile::Precise,
        Profile::Fast,
    ];

    pub fn weights(self) -> QualityWeights {
        let w = |e, p, c, r, pos, x, ex, m, a, t| QualityWeights {
            effect: e,
            precision: p,
            coverage: c,
            robustness: r,
            position: pos,
            crosshair: x,
            execution: ex,
            memorization: m,
            accessibility: a,
            time: t,
        };
        match self {
            Profile::Balanced => w(0.15, 0.10, 0.05, 0.20, 0.12, 0.12, 0.08, 0.08, 0.05, 0.05),
            Profile::Reproducible => w(0.08, 0.04, 0.03, 0.30, 0.15, 0.15, 0.10, 0.10, 0.03, 0.02),
            Profile::Precise => w(0.30, 0.20, 0.10, 0.15, 0.07, 0.07, 0.04, 0.03, 0.02, 0.02),
            Profile::Fast => w(0.12, 0.06, 0.04, 0.15, 0.10, 0.10, 0.08, 0.05, 0.15, 0.15),
        }
    }
}

/// Components, each normalized to 0..1 (1 = best).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Scores {
    /// Accuracy or coverage of the effect.
    pub effect: f32,
    /// Lower bound of the 95 % interval of the Monte Carlo success rate.
    pub robustness: f32,
    /// Position Anchor Score.
    pub position: f32,
    /// Crosshair landmark quality, reduced by any aim offset to apply.
    pub crosshair: f32,
    pub execution: f32,
    #[serde(default)]
    pub precision: f32,
    #[serde(default)]
    pub coverage: f32,
    #[serde(default)]
    pub memorization: f32,
    #[serde(default)]
    pub accessibility: f32,
    #[serde(default)]
    pub time: f32,
    /// Weighted sum.
    pub quality: f32,
}

/// Simplicity of the throw itself: stance, buttons and motion.
pub fn execution_score(stance: Stance, mode: ThrowMode) -> f32 {
    motion_execution_score(stance, mode, &Motion::Still)
}

pub fn motion_execution_score(stance: Stance, mode: ThrowMode, motion: &Motion) -> f32 {
    let mut s = 1.0;
    if stance == Stance::Crouched {
        s -= 0.15;
    }
    s -= match mode {
        ThrowMode::Full => 0.0,
        ThrowMode::Lob => 0.10,
        ThrowMode::Mid => 0.15,
    };
    s -= match motion {
        Motion::Still => 0.0,
        Motion::Jump { .. } => 0.15,
        Motion::Run { walk: true, .. } => 0.15,
        Motion::Run { .. } => 0.20,
        Motion::RunJump { .. } => 0.35,
        // An imported release is not an instruction a player can follow.
        Motion::Release { .. } => 0.5,
    };
    f32::max(s, 0.0)
}

/// Crosshair component: the landmark's quality, minus a penalty growing with the
/// offset (degrees) a player must apply from it; 0 without a landmark.
pub fn crosshair_score(landmark: Option<(f32, f32)>) -> f32 {
    match landmark {
        None => 0.0,
        Some((quality, offset_deg)) if offset_deg < 0.05 => quality,
        Some((quality, offset_deg)) => quality * 0.8 * (1.0 - offset_deg / 3.0).max(0.0),
    }
}

/// What a player must remember, as steps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryLoad<'a> {
    pub placement: &'a [PlacementStep],
    /// Aim at a landmark exactly (false: no landmark, or an offset from it).
    pub exact_landmark: bool,
    pub has_landmark: bool,
    pub stance: Stance,
    pub mode: ThrowMode,
    pub motion: &'a Motion,
}

impl MemoryLoad<'_> {
    /// Number of things to remember: each placement step, the aim, the
    /// stance, the buttons, the motion.
    pub fn steps(&self) -> u32 {
        let mut n = self.placement.len() as u32;
        n += if self.exact_landmark { 1 } else { 2 };
        n += (self.stance == Stance::Crouched) as u32;
        n += (self.mode != ThrowMode::Full) as u32;
        n += match self.motion {
            Motion::Still => 0,
            Motion::Jump { .. } | Motion::Run { .. } => 1,
            Motion::RunJump { .. } => 2,
            Motion::Release { .. } => 3,
        };
        n
    }

    /// Memorization score: 1 for a corner + exact landmark + plain throw (3
    /// steps); each extra step costs 0.12; no landmark at all costs 0.3 more
    /// (an angle has to be learnt by heart, or read from the console).
    pub fn score(&self) -> f32 {
        let extra = self.steps().saturating_sub(3) as f32;
        let mut s = 1.0 - 0.12 * extra;
        if !self.has_landmark {
            s -= 0.3;
        }
        if self
            .placement
            .iter()
            .any(|p| matches!(p, PlacementStep::Coordinates))
        {
            s -= 0.2;
        }
        s.clamp(0.0, 1.0)
    }
}

/// Precision from the landing spread (RMS distance between perturbed and
/// nominal landing points) relative to the target size.
pub fn precision_score(spread: f32, target_size: f32) -> f32 {
    1.0 / (1.0 + spread / target_size.max(16.0))
}

/// Accessibility from the walking distance to the nearest spawn (None:
/// unreachable on the navigation graph).
pub fn accessibility_score(walk: Option<f32>) -> f32 {
    match walk {
        None => 0.0,
        // 250 u/s running: 0 s → 1, 8 s → 0.5, 24 s → 0.25.
        Some(d) => 1.0 / (1.0 + d / 2000.0),
    }
}

/// Time from the start of the motion to the effect.
pub fn time_score(motion_s: f32, flight_s: f32) -> f32 {
    1.0 / (1.0 + (motion_s + flight_s) / 3.0)
}

impl Scores {
    pub fn weigh(mut self, w: &QualityWeights) -> Self {
        let pairs = self.weighted(w);
        let total = pairs.iter().map(|(w, _)| w).sum::<f32>().max(1e-6);
        self.quality = pairs.iter().map(|(w, v)| w * v).sum::<f32>() / total;
        self
    }

    fn weighted(&self, w: &QualityWeights) -> [(f32, f32); 10] {
        [
            (w.effect, self.effect),
            (w.robustness, self.robustness),
            (w.position, self.position),
            (w.crosshair, self.crosshair),
            (w.execution, self.execution),
            (w.precision, self.precision),
            (w.coverage, self.coverage),
            (w.memorization, self.memorization),
            (w.accessibility, self.accessibility),
            (w.time, self.time),
        ]
    }

    fn components(&self) -> [f32; 10] {
        [
            self.effect,
            self.robustness,
            self.position,
            self.crosshair,
            self.execution,
            self.precision,
            self.coverage,
            self.memorization,
            self.accessibility,
            self.time,
        ]
    }

    /// At least as good on every component and better on one.
    pub fn dominates(&self, other: &Scores) -> bool {
        let (a, b) = (self.components(), other.components());
        a.iter().zip(b.iter()).all(|(x, y)| x >= y) && a.iter().zip(b.iter()).any(|(x, y)| x > y)
    }
}

/// Indices of the non-dominated scores.
pub fn pareto_front(scores: &[Scores]) -> Vec<usize> {
    (0..scores.len())
        .filter(|&i| {
            !scores
                .iter()
                .enumerate()
                .any(|(j, s)| j != i && s.dominates(&scores[i]))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DifficultyLevel {
    Easy,
    Medium,
    Hard,
    Expert,
}

impl DifficultyLevel {
    pub fn of(value: f32) -> Self {
        match value {
            v if v < 0.25 => DifficultyLevel::Easy,
            v if v < 0.45 => DifficultyLevel::Medium,
            v if v < 0.65 => DifficultyLevel::Hard,
            _ => DifficultyLevel::Expert,
        }
    }

    pub fn fr(self) -> &'static str {
        match self {
            DifficultyLevel::Easy => "Facile",
            DifficultyLevel::Medium => "Moyen",
            DifficultyLevel::Hard => "Difficile",
            DifficultyLevel::Expert => "Expert",
        }
    }
}

/// Difficulty, estimated from the simulation (before any human tried it) and
/// observed on attempts once there are enough.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Difficulty {
    /// 0 (trivial) .. 1 (expert): half the Monte Carlo failure rate (lower
    /// bound of success), a quarter execution, a quarter memorization.
    pub estimated: f32,
    pub level: DifficultyLevel,
    /// 1 − observed success rate, once [`MIN_OBSERVED_ATTEMPTS`] attempts exist.
    #[serde(default)]
    pub observed: Option<f32>,
    #[serde(default)]
    pub observed_attempts: u32,
}

/// Attempts before an observed difficulty is shown.
pub const MIN_OBSERVED_ATTEMPTS: u32 = 20;

impl Difficulty {
    pub fn estimate(robustness_low: f32, execution: f32, memorization: f32) -> Self {
        let estimated =
            (0.5 * (1.0 - robustness_low) + 0.25 * (1.0 - execution) + 0.25 * (1.0 - memorization))
                .clamp(0.0, 1.0);
        Self {
            estimated,
            level: DifficultyLevel::of(estimated),
            observed: None,
            observed_attempts: 0,
        }
    }

    /// Adds the observed difficulty from human attempts (training only).
    pub fn with_observed(mut self, successes: u32, attempts: u32) -> Self {
        self.observed_attempts = attempts;
        self.observed =
            (attempts >= MIN_OBSERVED_ATTEMPTS).then(|| 1.0 - successes as f32 / attempts as f32);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(e: f32, r: f32, p: f32) -> Scores {
        Scores {
            effect: e,
            robustness: r,
            position: p,
            crosshair: 0.5,
            execution: 1.0,
            ..Default::default()
        }
    }

    #[test]
    fn pareto_keeps_trade_offs_and_drops_dominated() {
        let v = [
            s(1.0, 0.2, 0.2),
            s(0.6, 0.9, 1.0),
            s(0.5, 0.8, 0.9),
            s(0.9, 0.3, 0.3),
        ];
        assert_eq!(pareto_front(&v), vec![0, 1, 3]);
    }

    #[test]
    fn weights_are_normalized() {
        for p in Profile::ALL {
            let w = p.weights();
            let total = w.effect
                + w.robustness
                + w.position
                + w.crosshair
                + w.execution
                + w.precision
                + w.coverage
                + w.memorization
                + w.accessibility
                + w.time;
            assert!((total - 1.0).abs() < 1e-5, "{p:?} {total}");
            let ones = Scores {
                effect: 1.0,
                robustness: 1.0,
                position: 1.0,
                crosshair: 1.0,
                execution: 1.0,
                precision: 1.0,
                coverage: 1.0,
                memorization: 1.0,
                accessibility: 1.0,
                time: 1.0,
                quality: 0.0,
            }
            .weigh(&w);
            assert!((ones.quality - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn old_five_weight_requests_keep_their_meaning() {
        let w: QualityWeights = serde_json::from_str(
            r#"{"effect":1,"robustness":0,"position":0,"crosshair":0,"execution":0}"#,
        )
        .unwrap();
        let q = Scores {
            effect: 0.7,
            precision: 0.1,
            time: 0.2,
            ..Default::default()
        }
        .weigh(&w);
        assert!((q.quality - 0.7).abs() < 1e-6);
    }

    #[test]
    fn offset_lowers_crosshair_score() {
        assert_eq!(crosshair_score(None), 0.0);
        assert_eq!(crosshair_score(Some((0.9, 0.0))), 0.9);
        assert!(crosshair_score(Some((0.9, 1.5))) < 0.9 * 0.8);
        assert_eq!(crosshair_score(Some((0.9, 3.0))), 0.0);
    }

    /// The fundamental ranking rule: a slightly less accurate lineup that is
    /// much easier to reproduce ranks first in the Simple mode's profile.
    #[test]
    fn easier_lineup_beats_slightly_more_accurate_one() {
        let precise_hard = Scores {
            effect: 1.0,
            precision: 0.9,
            coverage: 1.0,
            robustness: 0.35,
            position: 0.2,
            crosshair: 0.0,
            execution: 0.65,
            memorization: 0.3,
            accessibility: 0.6,
            time: 0.6,
            quality: 0.0,
        };
        let easy = Scores {
            effect: 0.85,
            precision: 0.8,
            coverage: 0.85,
            robustness: 0.9,
            position: 1.0,
            crosshair: 0.9,
            execution: 1.0,
            memorization: 1.0,
            ..precise_hard
        };
        for p in [Profile::Balanced, Profile::Reproducible] {
            let w = p.weights();
            assert!(
                easy.weigh(&w).quality > precise_hard.weigh(&w).quality,
                "{p:?}"
            );
        }
        // The Precise profile may still prefer the accurate one: it is a choice.
        let w = Profile::Precise.weights();
        let _ = (easy.weigh(&w).quality, precise_hard.weigh(&w).quality);
    }

    #[test]
    fn memorization_counts_steps() {
        let corner = [
            PlacementStep::Touch(crate::anchors::RelDir::Back),
            PlacementStep::Touch(crate::anchors::RelDir::Left),
        ];
        let simple = MemoryLoad {
            placement: &corner,
            exact_landmark: true,
            has_landmark: true,
            stance: Stance::Standing,
            mode: ThrowMode::Full,
            motion: &Motion::Still,
        };
        assert_eq!(simple.steps(), 3);
        assert_eq!(simple.score(), 1.0);
        let jump = Motion::Jump { release_tick: 4 };
        let hard = MemoryLoad {
            exact_landmark: false,
            stance: Stance::Crouched,
            mode: ThrowMode::Mid,
            motion: &jump,
            ..simple
        };
        // 2 placement + 2 aim (landmark + offset) + crouch + mid + jump = 7.
        assert_eq!(hard.steps(), 7);
        assert!((hard.score() - (1.0 - 0.12 * 4.0)).abs() < 1e-6);
        let free = [PlacementStep::Coordinates];
        let lost = MemoryLoad {
            placement: &free,
            has_landmark: false,
            exact_landmark: false,
            ..simple
        };
        // 1 + 2 = 3 steps, but no landmark (−0.3) and coordinates (−0.2).
        assert!((lost.score() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn difficulty_levels_and_observation() {
        let d = Difficulty::estimate(0.95, 1.0, 1.0);
        assert_eq!(d.level, DifficultyLevel::Easy);
        let d = Difficulty::estimate(0.1, 0.5, 0.2);
        assert_eq!(d.level, DifficultyLevel::Expert);
        // Not enough attempts: nothing observed is claimed.
        assert_eq!(d.with_observed(3, 10).observed, None);
        let o = d.with_observed(15, 20);
        assert!((o.observed.unwrap() - 0.25).abs() < 1e-6);
    }

    #[test]
    fn component_scores_are_bounded_and_monotonic() {
        assert!(precision_score(0.0, 100.0) == 1.0);
        assert!(precision_score(50.0, 100.0) > precision_score(100.0, 100.0));
        assert_eq!(accessibility_score(None), 0.0);
        assert!(accessibility_score(Some(0.0)) == 1.0);
        assert!(accessibility_score(Some(500.0)) > accessibility_score(Some(3000.0)));
        assert!(time_score(0.0, 1.0) > time_score(0.5, 3.0));
        let jump = Motion::Jump { release_tick: 1 };
        assert!(
            motion_execution_score(Stance::Standing, ThrowMode::Full, &jump)
                < execution_score(Stance::Standing, ThrowMode::Full)
        );
    }
}
