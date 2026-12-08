//! Smart lineup engine: finds grenade throws ("stuffs") that a human can reproduce.
//!
//! Nothing here re-implements physics. Every trajectory is computed by the very
//! functions the authoritative server runs ([`ps_sim::grenades::throw_params`],
//! [`ps_sim::grenades::Grenade::step`], [`ps_sim::SmokeVolume::fill`]) on the
//! map's real [`ps_physics::CollisionWorld`]. The only code mirrored from
//! `Sim::update_grenades` is the tick loop that calls them; `tests/fidelity.rs`
//! checks it against a full `Sim` match.
//!
//! Pipeline (see `docs/lineup-engine.md`):
//!
//! 1. [`anchors`]: position anchors (corners, wall ends) and crosshair anchors
//!    (visible brush corners) extracted from the collision geometry.
//! 2. [`search`]: hierarchical search (candidates, coarse grid, compass
//!    refinement, joint anchor pairs), with budget, cancellation and progress.
//! 3. [`robust`]: seeded Monte Carlo over human placement and aim errors, with a
//!    Wilson interval, and a yaw × pitch tolerance map.
//! 4. [`score`]: hard constraints first, then a weighted score and a Pareto front.
//! 5. [`export`]: console command block, dependency fingerprint, revalidation.

pub mod anchors;
pub mod export;
pub mod instructions;
pub mod robust;
pub mod score;
pub mod search;
pub mod target;
pub mod throw;
pub mod video;
pub mod vision;
pub mod world;

pub use anchors::{CrosshairAnchor, PositionAnchor, PositionAnchorKind};
pub use export::{LineupDeps, LineupRecord, ValidationStatus};
pub use robust::{ErrorModel, Robustness, Sensitivity};
pub use score::{QualityWeights, Scores};
pub use search::{SearchMode, SearchProgress, SearchRequest, SearchResult, Solution};
pub use target::Target;
pub use throw::{Motion, MoveKeys, Outcome, Stance, ThrowMode, ThrowSpec, Trajectory};
pub use world::LineupWorld;
