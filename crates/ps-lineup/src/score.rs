//! Lineup Quality Score and Pareto front.
//!
//! Hard constraints (reachable spot, valid throw, sufficient effect) are checked
//! before scoring: an invalid lineup is never scored, so no component can make
//! up for it. The weights are a starting point to calibrate with player tests.

use serde::{Deserialize, Serialize};

use crate::throw::{Stance, ThrowMode};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct QualityWeights {
    pub effect: f32,
    pub robustness: f32,
    pub position: f32,
    pub crosshair: f32,
    pub execution: f32,
}

impl Default for QualityWeights {
    /// 25 / 25 / 20 / 20 / 10 (initial, uncalibrated).
    fn default() -> Self {
        Self {
            effect: 0.25,
            robustness: 0.25,
            position: 0.20,
            crosshair: 0.20,
            execution: 0.10,
        }
    }
}

/// Components, each normalized to 0..1.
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
    /// Weighted sum.
    pub quality: f32,
}

/// Simplicity of the throw itself (no movement in this version).
pub fn execution_score(stance: Stance, mode: ThrowMode) -> f32 {
    let mut s = 1.0;
    if stance == Stance::Crouched {
        s -= 0.15;
    }
    s -= match mode {
        ThrowMode::Full => 0.0,
        ThrowMode::Lob => 0.10,
        ThrowMode::Mid => 0.15,
    };
    s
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

impl Scores {
    pub fn weigh(mut self, w: &QualityWeights) -> Self {
        let total = (w.effect + w.robustness + w.position + w.crosshair + w.execution).max(1e-6);
        self.quality = (w.effect * self.effect
            + w.robustness * self.robustness
            + w.position * self.position
            + w.crosshair * self.crosshair
            + w.execution * self.execution)
            / total;
        self
    }

    fn components(&self) -> [f32; 5] {
        [
            self.effect,
            self.robustness,
            self.position,
            self.crosshair,
            self.execution,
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
            quality: 0.0,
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
        let q = Scores {
            effect: 1.0,
            robustness: 1.0,
            position: 1.0,
            crosshair: 1.0,
            execution: 1.0,
            quality: 0.0,
        }
        .weigh(&QualityWeights::default());
        assert!((q.quality - 1.0).abs() < 1e-6);
    }

    #[test]
    fn offset_lowers_crosshair_score() {
        assert_eq!(crosshair_score(None), 0.0);
        assert_eq!(crosshair_score(Some((0.9, 0.0))), 0.9);
        assert!(crosshair_score(Some((0.9, 1.5))) < 0.9 * 0.8);
        assert_eq!(crosshair_score(Some((0.9, 3.0))), 0.0);
    }
}
