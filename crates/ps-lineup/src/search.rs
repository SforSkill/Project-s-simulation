//! Trajectory Search Engine: hierarchical, budgeted, cancellable.
//!
//! The objective is discontinuous (a bounce appears or not, a collision moves
//! the landing point by metres), so the search uses no gradient: (1) candidate
//! starts from position anchors × stances × buttons × motions, with early
//! rejection of the starts that cannot reach the target; (2) exact throws at
//! every visible crosshair landmark (joint position × landmark search) plus a
//! coarse yaw × pitch grid; (3) compass (pattern) refinement around the best
//! candidates; (4) Monte Carlo robustness on the finalists; (5) ranking by the
//! Lineup Quality Score and Pareto front. Every simulation is memoized
//! ([`EvalCache`]). The search is heuristic: a result never claims the space
//! was exhausted. Algorithm choice: `docs/lineup-engine.md`, « Recherche ».

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use glam::Vec3;
use ps_sim_core::ViewAngles;
use ps_sim_core::math::forward_to_angles;
use ps_weapons::GrenadeKind;
use serde::{Deserialize, Serialize};

use crate::anchors::{
    CrosshairAnchor, PlacementStep, PositionAnchor, angular_error_deg, crosshair_anchors,
    position_anchors,
};
use crate::instructions::{Instructions, instructions};
use crate::robust::{ErrorModel, Robustness, Sensitivity, robustness, sensitivity};
use crate::score::{
    Difficulty, MemoryLoad, Profile, QualityWeights, Scores, accessibility_score, crosshair_score,
    motion_execution_score, pareto_front, precision_score, time_score,
};
use crate::target::{Effect, Target};
use crate::throw::{Motion, Stance, ThrowMode, ThrowSpec, Trajectory, simulate, simulate_end};
use crate::world::LineupWorld;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum SearchMode {
    /// Mode A: the player's exact position is given.
    FixedPosition { feet: Vec3 },
    /// Mode B: any reachable spot of a zone. Anchored spots are tried first.
    Zone { min: Vec3, max: Vec3 },
    /// Modes C and G: several given positions (several players, or the
    /// positions read from a replay).
    Positions { feet: Vec<Vec3> },
    /// Mode F, inverse search: from the target, every reachable spot of the
    /// map within `max_distance` (horizontal), anchors first.
    Inverse { max_distance: f32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchRequest {
    pub kind: GrenadeKind,
    pub target: Target,
    pub mode: SearchMode,
    pub stances: Vec<Stance>,
    pub throw_modes: Vec<ThrowMode>,
    /// Mode E: keep only lineups with a position anchor and an exact
    /// crosshair landmark.
    pub anchored_only: bool,
    /// Maximum number of simulated throws (search and robustness together).
    pub budget: u64,
    pub max_solutions: usize,
    /// Most positions tried in a zone.
    pub max_positions: usize,
    /// Yaw explored on each side of the direction to the target, degrees.
    pub yaw_window_deg: f32,
    pub weights: QualityWeights,
    /// Monte Carlo trials per finalist (upper bound; stops earlier once precise).
    pub robustness_trials: u32,
    pub seed: u64,
    /// Worker threads (0 = available parallelism).
    pub threads: usize,
    /// Motions tried before the release (still, jump, run…).
    #[serde(default = "still_only")]
    pub motions: Vec<Motion>,
    /// Ready-made weighting: replaces `weights` when given.
    #[serde(default)]
    pub profile: Option<Profile>,
    /// Sensitivity analysis on the first `sensitivity_top` solutions (0 = none).
    #[serde(default)]
    pub sensitivity_top: usize,
    /// Mode E with an imposed landmark: keep only lineups aimed exactly at
    /// this point (within 1 unit).
    #[serde(default)]
    pub required_landmark: Option<Vec3>,
}

fn still_only() -> Vec<Motion> {
    vec![Motion::Still]
}

impl SearchRequest {
    pub fn new(kind: GrenadeKind, target: Target, mode: SearchMode) -> Self {
        Self {
            kind,
            target,
            mode,
            stances: vec![Stance::Standing, Stance::Crouched],
            throw_modes: ThrowMode::ALL.to_vec(),
            anchored_only: false,
            budget: 200_000,
            max_solutions: 10,
            max_positions: 48,
            yaw_window_deg: 60.0,
            weights: QualityWeights::default(),
            robustness_trials: 200,
            seed: 1,
            threads: 0,
            motions: still_only(),
            profile: None,
            sensitivity_top: 0,
            required_landmark: None,
        }
    }

    /// The weights in force: the profile's, else `weights`.
    pub fn effective_weights(&self) -> QualityWeights {
        self.profile.map_or(self.weights, Profile::weights)
    }

    /// Checks a request that comes from outside (browser, website, bot)
    /// before [`search`] runs it: finite numbers and bounded work. [`search`]
    /// itself trusts its caller.
    pub fn validate(&self) -> Result<(), String> {
        let finite = |v: Vec3| v.is_finite();
        let ok_mode = match &self.mode {
            SearchMode::FixedPosition { feet } => finite(*feet),
            SearchMode::Zone { min, max } => finite(*min) && finite(*max) && min.cmple(*max).all(),
            SearchMode::Positions { feet } => {
                !feet.is_empty()
                    && feet.len() as u64 <= MAX_POSITIONS
                    && feet.iter().all(|f| finite(*f))
            }
            SearchMode::Inverse { max_distance } => {
                max_distance.is_finite() && *max_distance > 0.0 && *max_distance <= 20_000.0
            }
        };
        if !ok_mode {
            return Err("zone ou position invalide".into());
        }
        if self.stances.is_empty() || self.throw_modes.is_empty() || self.motions.is_empty() {
            return Err("aucune posture, aucun mode de lancer ou aucun mouvement".into());
        }
        if self.motions.len() > 16 {
            return Err("16 mouvements au plus".into());
        }
        for m in &self.motions {
            m.validate()?;
        }
        if self.sensitivity_top > 10 {
            return Err("sensitivity_top dépasse 10".into());
        }
        if self.required_landmark.is_some_and(|p| !p.is_finite()) {
            return Err("repère imposé invalide".into());
        }
        if !(self.yaw_window_deg.is_finite() && (0.0..=180.0).contains(&self.yaw_window_deg)) {
            return Err("yaw_window_deg doit être entre 0 et 180".into());
        }
        let limits = [
            ("budget", self.budget, MAX_BUDGET),
            ("max_solutions", self.max_solutions as u64, MAX_SOLUTIONS),
            ("max_positions", self.max_positions as u64, MAX_POSITIONS),
            (
                "robustness_trials",
                self.robustness_trials as u64,
                MAX_TRIALS,
            ),
        ];
        for (name, v, max) in limits {
            if v > max {
                return Err(format!("{name} = {v} dépasse le maximum {max}"));
            }
        }
        Ok(())
    }
}

/// Limits of [`SearchRequest::validate`].
pub const MAX_BUDGET: u64 = 5_000_000;
pub const MAX_SOLUTIONS: u64 = 100;
pub const MAX_POSITIONS: u64 = 1_000;
pub const MAX_TRIALS: u64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Candidates,
    Coarse,
    Refine,
    Robustness,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SearchProgress {
    pub stage: Stage,
    pub evaluated: u64,
    pub budget: u64,
    pub starts: usize,
    /// Valid candidates found so far (before deduplication).
    pub valid: usize,
    pub elapsed_ms: u64,
    /// Simulations answered from the cache.
    #[serde(default)]
    pub cache_hits: u64,
    /// Starts dropped before any simulation (target out of reach).
    #[serde(default)]
    pub rejected: usize,
}

/// Crosshair landmark used by a solution and the offset to apply from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrosshairRef {
    pub anchor: CrosshairAnchor,
    /// Aim = anchor view + offset, degrees (0, 0 for an exact landmark).
    pub offset_pitch: f32,
    pub offset_yaw: f32,
    pub offset_deg: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Solution {
    pub spec: ThrowSpec,
    pub trajectory: Trajectory,
    pub effect: Effect,
    pub position: PositionAnchor,
    pub placement: Vec<PlacementStep>,
    pub crosshair: Option<CrosshairRef>,
    pub robustness: Robustness,
    pub scores: Scores,
    /// Not dominated by another solution of this result.
    pub pareto: bool,
    #[serde(default)]
    pub difficulty: Option<Difficulty>,
    #[serde(default)]
    pub instructions: Instructions,
    /// Walking distance from the nearest spawn, units.
    #[serde(default)]
    pub walk: Option<f32>,
    /// Map callout nearest to the throw position.
    #[serde(default)]
    pub callout: Option<String>,
    #[serde(default)]
    pub sensitivity: Option<Sensitivity>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub solutions: Vec<Solution>,
    pub evaluated: u64,
    pub starts: usize,
    pub budget_exhausted: bool,
    pub cancelled: bool,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub cache_hits: u64,
    #[serde(default)]
    pub rejected: usize,
}

struct Start {
    anchor: PositionAnchor,
    mode: ThrowMode,
    motion: Motion,
    eye: Vec3,
    landmarks: std::sync::Arc<Vec<CrosshairAnchor>>,
}

/// Memo of simulated throws: the same throw (bit-identical spec) against the
/// same target is never simulated twice. Shared by the threads of a search,
/// and reusable across searches on the same world (the browser keeps one).
/// Bounded: once full, it is cleared (cheap, and searches stay correct).
#[derive(Default)]
pub struct EvalCache {
    map: Mutex<std::collections::HashMap<u64, (f32, Effect)>>,
    hits: AtomicU64,
}

/// Entries kept before the cache is cleared (≈ 40 bytes each).
pub const CACHE_CAPACITY: usize = 1 << 20;

impl EvalCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.map.lock().map_or(0, |m| m.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    fn key(spec: &ThrowSpec, target: &Target) -> u64 {
        // FNV-1a over the exact bits of everything that shapes the result.
        let text = format!("{spec:?}|{target:?}");
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in text.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    fn get(&self, k: u64) -> Option<(f32, Effect)> {
        let v = self.map.lock().ok()?.get(&k).copied();
        if v.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
        }
        v
    }

    fn put(&self, k: u64, v: (f32, Effect)) {
        if let Ok(mut m) = self.map.lock() {
            if m.len() >= CACHE_CAPACITY {
                m.clear();
            }
            m.insert(k, v);
        }
    }
}

#[derive(Clone)]
struct Cand {
    start: usize,
    view: ViewAngles,
    objective: f32,
    effect: Effect,
    /// Index of the landmark aimed at exactly, if any.
    landmark: Option<usize>,
}

struct Ctx<'a> {
    world: &'a LineupWorld,
    req: &'a SearchRequest,
    evaluated: AtomicU64,
    cancel: &'a AtomicBool,
    started: Option<Instant>,
    cache: &'a EvalCache,
    hits0: u64,
    rejected: usize,
}

/// Start time for the reports. `wasm32-unknown-unknown` has no clock (the
/// standard library panics there): no start time, elapsed reported as 0.
fn clock() -> Option<Instant> {
    if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
        None
    } else {
        Some(Instant::now())
    }
}

fn elapsed_ms(started: Option<Instant>) -> u64 {
    started.map_or(0, |t| t.elapsed().as_millis() as u64)
}

/// Simulations kept for the Monte Carlo of the finalists: the exploration
/// stops before it eats them (at most half the budget).
fn robustness_reserve(req: &SearchRequest) -> u64 {
    let want = (req.max_solutions as u64 * 2) * (req.robustness_trials as u64 + 1);
    want.min(req.budget / 2)
}

impl Ctx<'_> {
    fn stop(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
            || self.evaluated.load(Ordering::Relaxed)
                >= self.req.budget.saturating_sub(robustness_reserve(self.req))
    }

    fn spec(&self, s: &Start, view: ViewAngles) -> ThrowSpec {
        ThrowSpec {
            kind: self.req.kind,
            feet: s.anchor.feet,
            view,
            stance: s.anchor.stance,
            mode: s.mode,
            motion: s.motion,
        }
    }

    /// One native simulation, counted against the budget (a cached answer
    /// costs nothing).
    fn eval(&self, s: &Start, view: ViewAngles) -> Option<(f32, Effect)> {
        if self.stop() {
            return None;
        }
        let spec = self.spec(s, view);
        let key = EvalCache::key(&spec, &self.req.target);
        if let Some(v) = self.cache.get(key) {
            return Some(v);
        }
        self.evaluated.fetch_add(1, Ordering::Relaxed);
        let traj = simulate_end(self.world, &spec);
        let effect = self.req.target.evaluate(self.world, self.req.kind, &traj);
        let v = (self.req.target.objective(&effect, &traj), effect);
        self.cache.put(key, v);
        Some(v)
    }

    fn progress(&self, stage: Stage, starts: usize, valid: usize) -> SearchProgress {
        SearchProgress {
            stage,
            evaluated: self.evaluated.load(Ordering::Relaxed),
            budget: self.req.budget,
            starts,
            valid,
            elapsed_ms: elapsed_ms(self.started),
            cache_hits: self.cache.hits() - self.hits0,
            rejected: self.rejected,
        }
    }
}

fn threads(req: &SearchRequest) -> usize {
    if req.threads > 0 {
        req.threads
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    }
}

/// Runs `f` on every item, spread over worker threads; results keep item order.
/// One thread runs inline: no thread is spawned (none can be on
/// `wasm32-unknown-unknown`).
fn par_map<T: Sync, R: Send>(items: &[T], n: usize, f: impl Fn(usize, &T) -> R + Sync) -> Vec<R> {
    let n = n.clamp(1, items.len().max(1));
    if n == 1 {
        return items.iter().enumerate().map(|(i, x)| f(i, x)).collect();
    }
    let next = AtomicU64::new(0);
    let out: Mutex<Vec<(usize, R)>> = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|sc| {
        for _ in 0..n {
            sc.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed) as usize;
                    if i >= items.len() {
                        break;
                    }
                    let r = f(i, &items[i]);
                    out.lock().expect("worker panicked").push((i, r));
                }
            });
        }
    });
    let mut v = out.into_inner().expect("worker panicked");
    v.sort_by_key(|(i, _)| *i);
    v.into_iter().map(|(_, r)| r).collect()
}

/// Typed, imported or replayed coordinates, put back on the floor the way the
/// movement code rests a player, then matched to an anchor when the spot is one.
fn fixed_position(
    world: &LineupWorld,
    req: &SearchRequest,
    feet: Vec3,
    stance: Stance,
) -> Option<PositionAnchor> {
    let feet = world.snap_to_floor(feet + Vec3::Y * 16.0, stance, 40.0)?;
    if !world.can_stand(feet, stance) {
        return None;
    }
    // The exact spot may itself be an anchor (a corner, a wall end).
    let near = position_anchors(
        world,
        feet - Vec3::new(24.0, 2.0, 24.0),
        feet + Vec3::new(24.0, 2.0, 24.0),
        stance,
        8.0,
        64,
    );
    match near
        .into_iter()
        .find(|a| a.feet.distance(feet) <= a.tolerance.max(0.5))
    {
        Some(a) => Some(PositionAnchor { feet, ..a }),
        None if !req.anchored_only => Some(PositionAnchor::free(feet, stance)),
        None => None,
    }
}

/// Halton (2, 3) samples fill a zone with free (anchor-less) reachable spots.
fn fill_zone(
    world: &LineupWorld,
    min: Vec3,
    max: Vec3,
    stance: Stance,
    want: usize,
    out: &mut Vec<PositionAnchor>,
) {
    let lo = min.min(max);
    let hi = min.max(max);
    let mut i = 1u32;
    let mut added = 0;
    while added < want && i < 4096 {
        let (u, v) = (halton(i, 2), halton(i, 3));
        i += 1;
        let (x, z) = (lo.x + (hi.x - lo.x) * u, lo.z + (hi.z - lo.z) * v);
        if let Some(p) = world
            .floors(x, z, lo.y, hi.y, stance)
            .into_iter()
            .find(|&p| world.can_stand(p, stance) && world.reachable(p))
        {
            out.push(PositionAnchor::free(p, stance));
            added += 1;
        }
    }
}

/// Positions to throw from, best anchors first.
fn positions(world: &LineupWorld, req: &SearchRequest) -> Vec<PositionAnchor> {
    let mut out = Vec::new();
    for &stance in &req.stances {
        match &req.mode {
            SearchMode::FixedPosition { feet } => {
                out.extend(fixed_position(world, req, *feet, stance));
            }
            SearchMode::Positions { feet } => {
                for &f in feet {
                    out.extend(fixed_position(world, req, f, stance));
                }
            }
            SearchMode::Zone { min, max } => {
                let anchors = position_anchors(world, *min, *max, stance, 32.0, 400);
                let anchored = anchors.len();
                out.extend(anchors);
                if !req.anchored_only && anchored < req.max_positions {
                    fill_zone(
                        world,
                        *min,
                        *max,
                        stance,
                        req.max_positions - anchored,
                        &mut out,
                    );
                }
            }
            SearchMode::Inverse { max_distance } => {
                // Every anchor of the map around the target, the nearest
                // first among equal scores; free spots only to fill up.
                let c = req.target.center();
                let b = world.level.def.bounds();
                let r = Vec3::new(*max_distance, 0.0, *max_distance);
                let min = (c - r).max(b.min).with_y(b.min.y);
                let max = (c + r).min(b.max).with_y(b.max.y);
                let mut anchors = position_anchors(world, min, max, stance, 48.0, 1600);
                anchors.retain(|a| horizontal(a.feet - c) <= *max_distance);
                anchors.sort_by(|a, b2| {
                    b2.score
                        .total_cmp(&a.score)
                        .then(a.feet.distance(c).total_cmp(&b2.feet.distance(c)))
                });
                let anchored = anchors.len();
                out.extend(anchors);
                if !req.anchored_only && anchored < req.max_positions {
                    let mut free = Vec::new();
                    fill_zone(
                        world,
                        min,
                        max,
                        stance,
                        req.max_positions - anchored,
                        &mut free,
                    );
                    free.retain(|a| horizontal(a.feet - c) <= *max_distance);
                    out.extend(free);
                }
            }
        }
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
    out.truncate(req.max_positions.max(1));
    out
}

fn horizontal(v: Vec3) -> f32 {
    Vec3::new(v.x, 0.0, v.z).length()
}

/// Upper bound of the horizontal distance a grenade can travel from `eye`:
/// its speed never grows beyond what falling from the release height to the
/// lowest point of the map gives (bounces lose energy), and it lives at most
/// as long as its fuse (smoke: 6 s cap plus the rest delay; molotov: its air
/// time). Sound: a start beyond it can never reach the target.
pub fn max_reach(
    world: &LineupWorld,
    kind: ps_weapons::GrenadeKind,
    eye: Vec3,
    motion: &Motion,
) -> f32 {
    use ps_weapons::GrenadeKind as K;
    let g = &world.grenades;
    let run = match motion {
        Motion::Still => 0.0,
        Motion::Release { velocity } => velocity.length(),
        _ => world.carry_speed(kind) + world.movement.jump_impulse,
    };
    let v0 = g.throw_speed + run * 1.25;
    let drop = (eye.y - world.level.def.bounds().min.y).max(0.0);
    let vmax = (v0 * v0 + 2.0 * world.movement.gravity * g.gravity_scale * drop).sqrt();
    let life = match kind {
        K::Flash => g.fuse_flash,
        K::He => g.fuse_he,
        K::Molotov => g.molotov_max_air,
        K::Smoke => 6.2,
    } + 2.0 * world.dt as f32;
    vmax * life
}
/// Radical inverse of `i` in base `b` (Halton low-discrepancy sequence).
pub fn halton(mut i: u32, b: u32) -> f32 {
    let (mut f, mut r) = (1.0f32, 0.0f32);
    while i > 0 {
        f /= b as f32;
        r += f * (i % b) as f32;
        i /= b;
    }
    r
}

/// Coarse pass of one start: every landmark in the yaw window, then a grid.
/// Returns the candidates, best first.
fn coarse(ctx: &Ctx, s: &Start, si: usize) -> Vec<Cand> {
    let req = ctx.req;
    let to_target = forward_to_angles(req.target.center() - s.eye);
    let mut c = Vec::new();
    for (li, l) in s.landmarks.iter().enumerate() {
        let dyaw = ps_sim_core::math::wrap_degrees(l.view.yaw - to_target.yaw).abs();
        if dyaw > req.yaw_window_deg {
            continue;
        }
        let Some((objective, effect)) = ctx.eval(s, l.view) else {
            break;
        };
        c.push(Cand {
            start: si,
            view: l.view,
            objective,
            effect,
            landmark: Some(li),
        });
    }
    if !req.anchored_only {
        let step = 4.0;
        let ny = (req.yaw_window_deg / step).ceil() as i32;
        'grid: for ip in 0..=((85.0 + 45.0) / step) as i32 {
            for iy in -ny..=ny {
                let view =
                    ViewAngles::new(-45.0 + ip as f32 * step, to_target.yaw + iy as f32 * step);
                let Some((objective, effect)) = ctx.eval(s, view) else {
                    break 'grid;
                };
                c.push(Cand {
                    start: si,
                    view,
                    objective,
                    effect,
                    landmark: None,
                });
            }
        }
    }
    c.sort_by(|a, b| a.objective.total_cmp(&b.objective));
    c
}

/// Compass search: try ±step on pitch and yaw, move on improvement, halve the
/// step otherwise, down to 0.02°. Discontinuities are fine: no gradient used.
fn refine(ctx: &Ctx, s: &Start, mut c: Cand) -> Cand {
    let mut step = 2.0f32;
    while step >= 0.02 && !ctx.stop() {
        let mut improved = false;
        for (dp, dy) in [(step, 0.0), (-step, 0.0), (0.0, step), (0.0, -step)] {
            let view = ViewAngles::new(c.view.pitch + dp, c.view.yaw + dy);
            let Some((objective, effect)) = ctx.eval(s, view) else {
                return c;
            };
            if objective < c.objective {
                c = Cand {
                    view,
                    objective,
                    effect,
                    landmark: None,
                    ..c
                };
                improved = true;
                break;
            }
        }
        // A valid point lineup dead on target needs no more precision.
        if c.effect.valid && c.effect.accuracy > 0.95 {
            break;
        }
        if !improved {
            step *= 0.5;
        }
    }
    c
}

/// Runs the search. `cancel` stops it at the next simulation, keeping every
/// solution already validated; `on_progress` is called between stages.
pub fn search(
    world: &LineupWorld,
    req: &SearchRequest,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn(&SearchProgress) + Sync),
) -> SearchResult {
    search_with_cache(world, req, &EvalCache::new(), cancel, on_progress)
}

/// [`search`] with a cache kept by the caller (same world only).
pub fn search_with_cache(
    world: &LineupWorld,
    req: &SearchRequest,
    cache: &EvalCache,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn(&SearchProgress) + Sync),
) -> SearchResult {
    let mut ctx = Ctx {
        world,
        req,
        evaluated: AtomicU64::new(0),
        cancel,
        started: clock(),
        cache,
        hits0: cache.hits(),
        rejected: 0,
    };
    let nthreads = threads(req);
    let weights = req.effective_weights();

    // 1. Candidate starts: positions × throw modes × motions, with their
    // visible landmarks; starts that cannot reach the target are rejected
    // before any simulation.
    let pos = positions(world, req);
    let mut starts = Vec::new();
    let landmark_sets = par_map(&pos, nthreads, |_, a| {
        let eye = world.eye(a.feet, a.stance);
        (
            eye,
            std::sync::Arc::new(crosshair_anchors(world, eye, 2500.0)),
        )
    });
    let center = req.target.center();
    let reach_margin = req.target.size() + world.smoke.radius;
    for (a, (eye, lm)) in pos.iter().zip(landmark_sets) {
        for &motion in &req.motions {
            // Moving throws start from the same spot: the eye moves at most
            // by the motion's own reach, included in `max_reach`'s speed.
            let reach = max_reach(world, req.kind, eye, &motion)
                + motion.ticks() as f32 * world.dt as f32 * world.carry_speed(req.kind) * 1.5;
            if horizontal(center - eye) > reach + reach_margin {
                ctx.rejected += req.throw_modes.len();
                continue;
            }
            for &mode in &req.throw_modes {
                starts.push(Start {
                    anchor: a.clone(),
                    mode,
                    motion,
                    eye,
                    landmarks: lm.clone(),
                });
            }
        }
    }
    let ctx = ctx;
    on_progress(&ctx.progress(Stage::Candidates, starts.len(), 0));

    // 2. Coarse pass, every start in parallel.
    let coarse_lists = par_map(&starts, nthreads, |i, s| coarse(&ctx, s, i));
    let valid_coarse = coarse_lists
        .iter()
        .flatten()
        .filter(|c| c.effect.valid)
        .count();
    on_progress(&ctx.progress(Stage::Coarse, starts.len(), valid_coarse));

    // 3. Refinement: exact landmark hits are kept as they are; the best other
    // candidates of each start are refined.
    let mut finals: Vec<Cand> = Vec::new();
    let mut to_refine: Vec<Cand> = Vec::new();
    for list in &coarse_lists {
        finals.extend(
            list.iter()
                .filter(|c| c.landmark.is_some() && c.effect.valid)
                .take(4)
                .cloned(),
        );
        to_refine.extend(
            list.iter()
                .filter(|c| c.landmark.is_none())
                .take(3)
                .cloned(),
        );
    }
    to_refine.sort_by(|a, b| a.objective.total_cmp(&b.objective));
    to_refine.truncate(req.max_solutions * 6);
    let refined = par_map(&to_refine, nthreads, |_, c| {
        refine(&ctx, &starts[c.start], c.clone())
    });
    finals.extend(refined.into_iter().filter(|c| c.effect.valid));
    on_progress(&ctx.progress(Stage::Refine, starts.len(), finals.len()));

    // 4. Pre-rank without robustness, deduplicate, then Monte Carlo the finalists.
    let pre: Vec<(Cand, Option<CrosshairRef>, Scores)> = finals
        .into_iter()
        .map(|c| {
            let s = &starts[c.start];
            let xref = landmark_ref(s, &c);
            let exact = xref.as_ref().is_some_and(|x| x.offset_deg < 0.05);
            let placement = s.anchor.steps(c.view);
            let memo = MemoryLoad {
                placement: &placement,
                exact_landmark: exact,
                has_landmark: xref.is_some(),
                stance: s.anchor.stance,
                mode: s.mode,
                motion: &s.motion,
            };
            let scores = Scores {
                effect: c.effect.accuracy,
                coverage: c.effect.coverage.unwrap_or(c.effect.accuracy),
                robustness: 0.0,
                precision: 0.0,
                position: s.anchor.score,
                crosshair: crosshair_score(xref.as_ref().map(|x| (x.anchor.score, x.offset_deg))),
                execution: motion_execution_score(s.anchor.stance, s.mode, &s.motion),
                memorization: memo.score(),
                accessibility: 0.0,
                time: 0.0,
                quality: 0.0,
            }
            .weigh(&weights);
            (c, xref, scores)
        })
        .filter(|(_, x, _)| !req.anchored_only || x.as_ref().is_some_and(|x| x.offset_deg < 0.05))
        .filter(|(_, x, _)| {
            req.required_landmark.is_none_or(|p| {
                x.as_ref()
                    .is_some_and(|x| x.offset_deg < 0.05 && x.anchor.point.distance(p) <= 1.0)
            })
        })
        .collect();
    let mut pre = dedup(&starts, pre);
    pre.truncate(req.max_solutions * 2);
    let finished = par_map(&pre, nthreads, |i, (c, xref, scores)| {
        let s = &starts[c.start];
        let spec = ctx.spec(s, c.view);
        let model = ErrorModel::for_motion(
            s.anchor.tolerance,
            xref.as_ref().is_some_and(|x| x.offset_deg < 0.05),
            &s.motion,
        );
        let remaining = req
            .budget
            .saturating_sub(ctx.evaluated.load(Ordering::Relaxed));
        // One simulation for the nominal landing point, then the trials.
        let trials = (req.robustness_trials as u64).min(remaining.saturating_sub(1)) as u32;
        let rob = robustness(
            world,
            &spec,
            &req.target,
            model,
            trials,
            0.08,
            req.seed ^ i as u64,
        );
        ctx.evaluated
            .fetch_add(rob.trials as u64 + (trials > 0) as u64, Ordering::Relaxed);
        let trajectory = simulate(world, &spec);
        let walk = world.walk_from_spawn(spec.feet);
        let scores = Scores {
            robustness: rob.ci_low,
            precision: precision_score(rob.spread, req.target.size()),
            accessibility: accessibility_score(walk),
            time: time_score(
                trajectory.release_tick as f32 * world.dt as f32,
                trajectory.flight_time,
            ),
            ..*scores
        }
        .weigh(&weights);
        let callout = world.callout(spec.feet).map(str::to_string);
        Solution {
            spec,
            effect: c.effect,
            position: s.anchor.clone(),
            placement: s.anchor.steps(c.view),
            crosshair: xref.clone(),
            robustness: rob,
            difficulty: Some(Difficulty::estimate(
                rob.ci_low,
                scores.execution,
                scores.memorization,
            )),
            instructions: instructions(
                &s.anchor,
                xref.as_ref(),
                &spec,
                callout.as_deref(),
                world.dt as f32 * 1000.0,
            ),
            scores,
            trajectory,
            pareto: false,
            walk,
            callout,
            sensitivity: None,
        }
    });
    on_progress(&ctx.progress(Stage::Robustness, starts.len(), finished.len()));

    // 5. Rank: quality first, Pareto flags on the kept solutions.
    let mut solutions = finished;
    solutions.sort_by(|a, b| b.scores.quality.total_cmp(&a.scores.quality));
    solutions.truncate(req.max_solutions);
    let front = pareto_front(&solutions.iter().map(|s| s.scores).collect::<Vec<_>>());
    for i in front {
        solutions[i].pareto = true;
    }
    // Sensitivity of the best ones (explicitly asked: it costs a few hundred
    // simulations per solution).
    let top = req.sensitivity_top.min(solutions.len());
    if top > 0 && !cancel.load(Ordering::Relaxed) {
        let sens = par_map(&solutions[..top], nthreads, |i, s| {
            let model = ErrorModel::for_motion(
                s.position.tolerance,
                s.crosshair.as_ref().is_some_and(|x| x.offset_deg < 0.05),
                &s.spec.motion,
            );
            sensitivity(
                world,
                &s.spec,
                &req.target,
                &model,
                64,
                req.seed ^ (i as u64) << 8,
            )
        });
        for (s, x) in solutions.iter_mut().zip(sens) {
            s.sensitivity = Some(x);
        }
    }
    on_progress(&ctx.progress(Stage::Done, starts.len(), solutions.len()));
    SearchResult {
        solutions,
        evaluated: ctx.evaluated.load(Ordering::Relaxed),
        starts: starts.len(),
        // The exploration stopped on its cap (budget minus the robustness reserve).
        budget_exhausted: ctx.evaluated.load(Ordering::Relaxed)
            >= req.budget.saturating_sub(robustness_reserve(req)),
        cancelled: cancel.load(Ordering::Relaxed),
        elapsed_ms: elapsed_ms(ctx.started),
        cache_hits: cache.hits() - ctx.hits0,
        rejected: ctx.rejected,
    }
}

/// The landmark aimed at exactly, or the closest one within 3° (with offset).
fn landmark_ref(s: &Start, c: &Cand) -> Option<CrosshairRef> {
    if let Some(li) = c.landmark {
        return Some(CrosshairRef {
            anchor: s.landmarks[li].clone(),
            offset_pitch: 0.0,
            offset_yaw: 0.0,
            offset_deg: 0.0,
        });
    }
    let aim = c.view.forward();
    s.landmarks
        .iter()
        .map(|l| (l, angular_error_deg(aim, l.view.forward())))
        .filter(|(_, e)| *e < 3.0)
        .max_by(|(a, ea), (b, eb)| {
            crosshair_score(Some((a.score, *ea))).total_cmp(&crosshair_score(Some((b.score, *eb))))
        })
        .map(|(l, e)| CrosshairRef {
            anchor: l.clone(),
            offset_pitch: c.view.pitch - l.view.pitch,
            offset_yaw: ps_sim_core::math::wrap_degrees(c.view.yaw - l.view.yaw),
            offset_deg: e,
        })
}

/// Drops near-identical lineups (same stance and throw, feet within 8 units,
/// aim within 0.75°), keeping the best pre-score. Lineups with different
/// landmarks are kept apart: they are taught differently.
fn dedup(
    starts: &[Start],
    mut v: Vec<(Cand, Option<CrosshairRef>, Scores)>,
) -> Vec<(Cand, Option<CrosshairRef>, Scores)> {
    v.sort_by(|a, b| b.2.quality.total_cmp(&a.2.quality));
    let mut kept: Vec<(Cand, Option<CrosshairRef>, Scores)> = Vec::new();
    for item in v {
        let (c, x, _) = &item;
        let s = &starts[c.start];
        let dup = kept.iter().any(|(k, kx, _)| {
            let t = &starts[k.start];
            t.anchor.stance == s.anchor.stance
                && t.mode == s.mode
                && t.motion == s.motion
                && t.anchor.feet.distance(s.anchor.feet) < 8.0
                && angular_error_deg(k.view.forward(), c.view.forward()) < 0.75
                && kx.as_ref().map(|r| r.anchor.point) == x.as_ref().map(|r| r.anchor.point)
        });
        if !dup {
            kept.push(item);
        }
    }
    kept
}
