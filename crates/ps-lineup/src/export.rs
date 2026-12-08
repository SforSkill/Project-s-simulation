//! Saved lineups: console commands, dependency fingerprint, revalidation,
//! near-duplicate detection, replacement proposals and pre-generation.

use glam::Vec3;
use ps_sim::training::Teleport;
use serde::{Deserialize, Serialize};

use crate::anchors::{
    PlacementStep, PositionAnchor, PositionAnchorKind, angular_error_deg, crosshair_anchors,
    position_anchors,
};
use crate::instructions::Instructions;
use crate::robust::{ErrorModel, Robustness, robustness};
use crate::score::{Difficulty, Scores};
use crate::search::{CrosshairRef, SearchMode, SearchRequest, Solution};
use crate::target::Target;
use crate::throw::{Motion, Stance, ThrowSpec, simulate};
use crate::world::LineupWorld;

/// Record format version. 2 adds motion, instructions, difficulty, callouts,
/// route and path; a schema 1 record still reads (every new field defaults).
pub const RECORD_SCHEMA: u32 = 2;

/// FNV-1a 64: stable across platforms and releases (unlike `DefaultHasher`).
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// What a lineup depends on. Any change sends it back to revalidation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineupDeps {
    pub map: String,
    pub map_version: u32,
    /// Collision geometry (planes, bounds, flags, materials of every brush).
    pub collision_hash: String,
    /// Grenade, smoke and movement settings that shape a throw, and the tick.
    pub physics_hash: String,
    /// Version of the simulation workspace that computed it.
    pub simulation: String,
    /// Render colours of the materials (what landmarks look like).
    #[serde(default)]
    pub appearance_hash: String,
}

impl LineupDeps {
    pub fn of(world: &LineupWorld) -> Self {
        let def = &world.level.def;
        // `Debug` of floats prints the shortest exact representation: stable.
        let geo = format!("{:?}", world.level.world.brushes);
        let m = &world.movement;
        let phys = format!(
            "{:?}|{:?}|{}|{}|{}|{}|{}",
            world.grenades,
            world.smoke,
            m.gravity,
            m.eye_height,
            m.duck_eye_height,
            m.hull_half_width,
            world.dt
        );
        let look = format!("{:?}|{:?}", world.materials, def.sky_color);
        Self {
            map: def.name.clone(),
            map_version: def.version,
            collision_hash: format!("{:016x}", fnv1a(geo.as_bytes())),
            physics_hash: format!("{:016x}", fnv1a(phys.as_bytes())),
            simulation: env!("CARGO_PKG_VERSION").to_string(),
            appearance_hash: format!("{:016x}", fnv1a(look.as_bytes())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationStatus {
    /// Dependencies unchanged, or replayed with the same result.
    Valid,
    /// Still works, but the trajectory or landing moved.
    Modified,
    /// A landmark or the spot changed: a human must check the instructions.
    ToRevalidate,
    /// No longer reaches the target.
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineupRecord {
    pub schema: u32,
    /// Content address: same throw on the same dependencies = same id.
    pub id: String,
    pub spec: ThrowSpec,
    pub target: Target,
    pub position: PositionAnchor,
    pub placement: Vec<PlacementStep>,
    pub crosshair: Option<CrosshairRef>,
    pub end: Vec3,
    pub flight_time: f32,
    pub robustness: Robustness,
    pub scores: Scores,
    pub deps: LineupDeps,
    pub status: ValidationStatus,
    #[serde(default)]
    pub instructions: Instructions,
    #[serde(default)]
    pub difficulty: Option<Difficulty>,
    /// Map callout of the throw position and of the target.
    #[serde(default)]
    pub callout: Option<String>,
    #[serde(default)]
    pub target_callout: Option<String>,
    /// Walking route from the nearest spawn (videos: "how to get there").
    #[serde(default)]
    pub route: Vec<Vec3>,
    /// Grenade path, one point every [`PATH_STRIDE`] ticks, then the end.
    #[serde(default)]
    pub path: Vec<Vec3>,
    #[serde(default)]
    pub bounces: Vec<Vec3>,
    /// Thrower's feet during the motion (running and jump throws).
    #[serde(default)]
    pub thrower: Vec<Vec3>,
}

/// Ticks between two stored path points (128 Hz: 16 points a second).
pub const PATH_STRIDE: usize = 8;

fn decimate(points: &[Vec3], end: Vec3) -> Vec<Vec3> {
    let mut v: Vec<Vec3> = points.iter().step_by(PATH_STRIDE).copied().collect();
    if v.last() != Some(&end) {
        v.push(end);
    }
    v
}

impl LineupRecord {
    pub fn from_solution(world: &LineupWorld, target: &Target, s: &Solution) -> Self {
        let deps = LineupDeps::of(world);
        let key = format!("{:?}|{}|{}", s.spec, deps.collision_hash, deps.physics_hash);
        Self {
            schema: RECORD_SCHEMA,
            id: format!("{:016x}", fnv1a(key.as_bytes())),
            spec: s.spec,
            target: *target,
            position: s.position.clone(),
            placement: s.placement.clone(),
            crosshair: s.crosshair.clone(),
            end: s.trajectory.end,
            flight_time: s.trajectory.flight_time,
            robustness: s.robustness,
            scores: s.scores,
            deps,
            status: ValidationStatus::Valid,
            instructions: s.instructions.clone(),
            difficulty: s.difficulty,
            callout: s
                .callout
                .clone()
                .or_else(|| world.callout(s.spec.feet).map(str::to_string)),
            target_callout: world.callout(target.center()).map(str::to_string),
            route: world.route_from_spawn(s.spec.feet).unwrap_or_default(),
            path: if s.trajectory.points.is_empty() {
                decimate(&simulate(world, &s.spec).points, s.trajectory.end)
            } else {
                decimate(&s.trajectory.points, s.trajectory.end)
            },
            bounces: s.trajectory.bounces.clone(),
            thrower: s.trajectory.thrower.clone(),
        }
    }

    /// Console block reproducing the throw position and aim (practice only:
    /// the game must refuse these commands outside training sessions).
    pub fn commands(&self) -> String {
        console_commands(&self.spec)
    }
}

/// Console block that loads the lineup in a training session by its id
/// (`lineup_load`), followed by the exact placement for older clients.
pub fn load_commands(rec: &LineupRecord) -> String {
    format!("lineup_load {}\n{}", rec.id, console_commands(&rec.spec))
}

/// `setpos` (feet), `setang` (pitch yaw roll, degrees, Project S convention:
/// Y up, yaw 0 = −Z, positive pitch looks up) and `setstance`, in the format
/// of the training commands (`ps_sim::training`): exact numbers, so the
/// commands reproduce the lineup bit for bit.
pub fn console_commands(spec: &ThrowSpec) -> String {
    Teleport {
        feet: spec.feet,
        view: spec.view,
        crouched: spec.stance == Stance::Crouched,
    }
    .console()
}
/// Replays a saved lineup on the current map and rules.
pub fn revalidate(world: &LineupWorld, rec: &LineupRecord) -> ValidationStatus {
    let deps = LineupDeps::of(world);
    if deps == rec.deps {
        return ValidationStatus::Valid;
    }
    if deps.map != rec.deps.map || !world.can_stand(rec.spec.feet, rec.spec.stance) {
        return ValidationStatus::Incompatible;
    }
    let traj = simulate(world, &rec.spec);
    if !rec.target.evaluate(world, rec.spec.kind, &traj).valid {
        return ValidationStatus::Incompatible;
    }
    // The landmark must still be a visible convex corner at the same place.
    if let Some(x) = &rec.crosshair {
        let eye = world.eye(rec.spec.feet, rec.spec.stance);
        let still = crosshair_anchors(world, eye, x.anchor.distance + 64.0)
            .iter()
            .any(|a| a.point.distance(x.anchor.point) < 0.5);
        if !still {
            return ValidationStatus::ToRevalidate;
        }
    }
    if traj.end.distance(rec.end) <= 2.0 {
        ValidationStatus::Valid
    } else {
        ValidationStatus::Modified
    }
}

/// Why a revalidation changed (or kept) a status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevalidationReport {
    pub id: String,
    pub status: ValidationStatus,
    /// Dependencies that changed since the record was computed.
    pub changed: Vec<String>,
    /// Human-readable reasons (French), one per check that did not pass.
    pub reasons: Vec<String>,
    pub new_end: Option<Vec3>,
    pub new_robustness: Option<Robustness>,
    /// The position is still the same kind of anchor.
    pub position_ok: bool,
    /// The aim landmark is still there and visible.
    pub landmark_ok: bool,
    /// The video shows something that changed (map, look, trajectory).
    pub video_stale: bool,
    /// Updated dependencies, to store with the new status.
    pub deps: LineupDeps,
}

/// Full revalidation after a patch: dependencies, trajectory, effect,
/// robustness (`trials` Monte Carlo draws, same seed as the record), position
/// anchor, landmark, video. The old record is never modified: the caller
/// stores the report next to it (versions are kept).
pub fn revalidate_report(
    world: &LineupWorld,
    rec: &LineupRecord,
    trials: u32,
) -> RevalidationReport {
    let deps = LineupDeps::of(world);
    let mut changed = Vec::new();
    let d = &rec.deps;
    if deps.map != d.map {
        changed.push("map".into());
    }
    if deps.map_version != d.map_version {
        changed.push("map_version".into());
    }
    if deps.collision_hash != d.collision_hash {
        changed.push("collision".into());
    }
    if deps.physics_hash != d.physics_hash {
        changed.push("physics".into());
    }
    if !d.appearance_hash.is_empty() && deps.appearance_hash != d.appearance_hash {
        changed.push("appearance".into());
    }
    let mut reasons = Vec::new();
    let mut report = RevalidationReport {
        id: rec.id.clone(),
        status: ValidationStatus::Valid,
        changed: changed.clone(),
        reasons: Vec::new(),
        new_end: None,
        new_robustness: None,
        position_ok: true,
        landmark_ok: true,
        video_stale: false,
        deps: deps.clone(),
    };
    if changed.is_empty() {
        return report;
    }
    if deps.map != d.map || !world.can_stand(rec.spec.feet, rec.spec.stance) {
        reasons.push("la position n'existe plus (mur, sol ou carte changés)".into());
        report.status = ValidationStatus::Incompatible;
        report.position_ok = false;
        report.video_stale = true;
        report.reasons = reasons;
        return report;
    }
    let traj = simulate(world, &rec.spec);
    report.new_end = Some(traj.end);
    let effect = rec.target.evaluate(world, rec.spec.kind, &traj);
    if !effect.valid {
        reasons.push(format!(
            "la grenade n'atteint plus la cible (arrivée à {:.0} unités)",
            effect.miss
        ));
        report.status = ValidationStatus::Incompatible;
        report.video_stale = true;
        report.reasons = reasons;
        return report;
    }
    let moved = traj.end.distance(rec.end);
    if moved > 2.0 {
        reasons.push(format!("point d'arrivée déplacé de {moved:.0} unités"));
        report.status = ValidationStatus::Modified;
        report.video_stale = true;
    }
    // The position must still be the same kind of anchor.
    if rec.position.kind != PositionAnchorKind::Free {
        let f = rec.spec.feet;
        let near = position_anchors(
            world,
            f - Vec3::new(24.0, 2.0, 24.0),
            f + Vec3::new(24.0, 2.0, 24.0),
            rec.spec.stance,
            8.0,
            64,
        );
        let same = near
            .iter()
            .any(|a| a.kind == rec.position.kind && a.feet.distance(f) <= a.tolerance.max(0.5));
        if !same {
            reasons.push("le repère de placement a disparu ou changé".into());
            report.position_ok = false;
            report.status = ValidationStatus::ToRevalidate;
        }
    }
    // The landmark must still be a visible landmark at the same place.
    if let Some(x) = &rec.crosshair {
        let eye = world.eye(rec.spec.feet, rec.spec.stance);
        let still = crosshair_anchors(world, eye, x.anchor.distance + 64.0)
            .iter()
            .any(|a| a.point.distance(x.anchor.point) < 0.5);
        if !still {
            reasons.push("le repère de visée n'est plus visible".into());
            report.landmark_ok = false;
            report.status = ValidationStatus::ToRevalidate;
        }
    }
    if changed
        .iter()
        .any(|c| c == "appearance" || c == "collision")
    {
        report.video_stale = true;
    }
    if trials > 0 {
        let model = ErrorModel::for_motion(
            rec.position.tolerance,
            rec.crosshair.as_ref().is_some_and(|x| x.offset_deg < 0.05),
            &rec.spec.motion,
        );
        let r = robustness(
            world,
            &rec.spec,
            &rec.target,
            model,
            trials,
            0.0,
            rec.robustness.seed,
        );
        // A drop beyond the old interval is a real change, not noise.
        if r.ci_high < rec.robustness.ci_low {
            reasons.push(format!(
                "robustesse en baisse : {:.0} % contre {:.0} %",
                r.rate * 100.0,
                rec.robustness.rate * 100.0
            ));
            if report.status == ValidationStatus::Valid {
                report.status = ValidationStatus::Modified;
            }
        }
        report.new_robustness = Some(r);
    }
    report.reasons = reasons;
    report
}

/// Near-duplicate measures between two lineups of the same map.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Similarity {
    /// Distance between the throw positions, units.
    pub position: f32,
    /// Angle between the aims, degrees.
    pub aim_deg: f32,
    /// Mean distance between the two paths resampled by arc length, units.
    pub trajectory: f32,
    /// Distance between the landing points, units.
    pub effect: f32,
    /// Same grenade, stance, buttons and kind of motion.
    pub same_execution: bool,
    pub same_landmark: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DupVerdict {
    /// Same throw: keep one (the better scored).
    Duplicate,
    /// Same effect, taught differently (other spot, landmark or execution):
    /// worth keeping as a variant.
    Variant,
    Distinct,
}

fn resample(path: &[Vec3], n: usize) -> Vec<Vec3> {
    if path.len() < 2 {
        return path.to_vec();
    }
    let seg: Vec<f32> = path.windows(2).map(|w| w[0].distance(w[1])).collect();
    let total: f32 = seg.iter().sum();
    if total <= 0.0 {
        return vec![path[0]; n];
    }
    let mut out = Vec::with_capacity(n);
    let (mut i, mut acc) = (0usize, 0.0f32);
    for k in 0..n {
        let t = total * k as f32 / (n - 1) as f32;
        while i + 1 < seg.len() && acc + seg[i] < t {
            acc += seg[i];
            i += 1;
        }
        let f = if seg[i] > 0.0 {
            ((t - acc) / seg[i]).clamp(0.0, 1.0)
        } else {
            0.0
        };
        out.push(path[i].lerp(path[i + 1], f));
    }
    out
}

fn motion_kind(m: &Motion) -> u8 {
    match m {
        Motion::Still => 0,
        Motion::Run { .. } => 1,
        Motion::Jump { .. } => 2,
        Motion::RunJump { .. } => 3,
        Motion::Release { .. } => 4,
    }
}

pub fn similarity(a: &LineupRecord, b: &LineupRecord) -> Similarity {
    let (pa, pb) = (resample(&a.path, 32), resample(&b.path, 32));
    let trajectory = if pa.is_empty() || pb.is_empty() {
        a.end.distance(b.end)
    } else {
        pa.iter().zip(&pb).map(|(x, y)| x.distance(*y)).sum::<f32>() / pa.len() as f32
    };
    Similarity {
        position: a.spec.feet.distance(b.spec.feet),
        aim_deg: angular_error_deg(a.spec.view.forward(), b.spec.view.forward()),
        trajectory,
        effect: a.end.distance(b.end),
        same_execution: a.spec.kind == b.spec.kind
            && a.spec.stance == b.spec.stance
            && a.spec.mode == b.spec.mode
            && motion_kind(&a.spec.motion) == motion_kind(&b.spec.motion),
        same_landmark: a.crosshair.as_ref().map(|x| x.anchor.point)
            == b.crosshair.as_ref().map(|x| x.anchor.point),
    }
}

/// Thresholds: a duplicate is the same throw within 8 units, 0.75° and a
/// landing within 16 units; a variant reaches the same spot (landing within
/// 64 units) with the same grenade by another way.
pub fn classify(a: &LineupRecord, b: &LineupRecord) -> DupVerdict {
    if a.deps.map != b.deps.map || a.spec.kind != b.spec.kind {
        return DupVerdict::Distinct;
    }
    let s = similarity(a, b);
    if s.same_execution && s.position < 8.0 && s.aim_deg < 0.75 && s.effect < 16.0 {
        DupVerdict::Duplicate
    } else if s.effect < 64.0 {
        DupVerdict::Variant
    } else {
        DupVerdict::Distinct
    }
}

/// Replacement candidates for a lineup that no longer works: same grenade
/// and target, from the same spot first, then from around it (±256 units).
pub fn replacement_request(rec: &LineupRecord, budget: u64) -> Vec<SearchRequest> {
    let mut fixed = SearchRequest::new(
        rec.spec.kind,
        rec.target,
        SearchMode::FixedPosition {
            feet: rec.spec.feet,
        },
    );
    fixed.stances = vec![rec.spec.stance];
    fixed.budget = budget / 2;
    fixed.max_solutions = 3;
    let r = Vec3::new(256.0, 64.0, 256.0);
    let mut around = SearchRequest::new(
        rec.spec.kind,
        rec.target,
        SearchMode::Zone {
            min: rec.spec.feet - r,
            max: rec.spec.feet + r,
        },
    );
    around.budget = budget / 2;
    around.max_solutions = 5;
    around.max_positions = 32;
    vec![fixed, around]
}

/// Targets worth pre-generating lineups for on a new map: each bomb site (a
/// zone to smoke or flash) and each callout (a point).
pub fn pregeneration_targets(world: &LineupWorld) -> Vec<(String, Target)> {
    let def = &world.level.def;
    let mut out = Vec::new();
    // A site is far larger than one smoke (≈ 670 × 580 units against a
    // smoke radius of ~150): the target is a landing in its middle.
    for site in &def.bomb_sites {
        let c = (site.min + site.max) * 0.5;
        let Some(p) = world.snap_to_floor(
            Vec3::new(c.x, site.max.y, c.z),
            Stance::Standing,
            site.max.y - site.min.y + 64.0,
        ) else {
            continue;
        };
        out.push((
            format!("site {}", site.name),
            Target::Point {
                pos: p,
                radius: 128.0,
            },
        ));
    }
    for l in &def.labels {
        let Some(p) = world.snap_to_floor(l.pos + Vec3::Y * 64.0, Stance::Standing, 512.0) else {
            continue;
        };
        out.push((
            l.text.clone(),
            Target::Point {
                pos: p,
                radius: 96.0,
            },
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ps_sim_core::ViewAngles;
    use ps_weapons::GrenadeKind;

    #[test]
    fn fnv_reference_vectors() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn command_block_uses_engine_convention() {
        let spec = ThrowSpec {
            kind: GrenadeKind::Smoke,
            feet: Vec3::new(120.5, 0.0, -340.25),
            view: ViewAngles::new(18.4, 92.1),
            stance: Stance::Crouched,
            mode: crate::throw::ThrowMode::Full,
            motion: Default::default(),
        };
        assert_eq!(
            console_commands(&spec),
            "setpos 120.5 0 -340.25\nsetang 18.4 92.1 0\nsetstance crouched\n"
        );
    }
}
