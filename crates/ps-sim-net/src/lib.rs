//! What the simulation exchanges with the outside: game messages between client
//! and server ([`proto`]), client-side prediction that replays `Sim::run_cmd`
//! ([`predict`]) and deterministic replays ([`record`]), with what is built
//! on them: seeking and branching ([`branch`]), Replay & Retry ([`retry`])
//! and training scenarios ([`scenario`]).
//!
//! Feature `net` (default): the game messages and the prediction, which need
//! the transport. Without it (`default-features = false`), the replay and
//! scenario modules build for `wasm32-unknown-unknown` (`ps-sim-wasm`).

pub mod branch;
#[cfg(feature = "net")]
pub mod predict;
#[cfg(feature = "net")]
pub mod proto;
pub mod record;
pub mod retry;
pub mod scenario;
