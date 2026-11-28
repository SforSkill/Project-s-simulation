//! Bot tuning: mechanical skill and tactical intelligence are independent axes,
//! plus a few personality traits and per-role profiles.

use ps_sim_core::{DetRng, PlayerId};
use serde::{Deserialize, Serialize};

/// Server-side bot parameters (`[bots]` in `server.toml`). Every value is in
/// `[0, 1]`. These are starting points to calibrate, not validated values.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotTuning {
    /// Reaction time, aim speed and precision, recoil control, tracking,
    /// counter-strafe and movement execution.
    pub mechanical_skill: f32,
    /// Positioning, decisions, risk analysis, use of information, objectives,
    /// economy and utility.
    pub tactical_intelligence: f32,
    /// Trades, support, information sharing, waiting for teammates.
    pub teamwork: f32,
    /// Propensity to take duels and push.
    pub aggressiveness: f32,
    /// Spread of the reaction time around the skill's range.
    pub reaction_variability: f32,
    /// Occasional mistakes: misplaced crosshair, late counter-strafe, impatient shots.
    pub human_error: f32,
    /// Per-bot spread of these values (0 = identical bots).
    pub personality_spread: f32,
}

impl Default for BotTuning {
    fn default() -> Self {
        Self {
            mechanical_skill: 0.35,
            tactical_intelligence: 0.80,
            teamwork: 0.75,
            aggressiveness: 0.50,
            reaction_variability: 0.20,
            human_error: 0.25,
            personality_spread: 0.10,
        }
    }
}

impl BotTuning {
    /// Legacy single difficulty (0 = easy, 1 = hard): both axes follow it.
    pub fn from_difficulty(d: f32) -> Self {
        let d = d.clamp(0.0, 1.0);
        Self {
            mechanical_skill: d,
            tactical_intelligence: 0.35 + 0.6 * d,
            teamwork: 0.4 + 0.5 * d,
            aggressiveness: 0.5,
            reaction_variability: 0.25 - 0.1 * d,
            human_error: 0.45 - 0.35 * d,
            personality_spread: 0.10,
        }
    }

    /// Named presets (`easy`, `normal`, `hard`, `expert`, `smart`, `aimer`).
    pub fn preset(name: &str) -> Option<Self> {
        let base = Self::default();
        Some(match name {
            "easy" => Self {
                mechanical_skill: 0.10,
                tactical_intelligence: 0.40,
                teamwork: 0.45,
                human_error: 0.45,
                ..base
            },
            "normal" => Self {
                mechanical_skill: 0.40,
                tactical_intelligence: 0.65,
                ..base
            },
            "hard" => Self {
                mechanical_skill: 0.70,
                tactical_intelligence: 0.80,
                human_error: 0.15,
                ..base
            },
            "expert" => Self {
                mechanical_skill: 0.95,
                tactical_intelligence: 0.95,
                teamwork: 0.9,
                reaction_variability: 0.12,
                human_error: 0.06,
                ..base
            },
            // Excellent game sense, poor aim.
            "smart" => Self {
                mechanical_skill: 0.15,
                tactical_intelligence: 0.95,
                teamwork: 0.9,
                ..base
            },
            // Excellent aim, poor game sense.
            "aimer" => Self {
                mechanical_skill: 0.95,
                tactical_intelligence: 0.15,
                teamwork: 0.2,
                aggressiveness: 0.8,
                human_error: 0.1,
                ..base
            },
            _ => return None,
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        let f = [
            ("mechanical_skill", self.mechanical_skill),
            ("tactical_intelligence", self.tactical_intelligence),
            ("teamwork", self.teamwork),
            ("aggressiveness", self.aggressiveness),
            ("reaction_variability", self.reaction_variability),
            ("human_error", self.human_error),
            ("personality_spread", self.personality_spread),
        ];
        for (k, v) in f {
            if !(0.0..=1.0).contains(&v) {
                return Err(format!("bots.{k} doit être entre 0 et 1"));
            }
        }
        Ok(())
    }
}

/// Behaviour profile. Roles bias decisions; they never force one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Entry,
    Support,
    Anchor,
    Lurker,
    Sniper,
    Rifler,
}

/// What a role changes.
#[derive(Debug, Clone, Copy)]
pub struct RoleTraits {
    /// Added to aggressiveness.
    pub aggression: f32,
    /// Accepted risk (low health duels, wide peeks).
    pub risk: f32,
    /// Preferred engagement distance (units).
    pub range: f32,
    pub objective: f32,
    pub utility: f32,
    pub wants_sniper: bool,
    /// Tendency to walk silently and play alone.
    pub stealth: f32,
}

impl Role {
    /// Team slot → role (five-player rotation).
    pub fn for_slot(slot: u8) -> Role {
        match slot % 6 {
            0 => Role::Entry,
            1 => Role::Support,
            2 => Role::Rifler,
            3 => Role::Anchor,
            4 => Role::Sniper,
            _ => Role::Lurker,
        }
    }

    pub fn traits(self) -> RoleTraits {
        match self {
            Role::Entry => RoleTraits {
                aggression: 0.25,
                risk: 0.3,
                range: 700.0,
                objective: 0.6,
                utility: 0.5,
                wants_sniper: false,
                stealth: 0.0,
            },
            Role::Support => RoleTraits {
                aggression: -0.1,
                risk: -0.1,
                range: 1100.0,
                objective: 0.7,
                utility: 1.0,
                wants_sniper: false,
                stealth: 0.1,
            },
            Role::Anchor => RoleTraits {
                aggression: -0.25,
                risk: -0.2,
                range: 1000.0,
                objective: 0.9,
                utility: 0.6,
                wants_sniper: false,
                stealth: 0.3,
            },
            Role::Lurker => RoleTraits {
                aggression: 0.0,
                risk: 0.1,
                range: 900.0,
                objective: 0.4,
                utility: 0.3,
                wants_sniper: false,
                stealth: 0.9,
            },
            Role::Sniper => RoleTraits {
                aggression: -0.2,
                risk: -0.15,
                range: 1800.0,
                objective: 0.6,
                utility: 0.3,
                wants_sniper: true,
                stealth: 0.4,
            },
            Role::Rifler => RoleTraits {
                aggression: 0.05,
                risk: 0.0,
                range: 1100.0,
                objective: 0.7,
                utility: 0.6,
                wants_sniper: false,
                stealth: 0.2,
            },
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Role::Entry => "entry",
            Role::Support => "support",
            Role::Anchor => "anchor",
            Role::Lurker => "lurker",
            Role::Sniper => "sniper",
            Role::Rifler => "rifler",
        }
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Piecewise-linear table lookup over `[0, 1]`.
fn table(points: &[(f32, f32)], x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    for w in points.windows(2) {
        let (x0, y0) = w[0];
        let (x1, y1) = w[1];
        if x <= x1 {
            return lerp(y0, y1, (x - x0) / (x1 - x0).max(1e-6));
        }
    }
    points.last().map(|p| p.1).unwrap_or(0.0)
}

/// Concrete parameters of one bot, derived once from its tuning and role.
#[derive(Debug, Clone, Copy)]
pub struct Skill {
    pub mech: f32,
    pub tact: f32,
    pub team: f32,
    pub aggr: f32,
    pub var: f32,
    pub err: f32,
    pub role: Role,
    pub traits: RoleTraits,
    /// Reaction range (seconds) before any situational factor.
    pub react_lo: f32,
    pub react_hi: f32,
    /// Peak angular speed (deg/s) and acceleration (deg/s²).
    pub max_turn: f32,
    pub accel: f32,
    /// Crosshair error at acquisition (deg) and its settle time constant (s).
    pub acquire_err: f32,
    pub settle: f32,
    /// Hand tremor amplitude (deg).
    pub tremor: f32,
    /// Fraction of the recoil compensated.
    pub recoil_ctrl: f32,
    /// Lag of the target velocity estimate (s): low skill loses strafing targets.
    pub track_lag: f32,
    /// Probability of aiming for the head in an engagement.
    pub head_bias: f32,
    /// Counter-strafe mastery (0 = late, sloppy stops).
    pub strafe: f32,
}

impl Skill {
    pub fn new(t: &BotTuning, id: PlayerId, slot: u8, rng: &mut DetRng) -> Skill {
        let s = t.personality_spread;
        let mut jitter = |v: f32| (v + rng.range_f32(-s, s)).clamp(0.0, 1.0);
        let mech = jitter(t.mechanical_skill);
        let tact = jitter(t.tactical_intelligence);
        let team = jitter(t.teamwork);
        let role = Role::for_slot(slot.wrapping_add(id.0 / 16));
        let traits = role.traits();
        let aggr = jitter(t.aggressiveness + traits.aggression);
        // Reaction ranges (s): easy 0.45–0.75, normal 0.28–0.45, hard 0.20–0.32,
        // expert 0.15–0.25.
        let lo = table(&[(0.0, 0.45), (0.4, 0.28), (0.7, 0.20), (1.0, 0.15)], mech);
        let hi = table(&[(0.0, 0.75), (0.4, 0.45), (0.7, 0.32), (1.0, 0.25)], mech);
        let width = (hi - lo) * (0.5 + 2.5 * t.reaction_variability);
        let mid = (lo + hi) * 0.5;
        Skill {
            mech,
            tact,
            team,
            aggr,
            var: t.reaction_variability,
            err: t.human_error,
            role,
            traits,
            react_lo: (mid - width * 0.5).max(0.12),
            react_hi: mid + width * 0.5,
            max_turn: lerp(240.0, 900.0, mech),
            accel: lerp(1400.0, 7000.0, mech),
            acquire_err: lerp(4.5, 0.8, mech) + 2.0 * t.human_error,
            settle: lerp(0.45, 0.12, mech),
            tremor: lerp(0.45, 0.06, mech),
            recoil_ctrl: lerp(0.25, 0.85, mech),
            track_lag: lerp(0.32, 0.08, mech),
            head_bias: 0.08 + 0.55 * mech * mech,
            strafe: mech,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaction_ranges_follow_the_table() {
        let mut rng = DetRng::for_key(1, 2, 3);
        let mk = |m: f32, rng: &mut DetRng| {
            let t = BotTuning {
                mechanical_skill: m,
                reaction_variability: 0.2,
                personality_spread: 0.0,
                ..BotTuning::default()
            };
            Skill::new(&t, PlayerId(0), 0, rng)
        };
        let easy = mk(0.0, &mut rng);
        let expert = mk(1.0, &mut rng);
        assert!(easy.react_lo >= 0.40 && easy.react_hi <= 0.80, "{easy:?}");
        assert!(
            expert.react_lo >= 0.12 && expert.react_hi <= 0.27,
            "{expert:?}"
        );
        assert!(easy.max_turn < expert.max_turn);
        assert!(easy.head_bias < 0.15 && expert.head_bias > 0.5);
    }

    #[test]
    fn presets_validate() {
        for p in ["easy", "normal", "hard", "expert", "smart", "aimer"] {
            BotTuning::preset(p).unwrap().validate().unwrap();
        }
        BotTuning::default().validate().unwrap();
        assert!(
            BotTuning {
                teamwork: 2.0,
                ..BotTuning::default()
            }
            .validate()
            .is_err()
        );
    }
}
