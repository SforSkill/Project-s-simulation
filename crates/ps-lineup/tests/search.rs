//! Landmarks, search, robustness and revalidation on a synthetic scene whose
//! geometry (and therefore some answers) is known.

mod common;

use std::sync::atomic::AtomicBool;

use ps_lineup::anchors::{crosshair_anchors, position_anchors};
use ps_lineup::export::{LineupRecord, revalidate};
use ps_lineup::search::search;
use ps_lineup::throw::simulate;
use ps_lineup::{
    PositionAnchorKind, SearchMode, SearchRequest, Stance, Target, ThrowMode, ValidationStatus,
};
use ps_sim_core::Vec3;
use ps_weapons::GrenadeKind;

fn world() -> ps_lineup::LineupWorld {
    common::world_and_sim(common::yard()).0
}

fn quick(target: Target, mode: SearchMode) -> SearchRequest {
    let mut r = SearchRequest::new(GrenadeKind::Smoke, target, mode);
    r.stances = vec![Stance::Standing];
    r.throw_modes = vec![ThrowMode::Full, ThrowMode::Lob];
    r.budget = 40_000;
    r.robustness_trials = 64;
    r.max_solutions = 6;
    r.threads = 2;
    r
}

fn no_progress(_: &ps_lineup::SearchProgress) {}

#[test]
fn finds_the_concave_corner_and_wall_ends() {
    let w = world();
    let a = position_anchors(
        &w,
        Vec3::new(-300.0, 0.0, -100.0),
        Vec3::new(700.0, 8.0, 300.0),
        Stance::Standing,
        16.0,
        2000,
    );
    let hw = w.movement.hull_half_width;
    let near =
        |kind, p: Vec3, tol: f32| a.iter().any(|x| x.kind == kind && x.feet.distance(p) < tol);
    // Back wall (z = 200) meets side wall (x = -200): hull pressed into both.
    assert!(
        near(
            PositionAnchorKind::Corner,
            Vec3::new(-200.0 + hw, 0.0, 200.0 - hw),
            0.5
        ),
        "{a:#?}"
    );
    // The back wall ends at x = 400: last contact with the hull's trailing side.
    assert!(near(
        PositionAnchorKind::WallEnd,
        Vec3::new(400.0 + hw - 0.5, 0.0, 200.0 - hw),
        0.5
    ));
    // Every anchor is a real standing spot with the contacts it claims.
    for x in &a {
        assert!(w.can_stand(x.feet, x.stance), "{x:?}");
        assert!(!x.contacts.is_empty());
    }
    // Nothing in the open middle of the yard.
    assert!(
        !a.iter()
            .any(|x| x.feet.distance(Vec3::new(150.0, 0.0, 0.0)) < 100.0)
    );
}

#[test]
fn crosshair_anchors_are_visible_convex_corners() {
    let w = world();
    let eye = w.eye(Vec3::ZERO, Stance::Standing);
    let a = crosshair_anchors(&w, eye, 2500.0);
    let has = |p: Vec3| a.iter().any(|x| x.point.distance(p) < 0.01);
    // Top corners of the far wall's near face.
    assert!(has(Vec3::new(-400.0, 300.0, -900.0)));
    assert!(has(Vec3::new(400.0, 300.0, -900.0)));
    // Not the hidden back face of the far wall.
    assert!(!has(Vec3::new(0.0, 300.0, -916.0)) && !has(Vec3::new(400.0, 0.0, -916.0)));
    // Not the junction of the side and back walls (concave, not a landmark).
    assert!(!has(Vec3::new(-200.0, 256.0, 216.0)));
    // The view of each anchor points exactly at it.
    for x in &a {
        let err =
            ps_lineup::anchors::angular_error_deg(x.view.forward(), (x.point - eye).normalize());
        assert!(err < 0.01, "{err}");
    }
}

#[test]
fn fixed_position_search_returns_valid_reproducible_lineups() {
    let w = world();
    let target = Target::Point {
        pos: Vec3::new(100.0, 0.0, -600.0),
        radius: 48.0,
    };
    let req = quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO });
    let cancel = AtomicBool::new(false);
    let r = search(&w, &req, &cancel, &no_progress);
    assert!(!r.solutions.is_empty(), "{r:#?}");
    assert!(r.evaluated <= req.budget + 2 * req.robustness_trials as u64);
    for s in &r.solutions {
        assert!(s.effect.valid);
        // Re-simulating the saved spec gives the same landing.
        let t = simulate(&w, &s.spec);
        assert_eq!(t.end, s.trajectory.end);
        assert!(t.end.distance(Vec3::new(100.0, 0.0, -600.0)) <= 48.0 + 2.1);
        assert!(s.robustness.trials > 0 && s.robustness.ci_low <= s.robustness.rate);
        assert!((0.0..=1.0).contains(&s.scores.quality));
    }
    assert!(r.solutions.iter().any(|s| s.pareto));
    // Sorted by quality.
    assert!(
        r.solutions
            .windows(2)
            .all(|p| p[0].scores.quality >= p[1].scores.quality)
    );
    // Same request, same result.
    let again = search(&w, &req, &cancel, &no_progress);
    assert_eq!(again.solutions, r.solutions);
}

#[test]
fn lob_over_the_wall_lands_behind_it() {
    let w = world();
    // Behind the 300-high wall at z = -900, unreachable in a straight line.
    // Known solution: full throw, pitch 50, yaw 0 ends at z = -1497 (smokes
    // slide far on this floor, so most throws over the wall end near -2000).
    let target = Target::Point {
        pos: Vec3::new(0.0, 0.0, -1500.0),
        radius: 64.0,
    };
    let r = search(
        &w,
        &quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO }),
        &AtomicBool::new(false),
        &no_progress,
    );
    let best = r.solutions.first().expect("a lob over the wall exists");
    assert!(best.trajectory.end.z < -916.0);
    let apex = best
        .trajectory
        .points
        .iter()
        .map(|p| p.y)
        .fold(f32::MIN, f32::max);
    assert!(apex > 300.0, "clears the wall: apex {apex}");
}

#[test]
fn impossible_target_returns_nothing() {
    let w = world();
    // A smoke only detonates at rest on the ground: never 900 units up.
    let target = Target::Point {
        pos: Vec3::new(0.0, 900.0, -400.0),
        radius: 8.0,
    };
    let mut req = quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO });
    req.budget = 5_000;
    let r = search(&w, &req, &AtomicBool::new(false), &no_progress);
    assert!(r.solutions.is_empty());
    assert!(r.evaluated > 0);
}

#[test]
fn invalid_start_and_cancellation() {
    let w = world();
    let target = Target::Point {
        pos: Vec3::new(0.0, 0.0, -600.0),
        radius: 48.0,
    };
    // Inside the far wall: no position, no simulation.
    let r = search(
        &w,
        &quick(
            target,
            SearchMode::FixedPosition {
                feet: Vec3::new(0.0, 0.0, -908.0),
            },
        ),
        &AtomicBool::new(false),
        &no_progress,
    );
    assert!(r.solutions.is_empty() && r.evaluated == 0 && r.starts == 0);
    // Cancelled before starting: stops at once and says so.
    let r = search(
        &w,
        &quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO }),
        &AtomicBool::new(true),
        &no_progress,
    );
    assert!(r.cancelled && r.evaluated == 0 && r.solutions.is_empty());
}

#[test]
fn budget_is_respected_single_thread() {
    let w = world();
    let target = Target::Point {
        pos: Vec3::new(100.0, 0.0, -600.0),
        radius: 48.0,
    };
    let mut req = quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO });
    req.budget = 700;
    req.threads = 1;
    let r = search(&w, &req, &AtomicBool::new(false), &no_progress);
    assert!(r.evaluated <= 700, "{}", r.evaluated);
    assert!(r.budget_exhausted);
}

#[test]
fn anchored_only_zone_search_uses_landmarks() {
    let w = world();
    let target = Target::Area {
        min: Vec3::new(-150.0, 0.0, -800.0),
        max: Vec3::new(150.0, 112.0, -500.0),
        min_coverage: 0.3,
    };
    let mut req = quick(
        target,
        SearchMode::Zone {
            min: Vec3::new(-260.0, 0.0, 100.0),
            max: Vec3::new(460.0, 8.0, 200.0),
        },
    );
    req.anchored_only = true;
    req.max_positions = 12;
    let r = search(&w, &req, &AtomicBool::new(false), &no_progress);
    assert!(!r.solutions.is_empty(), "{r:#?}");
    for s in &r.solutions {
        assert_ne!(s.position.kind, PositionAnchorKind::Free);
        let x = s.crosshair.as_ref().expect("landmark");
        assert_eq!(x.offset_deg, 0.0);
        assert_eq!(s.spec.view, x.anchor.view);
        assert!(s.effect.coverage.unwrap() >= 0.3);
        assert!(!s.placement.is_empty());
    }
}

#[test]
fn revalidation_follows_map_changes() {
    let w = world();
    let target = Target::Point {
        pos: Vec3::new(100.0, 0.0, -600.0),
        radius: 48.0,
    };
    let r = search(
        &w,
        &quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO }),
        &AtomicBool::new(false),
        &no_progress,
    );
    let rec = LineupRecord::from_solution(&w, &target, &r.solutions[0]);
    assert_eq!(revalidate(&w, &rec), ValidationStatus::Valid);
    // A new wall across the yard blocks every throw towards the target.
    let mut def = common::yard();
    def.brushes.push(common::bx(
        (-1000.0, 0.0, -150.0),
        (1000.0, 900.0, -134.0),
        "concrete",
    ));
    let changed = common::world_and_sim(def).0;
    assert_ne!(ps_lineup::LineupDeps::of(&changed), rec.deps);
    assert_eq!(revalidate(&changed, &rec), ValidationStatus::Incompatible);
    // Commands reproduce the exact position and aim.
    assert!(rec.commands().starts_with("setpos "));
}

/// Perturbed placements are never dropped silently: a spot off a ledge is a
/// failure (in the denominator), a spot inside a wall is counted as invalid.
#[test]
fn robustness_counts_ledge_falls_as_failures_and_walls_as_invalid() {
    use ps_lineup::Stance;
    use ps_lineup::robust::{ErrorModel, robustness};
    use ps_lineup::target::Target;
    use ps_lineup::throw::{ThrowMode, ThrowSpec};
    use ps_sim_core::ViewAngles;
    use ps_weapons::GrenadeKind;

    // A 64-high platform (x 1000..1200, z -100..100) on the yard floor.
    let mut def = common::yard();
    def.brushes.push(common::bx(
        (1000.0, 0.0, -100.0),
        (1200.0, 64.0, 100.0),
        "concrete",
    ));
    let (w, _) = common::world_and_sim(def);
    let model = ErrorModel {
        pos_sigma: 40.0,
        angle_sigma_deg: 0.0,
        pitch_sigma_deg: None,
        timing_sigma_ms: 0.0,
        stance_slip: 0.0,
        mode_slip: 0.0,
    };
    let spec = |feet: Vec3| ThrowSpec {
        kind: GrenadeKind::Smoke,
        feet,
        view: ViewAngles::new(-30.0, 0.0),
        stance: Stance::Standing,
        mode: ThrowMode::Full,
        motion: Default::default(),
    };
    // Lands anywhere: only the placement can fail.
    let anywhere = Target::Point {
        pos: Vec3::ZERO,
        radius: 1.0e6,
    };

    // On the platform edge: about half the perturbed spots are off it.
    let edge = w
        .snap_to_floor(Vec3::new(1190.0, 80.0, 0.0), Stance::Standing, 64.0)
        .expect("platform top");
    assert!(w.can_stand(edge, Stance::Standing));
    let r = robustness(&w, &spec(edge), &anywhere, model, 400, 0.0, 7);
    assert_eq!(r.trials, 400);
    assert!(r.successes < r.trials, "ledge falls must count as failures");
    assert!(r.rate > 0.2 && r.rate < 0.8, "rate {}", r.rate);

    // Against the platform side, on the floor: spots inside it are invalid,
    // reported, and not counted as successes or failures.
    let side = w
        .snap_to_floor(Vec3::new(1230.0, 16.0, 0.0), Stance::Standing, 64.0)
        .expect("yard floor");
    assert!(w.can_stand(side, Stance::Standing));
    let r = robustness(&w, &spec(side), &anywhere, model, 400, 0.0, 7);
    assert!(r.invalid > 0, "spots inside the platform are reported");
    assert_eq!(r.trials, 400);
}

/// Records: similarity, the patch report, and the video plan, from one search.
#[test]
fn records_dedup_report_and_video_plan() {
    use ps_lineup::export::{
        DupVerdict, classify, pregeneration_targets, replacement_request, revalidate_report,
        similarity,
    };
    use ps_lineup::video::{Cut, Segment, plan};
    let w = world();
    let target = Target::Point {
        pos: Vec3::new(100.0, 0.0, -600.0),
        radius: 48.0,
    };
    let r = search(
        &w,
        &quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO }),
        &AtomicBool::new(false),
        &no_progress,
    );
    assert!(r.solutions.len() >= 2);
    let a = LineupRecord::from_solution(&w, &target, &r.solutions[0]);
    let s = similarity(&a, &a);
    assert!(s.position < 1e-3 && s.aim_deg < 1e-3 && s.trajectory < 1e-3);
    assert_eq!(classify(&a, &a), DupVerdict::Duplicate);
    // Another solution of the same search: never a duplicate (the search
    // already removed those), a variant when it lands nearby.
    let b = LineupRecord::from_solution(&w, &target, &r.solutions[1]);
    assert_ne!(classify(&a, &b), DupVerdict::Duplicate);
    // Patch report on unchanged content: valid, same landing.
    let rep = revalidate_report(&w, &a, 32);
    assert_eq!(rep.status, ValidationStatus::Valid);
    // Nothing changed: nothing recomputed, video still current.
    assert!(rep.changed.is_empty() && rep.new_end.is_none() && !rep.video_stale);
    // Replacement searches stay at the old position first.
    let reqs = replacement_request(&a, 10_000);
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter()
            .all(|q| q.validate().is_ok() && q.budget <= 10_000)
    );
    let _ = pregeneration_targets(&w);
    // Video plan: the grenade drawn in the outside shots is the simulated one.
    let full = plan(&a, 64.0, 30, Cut::Full);
    let short = plan(&a, 64.0, 30, Cut::Short);
    assert!(short.frames.len() < full.frames.len());
    assert!(full.frames.windows(2).all(|f| f[1].t > f[0].t));
    let traj: Vec<_> = full
        .frames
        .iter()
        .filter(|f| f.segment == Segment::Trajectory)
        .collect();
    assert!(!traj.is_empty() && traj.iter().all(|f| !f.first_person));
    let last = traj.last().unwrap().grenade.unwrap();
    assert!(last.distance(a.end) < 1.0, "{last} vs {}", a.end);
    for f in &traj {
        let g = f.grenade.unwrap();
        let d = a
            .path
            .windows(2)
            .map(|w| {
                let (p, q) = (w[0], w[1]);
                let t = ((g - p).dot(q - p) / (q - p).length_squared().max(1e-6)).clamp(0.0, 1.0);
                g.distance(p + (q - p) * t)
            })
            .fold(f32::MAX, f32::min);
        assert!(d < 0.5, "grenade off its path by {d}");
    }
    assert!(full.overlay[0].starts_with("setpos "));
    assert_eq!(full.chapters.first().unwrap().0, Segment::Placement);
    assert_eq!(short.chapters.first().unwrap().0, Segment::Landmark);
}

/// The outside camera of a video sees the landing point through the map's
/// collision (a wall between the default camera and the target is avoided).
#[test]
fn video_cameras_see_the_throw() {
    use ps_lineup::video::{Cut, Segment, Sight, plan_in};
    let w = world();
    let target = Target::Point {
        pos: Vec3::new(100.0, 0.0, -600.0),
        radius: 48.0,
    };
    let r = search(
        &w,
        &quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO }),
        &AtomicBool::new(false),
        &no_progress,
    );
    let a = LineupRecord::from_solution(&w, &target, &r.solutions[0]);
    let p = plan_in(&w, &a, 64.0, 24, Cut::Short);
    for f in p.frames.iter().filter(|f| f.segment == Segment::Result) {
        assert!(w.clear(f.eye, a.end + Vec3::Y * 8.0), "{:?}", f.eye);
    }
}
