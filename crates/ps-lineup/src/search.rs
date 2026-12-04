//! Trajectory Search Engine: hierarchical, budgeted, cancellable.
//!
//! The objective is discontinuous (a bounce appears or not), so the search uses
//! no gradient: (1) candidate starts from position anchors, (2) exact throws at
//! every visible crosshair anchor (joint position × landmark search) plus a
//! coarse yaw × pitch grid, (3) compass refinement around the best candidates,
//! (4) Monte Carlo robustness on the finalists, (5) ranking and Pareto front.
//! The search is heuristic: a result never claims the space was exhausted.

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
use crate::robust::{ErrorModel, Robustness, robustness};
use crate::score::{QualityWeights, Scores, crosshair_score, execution_score, pareto_front};
use crate::target::{Effect, Target};
use crate::throw::{Stance, ThrowMode, ThrowSpec, Trajectory, simulate, simulate_end};
use crate::world::LineupWorld;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum SearchMode {
    /// Mode A: the player's exact position is given.
    FixedPosition { feet: Vec3 },
    /// Modes B, C and F: any reachable spot of a zone (a large zone is the
    /// inverse search). Anchored spots are tried first.
    Zone { min: Vec3, max: Vec3 },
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
        }
    }

    /// Checks a request that comes from outside (browser, website, bot)
    /// before [`search`] runs it: finite numbers and bounded work. [`search`]
    /// itself trusts its caller.
    pub fn validate(&self) -> Result<(), String> {
        let finite = |v: Vec3| v.is_finite();
        let ok_mode = match self.mode {
            SearchMode::FixedPosition { feet } => finite(feet),
            SearchMode::Zone { min, max } => finite(min) && finite(max) && min.cmple(max).all(),
        };
        if !ok_mode {
            return Err("zone ou position invalide".into());
        }
        if self.stances.is_empty() || self.throw_modes.is_empty() {
            return Err("aucune posture ou aucun mode de lancer".into());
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub solutions: Vec<Solution>,
    pub evaluated: u64,
    pub starts: usize,
    pub budget_exhausted: bool,
    pub cancelled: bool,
    pub elapsed_ms: u64,
}

struct Start {
    anchor: PositionAnchor,
    mode: ThrowMode,
    eye: Vec3,
    landmarks: Vec<CrosshairAnchor>,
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

impl Ctx<'_> {
    fn stop(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
            || self.evaluated.load(Ordering::Relaxed) >= self.req.budget
    }

    fn spec(&self, s: &Start, view: ViewAngles) -> ThrowSpec {
        ThrowSpec {
            kind: self.req.kind,
            feet: s.anchor.feet,
            view,
            stance: s.anchor.stance,
            mode: s.mode,
        }
    }

    /// One native simulation, counted against the budget.
    fn eval(&self, s: &Start, view: ViewAngles) -> Option<(f32, Effect)> {
        if self.stop() {
            return None;
        }
        self.evaluated.fetch_add(1, Ordering::Relaxed);
        let spec = self.spec(s, view);
        let traj = simulate_end(self.world, &spec);
        let effect = self.req.target.evaluate(self.world, self.req.kind, &traj);
        Some((self.req.target.objective(&effect, &traj), effect))
    }

    fn progress(&self, stage: Stage, starts: usize, valid: usize) -> SearchProgress {
        SearchProgress {
            stage,
            evaluated: self.evaluated.load(Ordering::Relaxed),
            budget: self.req.budget,
            starts,
            valid,
            elapsed_ms: elapsed_ms(self.started),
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

/// Positions to throw from, best anchors first.
fn positions(world: &LineupWorld, req: &SearchRequest) -> Vec<PositionAnchor> {
    let mut out = Vec::new();
    for &stance in &req.stances {
        match req.mode {
            SearchMode::FixedPosition { feet } => {
                // Typed or imported coordinates are put back on the floor the
                // way the movement code rests a player (just above it).
                let Some(feet) = world.snap_to_floor(feet + Vec3::Y * 16.0, stance, 40.0) else {
                    continue;
                };
                if !world.can_stand(feet, stance) {
                    continue;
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
                    Some(a) => out.push(PositionAnchor { feet, ..a }),
                    None if !req.anchored_only => out.push(PositionAnchor::free(feet, stance)),
                    None => {}
                }
            }
            SearchMode::Zone { min, max } => {
                let anchors = position_anchors(world, min, max, stance, 32.0, 400);
                let anchored = anchors.len();
                out.extend(anchors);
                if !req.anchored_only && anchored < req.max_positions {
                    // Halton (2, 3) samples fill the zone where no anchor exists.
                    let lo = min.min(max);
                    let hi = min.max(max);
                    let mut i = 1u32;
                    let mut added = 0;
                    while added < req.max_positions - anchored && i < 4096 {
                        let (u, v) = (halton(i, 2), halton(i, 3));
                        i += 1;
                        let top = Vec3::new(
                            lo.x + (hi.x - lo.x) * u,
                            hi.y + 1.0,
                            lo.z + (hi.z - lo.z) * v,
                        );
                        if let Some(p) = world.snap_to_floor(top, stance, hi.y - lo.y + 64.0)
                            && p.y >= lo.y - 1.0
                            && world.can_stand(p, stance)
                            && world.reachable(p)
                        {
                            out.push(PositionAnchor::free(p, stance));
                            added += 1;
                        }
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
    out.truncate(req.max_positions.max(1));
    out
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
    let ctx = Ctx {
        world,
        req,
        evaluated: AtomicU64::new(0),
        cancel,
        started: clock(),
    };
    let nthreads = threads(req);

    // 1. Candidate starts: positions × throw modes, with their visible landmarks.
    let pos = positions(world, req);
    let mut starts = Vec::new();
    let landmark_sets = par_map(&pos, nthreads, |_, a| {
        let eye = world.eye(a.feet, a.stance);
        (eye, crosshair_anchors(world, eye, 2500.0))
    });
    for (a, (eye, lm)) in pos.iter().zip(landmark_sets) {
        for &mode in &req.throw_modes {
            starts.push(Start {
                anchor: a.clone(),
                mode,
                eye,
                landmarks: lm.clone(),
            });
        }
    }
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
            let scores = Scores {
                effect: c.effect.accuracy,
                robustness: 0.0,
                position: s.anchor.score,
                crosshair: crosshair_score(xref.as_ref().map(|x| (x.anchor.score, x.offset_deg))),
                execution: execution_score(s.anchor.stance, s.mode),
                quality: 0.0,
            }
            .weigh(&req.weights);
            (c, xref, scores)
        })
        .filter(|(_, x, _)| !req.anchored_only || x.as_ref().is_some_and(|x| x.offset_deg < 0.05))
        .collect();
    let mut pre = dedup(&starts, pre);
    pre.truncate(req.max_solutions * 2);
    let finished = par_map(&pre, nthreads, |i, (c, xref, scores)| {
        let s = &starts[c.start];
        let spec = ctx.spec(s, c.view);
        let model = ErrorModel::for_lineup(
            s.anchor.tolerance,
            xref.as_ref().is_some_and(|x| x.offset_deg < 0.05),
        );
        let remaining = req
            .budget
            .saturating_sub(ctx.evaluated.load(Ordering::Relaxed));
        let trials = (req.robustness_trials as u64).min(remaining) as u32;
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
            .fetch_add(rob.trials as u64, Ordering::Relaxed);
        let scores = Scores {
            robustness: rob.ci_low,
            ..*scores
        }
        .weigh(&req.weights);
        Solution {
            spec,
            trajectory: simulate(world, &spec),
            effect: c.effect,
            position: s.anchor.clone(),
            placement: s.anchor.steps(c.view),
            crosshair: xref.clone(),
            robustness: rob,
            scores,
            pareto: false,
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
    on_progress(&ctx.progress(Stage::Done, starts.len(), solutions.len()));
    SearchResult {
        solutions,
        evaluated: ctx.evaluated.load(Ordering::Relaxed),
        starts: starts.len(),
        budget_exhausted: ctx.evaluated.load(Ordering::Relaxed) >= req.budget,
        cancelled: cancel.load(Ordering::Relaxed),
        elapsed_ms: elapsed_ms(ctx.started),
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
