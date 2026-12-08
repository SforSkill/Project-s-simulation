//! Phase 4 engine: tolerance map with hand-computed answers, sensitivity,
//! calibration, flash and molotov rules, search modes, cache, new anchors,
//! landmark screen compatibility and written instructions.

mod common;

use std::sync::atomic::AtomicBool;

use ps_lineup::anchors::{
    Feature, LandmarkKind, crosshair_anchors, feature_of, position_anchors, screen_compat,
    vertical_fov_deg,
};
use ps_lineup::robust::{
    Attempt, Dim, ErrorModel, calibrate, robustness, sensitivity, tolerance_map,
};
use ps_lineup::search::{EvalCache, search, search_with_cache};
use ps_lineup::throw::{simulate, simulate_end};
use ps_lineup::{
    Motion, Outcome, PositionAnchorKind, SearchMode, SearchRequest, Stance, Target, ThrowMode,
    ThrowSpec,
};
use ps_sim_core::{Vec3, ViewAngles};
use ps_weapons::GrenadeKind;

fn yard() -> ps_lineup::LineupWorld {
    common::world_and_sim(common::yard()).0
}

fn smoke(feet: Vec3, view: ViewAngles) -> ThrowSpec {
    ThrowSpec::still(
        GrenadeKind::Smoke,
        feet,
        view,
        Stance::Standing,
        ThrowMode::Full,
    )
}

fn no_progress(_: &ps_lineup::SearchProgress) {}

/// Where a player rests on the yard floor at the origin (feet exactly at
/// y = 0 touch the floor brush: the movement code rests 1/32 above it).
fn o() -> Vec3 {
    Vec3::new(0.0, 0.03125, 0.0)
}

// ---------------------------------------------------------------- tolerance

#[test]
fn tolerance_map_everything_valid_gives_the_full_grid() {
    let w = yard();
    let spec = smoke(Vec3::ZERO, ViewAngles::new(10.0, 0.0));
    let anywhere = Target::Point {
        pos: Vec3::ZERO,
        radius: 1.0e6,
    };
    // range 1°, step 0.5°: half = 2 cells, 5 × 5 grid. By hand: every cell
    // works, so each contiguous run through the centre is 5 cells × 0.5°.
    let m = tolerance_map(&w, &spec, &anywhere, 1.0, 0.5);
    assert_eq!(m.size, 5);
    assert_eq!(m.ok.len(), 25);
    assert!(m.ok.iter().all(|&o| o));
    assert_eq!(m.yaw_tolerance, 2.5);
    assert_eq!(m.pitch_tolerance, 2.5);
}

#[test]
fn tolerance_map_nothing_valid_gives_zero() {
    let w = yard();
    let spec = smoke(Vec3::ZERO, ViewAngles::new(10.0, 0.0));
    let nowhere = Target::Point {
        pos: Vec3::new(2900.0, 0.0, 2900.0),
        radius: 1.0,
    };
    let m = tolerance_map(&w, &spec, &nowhere, 1.0, 0.5);
    assert!(m.ok.iter().all(|&o| !o));
    assert_eq!((m.yaw_tolerance, m.pitch_tolerance), (0.0, 0.0));
}

#[test]
fn tolerance_map_counts_only_the_run_through_the_centre() {
    let w = yard();
    // A flash: for a grenade other than a smoke, an area target asks for
    // the detonation point inside it (a smoke would be judged on coverage).
    let nominal = ViewAngles::new(-5.0, 30.0);
    let flash = |view| ThrowSpec {
        kind: GrenadeKind::Flash,
        ..smoke(o(), view)
    };
    let at =
        |dy: f32| simulate_end(&w, &flash(ViewAngles::new(nominal.pitch, nominal.yaw + dy))).end;
    // Landing points at yaw offsets 0, +0.5, +1 (positive yaw turns left,
    // towards −X): keep exactly those three in X.
    let kept = [at(0.0), at(0.5), at(1.0)];
    let (x0, x1) = kept
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.x), b.max(p.x)));
    assert!(
        at(-0.5).x > x1 + 0.1,
        "yaw −0.5 lands right of the kept band"
    );
    let band = Target::Area {
        min: Vec3::new(x0 - 0.05, -100.0, -3000.0),
        max: Vec3::new(x1 + 0.05, 500.0, 3000.0),
        min_coverage: 0.0,
    };
    let spec = flash(nominal);
    let m = tolerance_map(&w, &spec, &band, 1.0, 0.5);
    // By hand: yaw cells −1, −0.5 fail, 0, 0.5, 1 work → 3 × 0.5° = 1.5°.
    assert_eq!(m.yaw_tolerance, 1.5);
    // Row-major layout: the centre row (pitch 0) is cells 10..15.
    assert_eq!(&m.ok[10..15], &[false, false, true, true, true]);
}

// -------------------------------------------------------------- sensitivity

#[test]
fn sensitivity_reports_full_intervals_when_everything_works() {
    let w = yard();
    let spec = ThrowSpec {
        motion: Motion::Jump { release_tick: 10 },
        ..smoke(o(), ViewAngles::new(10.0, 0.0))
    };
    let anywhere = Target::Point {
        pos: Vec3::ZERO,
        radius: 1.0e6,
    };
    let model = ErrorModel::for_motion(4.0, false, &spec.motion);
    let s = sensitivity(&w, &spec, &anywhere, &model, 32, 7);
    let d = |dim| s.dims.iter().find(|x| x.dim == dim).copied().unwrap();
    assert_eq!((d(Dim::X).lo, d(Dim::X).hi), (-32.0, 32.0));
    assert!((d(Dim::Yaw).width() - 12.0).abs() < 1e-3);
    // Timing: 24 ticks each side at 128 Hz = 187.5 ms.
    assert!((d(Dim::Timing).hi - 24.0 * 1000.0 / 128.0).abs() < 0.01);
    assert_eq!(d(Dim::X).rate, Some(1.0));
    assert!(s.placement >= 64.0 && s.timing_ms > 0.0);
}

#[test]
fn sensitivity_of_a_failing_lineup_is_zero() {
    let w = yard();
    let spec = smoke(Vec3::ZERO, ViewAngles::new(10.0, 0.0));
    let nowhere = Target::Point {
        pos: Vec3::new(2900.0, 0.0, 2900.0),
        radius: 1.0,
    };
    let s = sensitivity(&w, &spec, &nowhere, &ErrorModel::default(), 16, 1);
    assert!(s.dims.iter().all(|d| d.lo == 0.0 && d.hi == 0.0));
    // A still throw has no timing dimension.
    assert!(s.dims.iter().all(|d| d.dim != Dim::Timing));
}

#[test]
fn sensitivity_finds_the_ledge() {
    // Standing on a 64-high platform 10 units from its edge (x = 1000):
    // stepping more than 10 + hull half width towards −X falls off.
    let mut def = common::yard();
    def.brushes.push(common::bx(
        (1000.0, 0.0, -100.0),
        (1200.0, 64.0, 100.0),
        "concrete",
    ));
    let (w, _) = common::world_and_sim(def);
    let spec = smoke(
        Vec3::new(1010.0, 64.031_25, 0.0),
        ViewAngles::new(-30.0, 0.0),
    );
    let anywhere = Target::Point {
        pos: Vec3::ZERO,
        radius: 1.0e6,
    };
    let s = sensitivity(&w, &spec, &anywhere, &ErrorModel::default(), 0, 1);
    let x = s.dims.iter().find(|d| d.dim == Dim::X).unwrap();
    let hw = w.movement.hull_half_width;
    // Still standing while the hull overlaps the platform: down to −(10 + hw).
    assert!(
        (x.lo + 10.0 + hw).abs() <= 1.0,
        "{} vs {}",
        x.lo,
        -(10.0 + hw)
    );
    assert_eq!(x.hi, 32.0);
}

// -------------------------------------------------------------- calibration

#[test]
fn calibration_fits_root_mean_square_errors() {
    let a = |dx: f32, dz: f32, dp: f32, dy: f32, t: Option<f32>, st: bool, md: bool| Attempt {
        dx,
        dz,
        dpitch: dp,
        dyaw: dy,
        dt_ms: t,
        stance_ok: st,
        mode_ok: md,
    };
    let attempts = [
        a(3.0, 4.0, 0.5, -1.0, Some(10.0), true, true),
        a(0.0, 0.0, -0.5, 1.0, Some(-30.0), false, true),
        a(-3.0, -4.0, 0.0, 0.0, None, true, false),
        a(0.0, 0.0, 0.0, 0.0, None, true, true),
    ];
    let c = calibrate(&attempts).unwrap();
    // By hand: horizontal distances 5, 0, 5, 0 → per-axis σ = √(50 / 8) = 2.5.
    assert!((c.model.pos_sigma - 2.5).abs() < 1e-5);
    // Yaw: √((1 + 1) / 4) = 0.7071; pitch: √(0.5 / 4) = 0.3536.
    assert!((c.model.angle_sigma_deg - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
    assert!((c.model.pitch_sigma() - 0.353_553_4).abs() < 1e-5);
    // Timing over the two timed attempts: √((100 + 900) / 2) = 22.36 ms.
    assert!((c.model.timing_sigma_ms - 22.360_68).abs() < 1e-3);
    assert_eq!((c.model.stance_slip, c.model.mode_slip), (0.25, 0.25));
    assert_eq!((c.attempts, c.timed_attempts), (4, 2));
    assert!(!c.sufficient, "four attempts never replace the assumptions");
    assert!(calibrate(&[]).is_none());
}

// ---------------------------------------------------- flash, molotov, motion

#[test]
fn flash_detonates_at_its_fuse_and_molotov_fizzles_in_the_air() {
    let w = yard();
    let flash = ThrowSpec {
        kind: GrenadeKind::Flash,
        ..smoke(Vec3::ZERO, ViewAngles::new(45.0, 0.0))
    };
    let t = simulate(&w, &flash);
    assert_eq!(t.outcome, Outcome::Detonated);
    // Fuse 1.6 s, checked at the start of each step: detonates on the first
    // tick whose time reaches it.
    let fuse = w.grenades.fuse_flash;
    assert!(
        (t.flight_time - fuse).abs() <= 2.0 / 128.0 + 1e-4,
        "{} vs {fuse}",
        t.flight_time
    );
    // Straight up, high: the molotov is still in the air after its maximum
    // air time and bursts without fire.
    let up = ThrowSpec {
        kind: GrenadeKind::Molotov,
        ..smoke(Vec3::ZERO, ViewAngles::new(85.0, 0.0))
    };
    let t = simulate(&w, &up);
    assert_eq!(t.outcome, Outcome::Fizzled, "{t:?}");
    // Thrown down at the floor nearby: lands and lights.
    let down = ThrowSpec {
        kind: GrenadeKind::Molotov,
        ..smoke(Vec3::ZERO, ViewAngles::new(-60.0, 0.0))
    };
    assert_eq!(simulate(&w, &down).outcome, Outcome::Detonated);
    // A fizzled molotov never counts as a success, even inside the zone.
    let everywhere = Target::Point {
        pos: Vec3::ZERO,
        radius: 1.0e6,
    };
    let r = robustness(&w, &up, &everywhere, ErrorModel::default(), 64, 0.0, 3);
    assert_eq!(r.successes, 0);
    assert!(r.trials >= 64);
}

#[test]
fn robustness_counts_slips_as_failures() {
    let w = yard();
    // A target only the full throw reaches: every lob or mid slip fails.
    let spec = smoke(o(), ViewAngles::new(5.0, 0.0));
    let end = simulate(&w, &spec).end;
    let target = Target::Point {
        pos: end,
        radius: 40.0,
    };
    let exact = ErrorModel {
        pos_sigma: 0.0,
        angle_sigma_deg: 0.0,
        pitch_sigma_deg: Some(0.0),
        timing_sigma_ms: 0.0,
        stance_slip: 0.0,
        mode_slip: 0.0,
    };
    let r = robustness(&w, &spec, &target, exact, 200, 0.0, 9);
    assert_eq!((r.successes, r.trials), (200, 200));
    assert_eq!(r.spread, 0.0);
    let slipping = ErrorModel {
        mode_slip: 0.5,
        ..exact
    };
    let r = robustness(&w, &spec, &target, slipping, 400, 0.0, 9);
    let fails = r.trials - r.successes;
    // About half the throws use other buttons and all of them miss.
    assert!((150..=250).contains(&fails), "{fails}");
    assert!(r.spread > 40.0);
}

#[test]
fn timing_errors_move_jump_throws() {
    let w = yard();
    let spec = ThrowSpec {
        motion: Motion::Jump { release_tick: 20 },
        ..smoke(o(), ViewAngles::new(10.0, 0.0))
    };
    let end = simulate(&w, &spec).end;
    let target = Target::Point {
        pos: end,
        radius: 8.0,
    };
    let only_timing = ErrorModel {
        pos_sigma: 0.0,
        angle_sigma_deg: 0.0,
        pitch_sigma_deg: Some(0.0),
        timing_sigma_ms: 40.0,
        stance_slip: 0.0,
        mode_slip: 0.0,
    };
    let r = robustness(&w, &spec, &target, only_timing, 200, 0.0, 5);
    assert!(
        r.successes < r.trials,
        "timing must matter for a jump throw"
    );
    assert!(r.spread > 0.0);
}

// ------------------------------------------------------------------- search

fn quick(target: Target, mode: SearchMode) -> SearchRequest {
    let mut r = SearchRequest::new(GrenadeKind::Smoke, target, mode);
    r.stances = vec![Stance::Standing];
    r.throw_modes = vec![ThrowMode::Full, ThrowMode::Lob];
    r.budget = 40_000;
    r.robustness_trials = 48;
    r.max_solutions = 6;
    r.threads = 2;
    r
}

#[test]
fn several_positions_mode_searches_each_spot() {
    let w = yard();
    let target = Target::Point {
        pos: Vec3::new(0.0, 0.0, -600.0),
        radius: 64.0,
    };
    let req = quick(
        target,
        SearchMode::Positions {
            feet: vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(-150.0, 0.0, 100.0)],
        },
    );
    let r = search(&w, &req, &AtomicBool::new(false), &no_progress);
    assert_eq!(r.starts, 4, "2 positions × 2 throw modes");
    assert!(!r.solutions.is_empty());
    for s in &r.solutions {
        assert!(s.effect.valid);
        assert!(s.difficulty.is_some());
        assert!(!s.instructions.steps.is_empty());
        assert!(s.scores.memorization > 0.0 && s.scores.time > 0.0);
    }
}

#[test]
fn inverse_search_rejects_unreachable_starts_and_finds_anchored_spots() {
    let w = yard();
    let target = Target::Point {
        pos: Vec3::new(0.0, 0.0, -600.0),
        radius: 64.0,
    };
    let mut req = quick(
        target,
        SearchMode::Inverse {
            max_distance: 900.0,
        },
    );
    req.kind = GrenadeKind::Flash;
    req.max_positions = 64;
    let r = search(&w, &req, &AtomicBool::new(false), &no_progress);
    assert!(r.starts > 0);
    assert!(
        r.solutions
            .iter()
            .any(|s| s.position.kind != PositionAnchorKind::Free),
        "an anchored solution exists in the yard"
    );
    // A tiny reach (flash fuse) from far away is rejected without simulating.
    let far = Target::Point {
        pos: Vec3::new(2900.0, 0.0, 2900.0),
        radius: 16.0,
    };
    let mut req = quick(
        far,
        SearchMode::FixedPosition {
            feet: Vec3::new(-2900.0, 0.0, -2900.0),
        },
    );
    req.kind = GrenadeKind::Flash;
    let r = search(&w, &req, &AtomicBool::new(false), &no_progress);
    assert_eq!(r.starts, 0);
    assert_eq!(r.rejected, 2);
    assert_eq!(r.evaluated, 0);
}

#[test]
fn cache_answers_repeated_throws() {
    let w = yard();
    let target = Target::Point {
        pos: Vec3::new(100.0, 0.0, -600.0),
        radius: 48.0,
    };
    let mut req = quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO });
    req.robustness_trials = 0;
    let cache = EvalCache::new();
    let a = search_with_cache(&w, &req, &cache, &AtomicBool::new(false), &no_progress);
    let b = search_with_cache(&w, &req, &cache, &AtomicBool::new(false), &no_progress);
    assert!(a.evaluated > 0);
    // Same request, same cache: every throw is answered from memory.
    assert_eq!(b.evaluated, 0, "{b:?}");
    assert!(b.cache_hits >= a.evaluated);
    let ends = |r: &ps_lineup::SearchResult| {
        r.solutions
            .iter()
            .map(|s| s.trajectory.end)
            .collect::<Vec<_>>()
    };
    assert_eq!(ends(&a), ends(&b));
}

#[test]
fn motions_are_searched_and_cost_execution() {
    let w = yard();
    let target = Target::Point {
        pos: Vec3::new(0.0, 0.0, -1400.0),
        radius: 96.0,
    };
    let mut req = quick(target, SearchMode::FixedPosition { feet: Vec3::ZERO });
    req.motions = vec![Motion::Still, Motion::Jump { release_tick: 12 }];
    req.yaw_window_deg = 20.0;
    req.budget = 60_000;
    let r = search(&w, &req, &AtomicBool::new(false), &no_progress);
    assert_eq!(r.starts, 4, "2 throw modes × 2 motions");
    let jumps: Vec<_> = r
        .solutions
        .iter()
        .filter(|s| s.spec.motion != Motion::Still)
        .collect();
    for s in &jumps {
        assert!(s.scores.execution < 1.0);
        assert!(s.trajectory.release_tick == 12);
    }
    assert!(req.validate().is_ok());
    let mut bad = req.clone();
    bad.motions = vec![Motion::Jump {
        release_tick: 10_000,
    }];
    assert!(bad.validate().is_err());
}

// ------------------------------------------------------------------ anchors

/// Hall: floor; a recess (x −64..64, z 300..348 open towards −Z, side walls
/// at x = ±64); a free pillar at (400, 0, 0) 64 × 64 × 192; a crate
/// (−400..−336, 0..48, −32..32); a back wall made of concrete then brick
/// (x −600..0 concrete, 0..600 brick, z 500..516, height 256).
fn hall() -> ps_physics::map::MapDef {
    let mut d = common::yard();
    d.name = "test_hall".into();
    d.brushes = vec![
        common::bx((-3000.0, -32.0, -3000.0), (3000.0, 0.0, 3000.0), "concrete"),
        // Recess: back (z 348..364) and two side walls.
        common::bx((-80.0, 0.0, 348.0), (80.0, 192.0, 364.0), "plaster"),
        common::bx((-80.0, 0.0, 300.0), (-64.0, 192.0, 348.0), "plaster"),
        common::bx((64.0, 0.0, 300.0), (80.0, 192.0, 348.0), "plaster"),
        // Pillar.
        common::bx((368.0, 0.0, -32.0), (432.0, 192.0, 32.0), "concrete"),
        // Crate, lower than a player.
        common::bx((-400.0, 0.0, -32.0), (-336.0, 48.0, 32.0), "crate"),
        // Two-material wall.
        common::bx((-600.0, 0.0, 500.0), (0.0, 256.0, 516.0), "concrete"),
        common::bx((0.0, 0.0, 500.0), (600.0, 256.0, 516.0), "brick"),
    ];
    d
}

#[test]
fn recess_pillar_and_crate_are_recognized() {
    let (w, _) = common::world_and_sim(hall());
    assert_eq!(feature_of(&w, 4), Feature::Pillar);
    assert_eq!(feature_of(&w, 5), Feature::Crate);
    assert_eq!(feature_of(&w, 6), Feature::Wall);
    let a = position_anchors(
        &w,
        Vec3::new(-100.0, 0.0, 250.0),
        Vec3::new(100.0, 8.0, 348.0),
        Stance::Standing,
        8.0,
        4000,
    );
    let hw = w.movement.hull_half_width;
    let niche = a
        .iter()
        .find(|x| x.kind == PositionAnchorKind::Niche)
        .expect("the back corners of the recess are niches");
    assert!((niche.feet.z - (348.0 - hw)).abs() < 0.6, "{niche:?}");
    assert!((niche.feet.x.abs() - (64.0 - hw)).abs() < 0.6, "{niche:?}");
    assert_eq!(niche.score, 1.0);
    assert_eq!(
        niche.surfaces,
        vec!["plaster".to_string(), "plaster".to_string()]
    );
    // Against the pillar: wall-end anchors labelled as the pillar, with the
    // distinctive-object bonus.
    let p = position_anchors(
        &w,
        Vec3::new(300.0, 0.0, -100.0),
        Vec3::new(500.0, 8.0, 100.0),
        Stance::Standing,
        8.0,
        4000,
    );
    let at_pillar = p
        .iter()
        .find(|x| x.features.contains(&Feature::Pillar))
        .expect("anchor at the pillar");
    assert!(at_pillar.score > 0.7);
}

#[test]
fn material_seams_and_intersections_are_landmarks() {
    let (w, _) = common::world_and_sim(hall());
    let eye = Vec3::new(0.0, 64.0, 0.0);
    let l = crosshair_anchors(&w, eye, 2500.0);
    // The concrete/brick seam at x = 0 on the face z = 500 ends at the top
    // edge (y = 256): a "T" a player can aim at.
    let seam = l
        .iter()
        .find(|a| a.kind == LandmarkKind::MaterialSeam)
        .expect("seam landmark");
    assert!(
        seam.point.distance(Vec3::new(0.0, 256.0, 500.0)) < 0.01,
        "{seam:?}"
    );
    let mats = [
        seam.material.as_str(),
        seam.other_material.as_deref().unwrap(),
    ];
    assert!(mats.contains(&"concrete") && mats.contains(&"brick"));
    assert!(seam.contrast > 0.0);
    // The recess side walls end against the back wall: intersections.
    assert!(l.iter().any(|a| a.kind == LandmarkKind::ConcaveCorner));
    // The pillar's top corners stand out: convex, with a corner name.
    let pillar = l
        .iter()
        .find(|a| a.brush == 4 && a.kind == LandmarkKind::ConvexCorner)
        .expect("pillar corner");
    assert!(
        pillar
            .corner
            .as_deref()
            .is_some_and(|c| c.starts_with("top"))
    );
    for a in &l {
        assert!((0.0..=1.0).contains(&a.score));
        assert!(a.screen.quality_independent);
    }
}

#[test]
fn screen_compatibility_by_hand() {
    // vfov(84° at 4:3) = 2·atan(tan 42° × 0.75) = 68.063°.
    assert!((vertical_fov_deg(84.0) - 68.063).abs() < 0.001);
    // A 64-unit edge at 1000 units: atan(0.064) = 3.6619° → at 720 lines
    // 3.6619 × 720 / 68.063 = 38.74 px.
    let s = screen_compat(64.0, 1000.0);
    let p720 = s.px.iter().find(|p| p.1 == 720).unwrap().2;
    assert!((p720 - 38.738).abs() < 0.01, "{p720}");
    assert_eq!(s.resolutions_ok, 5);
    // A 4-unit edge at 3000 units: 0.0764° → 0.81 px at 720: too small anywhere.
    let s = screen_compat(4.0, 3000.0);
    assert_eq!(s.resolutions_ok, 0);
    assert!(s.fovs_ok.is_empty());
}

#[test]
fn instructions_describe_only_real_landmarks() {
    let w = yard();
    let target = Target::Area {
        min: Vec3::new(-150.0, 0.0, -800.0),
        max: Vec3::new(150.0, 112.0, -500.0),
        min_coverage: 0.3,
    };
    let mut req = quick(
        target,
        SearchMode::Zone {
            min: Vec3::new(-300.0, 0.0, -100.0),
            max: Vec3::new(500.0, 8.0, 300.0),
        },
    );
    req.max_positions = 24;
    let r = search(&w, &req, &AtomicBool::new(false), &no_progress);
    assert!(!r.solutions.is_empty());
    for s in &r.solutions {
        let fr = s.instructions.fr().join(" ");
        match &s.crosshair {
            None => assert!(fr.contains("Aucun repère de visée"), "{fr}"),
            Some(x) => {
                // The landmark named is the one found in the geometry.
                let (m, _) = ps_lineup::instructions::material_names(&x.anchor.material);
                assert!(fr.contains(m), "{fr}");
            }
        }
        if s.position.kind == PositionAnchorKind::Free {
            assert!(fr.contains("setpos"), "{fr}");
        } else {
            assert!(fr.contains("toucher"), "{fr}");
        }
        let en = s.instructions.en().join(" ");
        assert!(!en.is_empty());
    }
}

/// Regression (audit of 2026-12-04, « ps_citadel : 0 solution ancrée »): the
/// shipped maps have a roof clip at the top of their bounds; a search over
/// the whole map started inside it and found no floor, hence no anchor.
#[test]
fn whole_map_anchors_on_the_real_maps() {
    let d = common::data();
    // de_foundry ships from content v0.5.0; CI may pin an older content.
    assert!(d.maps.contains_key("ps_citadel"));
    for map in ["ps_citadel", "de_foundry"] {
        let Some(def) = d.maps.get(map).cloned() else {
            eprintln!("{map} absent de ce contenu : ignorée");
            continue;
        };
        let lvl = common::level(def, &d);
        let w = ps_lineup::LineupWorld::new(lvl, &d, &ps_sim::SimConfig::default());
        let b = w.level.def.bounds();
        let a = position_anchors(&w, b.min, b.max, Stance::Standing, 48.0, 4000);
        assert!(a.len() > 20, "{map}: {} anchors", a.len());
        assert!(a.iter().any(|x| x.kind == PositionAnchorKind::Corner));
        assert!(
            a.iter()
                .all(|x| w.reachable(x.feet) && w.can_stand(x.feet, Stance::Standing))
        );
    }
}
