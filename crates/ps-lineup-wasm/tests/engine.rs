//! The browser interface gives the native engine's answers and reports errors
//! as JSON instead of crashing.

use std::sync::atomic::AtomicBool;

use ps_lineup::search::{SearchRequest, search};
use ps_lineup::throw::simulate;
use ps_lineup::{SearchMode, Stance, Target, ThrowMode, ThrowSpec, ValidationStatus};
use ps_lineup_wasm::{Engine, InitRequest, Op, dispatch, output, set_input};
use ps_sim_core::{Team, Vec3, ViewAngles};
use ps_weapons::GrenadeKind;

fn engine() -> Engine {
    let req = InitRequest::from_dir(&ps_sim_core::config::find_data_dir(), "ps_citadel")
        .expect("data files");
    Engine::init(&req).expect("init").0
}

fn spawn_feet(e: &Engine) -> Vec3 {
    let spawn = e
        .world()
        .level
        .def
        .spawns
        .iter()
        .find(|s| s.team == Team::Attack)
        .unwrap()
        .pos;
    e.world()
        .snap_to_floor(spawn + Vec3::Y * 16.0, Stance::Standing, 64.0)
        .unwrap()
}

#[test]
fn simulate_matches_the_native_engine() {
    let e = engine();
    let spec = ThrowSpec {
        kind: GrenadeKind::Smoke,
        feet: spawn_feet(&e),
        view: ViewAngles::new(30.0, 45.0),
        stance: Stance::Standing,
        mode: ThrowMode::Lob,
        motion: Default::default(),
    };
    let out = e
        .call(Op::Simulate, &serde_json::to_string(&spec).unwrap())
        .unwrap();
    let native = serde_json::to_string(&simulate(e.world(), &spec)).unwrap();
    assert_eq!(out, native);
}

#[test]
fn search_record_and_revalidate() {
    let e = engine();
    let feet = spawn_feet(&e);
    // A reachable target: where a real throw from the spawn lands.
    let known = ThrowSpec {
        kind: GrenadeKind::Smoke,
        feet,
        view: ViewAngles::new(25.0, 10.0),
        stance: Stance::Standing,
        mode: ThrowMode::Full,
        motion: Default::default(),
    };
    let target = Target::Point {
        pos: simulate(e.world(), &known).end,
        radius: 96.0,
    };
    let mut req = SearchRequest::new(
        GrenadeKind::Smoke,
        target,
        SearchMode::FixedPosition { feet },
    );
    req.budget = 8_000;
    req.robustness_trials = 32;
    req.max_solutions = 2;
    req.stances = vec![Stance::Standing];
    req.throw_modes = vec![ThrowMode::Full];
    let out = e
        .call(Op::Search, &serde_json::to_string(&req).unwrap())
        .unwrap();
    req.threads = 1;
    let mut native = search(e.world(), &req, &AtomicBool::new(false), &|_| {});
    let mut got: ps_lineup::SearchResult = serde_json::from_str(&out).unwrap();
    native.elapsed_ms = 0;
    got.elapsed_ms = 0;
    assert_eq!(got, native);
    let best = got
        .solutions
        .first()
        .expect("the known throw is in the search space");
    let rec: serde_json::Value = serde_json::from_str(
        &e.call(
            Op::Record,
            &serde_json::json!({ "target": target, "solution": best }).to_string(),
        )
        .unwrap(),
    )
    .unwrap();
    let commands = rec["commands"].as_str().unwrap();
    assert!(commands.starts_with("setpos "), "{commands}");
    let status: ValidationStatus =
        serde_json::from_str(&e.call(Op::Revalidate, &rec["record"].to_string()).unwrap()).unwrap();
    assert_eq!(status, ValidationStatus::Valid);
}

#[test]
fn init_rejects_an_unknown_map() {
    let mut req =
        InitRequest::from_dir(&ps_sim_core::config::find_data_dir(), "ps_citadel").unwrap();
    req.map = "nope".into();
    assert!(Engine::init(&req).err().unwrap().contains("nope"));
}

/// The page's sequence (write the input buffer, call, read the output), with
/// the crate's safe accessors instead of the linear memory.
fn raw(op: u32, input: &str) -> (u32, String) {
    set_input(input.as_bytes());
    let code = dispatch(op);
    (code, output())
}
#[test]
fn dispatch_reports_errors() {
    // Before Init, with an unknown operation, with invalid JSON: code 1.
    let (code, out) = raw(1, "{}");
    assert_eq!(code, 1);
    assert!(out.contains("non initialisé"), "{out}");
    let (code, out) = raw(99, "{}");
    assert_eq!(code, 1);
    assert!(out.contains("opération inconnue 99"), "{out}");
    let (code, out) = raw(0, "not json");
    assert_eq!(code, 1);
    assert!(out.contains("requête JSON invalide"), "{out}");
    // Init through the buffer, then a call: code 0 and the engine's answer.
    let init = InitRequest::from_dir(&ps_sim_core::config::find_data_dir(), "ps_citadel").unwrap();
    let (code, out) = raw(0, &serde_json::to_string(&init).unwrap());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\"collision_hash\""), "{out}");
    let (code, out) = raw(4, "{}");
    assert_eq!(code, 1, "a record is required: {out}");
}

#[test]
fn unbounded_searches_are_refused() {
    let e = engine();
    let feet = spawn_feet(&e);
    let target = Target::Point {
        pos: feet,
        radius: 64.0,
    };
    let mut req = SearchRequest::new(
        GrenadeKind::Smoke,
        target,
        SearchMode::FixedPosition { feet },
    );
    req.budget = u64::MAX;
    let err = e
        .call(Op::Search, &serde_json::to_string(&req).unwrap())
        .unwrap_err();
    assert!(err.contains("budget"), "{err}");
    req.budget = 1000;
    req.yaw_window_deg = -1.0;
    let err = e
        .call(Op::Search, &serde_json::to_string(&req).unwrap())
        .unwrap_err();
    assert!(err.contains("yaw_window_deg"), "{err}");
    assert!(ps_lineup_wasm::buffer(ps_lineup_wasm::MAX_INPUT + 1).is_null());
}

#[test]
fn floor_finds_the_ground_under_a_plan_point() {
    let e = engine();
    let feet = spawn_feet(&e);
    let out = e
        .call(Op::Floor, &format!(r#"{{"x":{},"z":{}}}"#, feet.x, feet.z))
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let y = v["y"].as_f64().expect("a floor at the spawn") as f32;
    assert!((y - feet.y).abs() < 1.0, "floor {y}, spawn feet {}", feet.y);
    assert_eq!(v["reachable"], true);
    // Far outside the map: no floor, and no error.
    let out = e.call(Op::Floor, r#"{"x":1e7,"z":1e7}"#).unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["y"].is_null());
    assert_eq!(v["reachable"], false);
    // Non-finite input is refused.
    assert!(
        e.call(Op::Floor, r#"{"x":0,"z":0,"from_y":-1e40}"#)
            .is_err()
    );
}

#[test]
fn phase4_operations_answer_json() {
    let e = engine();
    let feet = spawn_feet(&e);
    let spec = ThrowSpec::still(
        GrenadeKind::Smoke,
        feet,
        ViewAngles::new(20.0, 0.0),
        Stance::Standing,
        ThrowMode::Full,
    );
    let end = simulate(e.world(), &spec).end;
    let target = Target::Point {
        pos: end,
        radius: 64.0,
    };
    let req = serde_json::json!({ "spec": spec, "target": target, "trials": 16, "seed": 2 });
    let out = e.call(Op::Sensitivity, &req.to_string()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["dims"].as_array().unwrap().len() >= 5, "{out}");
    let req = serde_json::json!({
        "spec": spec, "target": target, "range_deg": 1.0, "step_deg": 0.5
    });
    let out = e.call(Op::Tolerance, &req.to_string()).unwrap();
    assert!(out.contains("yaw_tolerance"));
    // A 1000 × 1000 grid is refused.
    let req = serde_json::json!({
        "spec": spec, "target": target, "range_deg": 50.0, "step_deg": 0.05
    });
    assert!(e.call(Op::Tolerance, &req.to_string()).is_err());
    let req = serde_json::json!({
        "min": feet - Vec3::new(400.0, 2.0, 400.0),
        "max": feet + Vec3::new(400.0, 2.0, 400.0),
        "stance": "standing",
        "eye": feet + Vec3::Y * 64.0,
    });
    let out = e.call(Op::Anchors, &req.to_string()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["map"], "ps_citadel");
    assert!(v["crosshair"].as_array().is_some());
    let out = e.call(Op::Callouts, "{}").unwrap();
    assert!(out.contains("callouts"));
    // Record, then similarity with itself (duplicate) and the report.
    let mut s = SearchRequest::new(
        GrenadeKind::Smoke,
        target,
        SearchMode::FixedPosition { feet },
    );
    s.budget = 20_000;
    s.robustness_trials = 16;
    s.threads = 1;
    let r = search(e.world(), &s, &AtomicBool::new(false), &|_| {});
    let sol = r
        .solutions
        .first()
        .expect("a lineup to its own landing point");
    let rec = serde_json::json!({ "target": target, "solution": sol });
    let out = e.call(Op::Record, &rec.to_string()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let record = v["record"].clone();
    assert_eq!(record["schema"], 2);
    assert!(!record["path"].as_array().unwrap().is_empty());
    let out = e
        .call(
            Op::Similarity,
            &serde_json::json!({ "a": record, "b": record }).to_string(),
        )
        .unwrap();
    assert!(out.contains("\"verdict\":\"duplicate\""), "{out}");
    let out = e
        .call(
            Op::Report,
            &serde_json::json!({ "record": record, "trials": 0 }).to_string(),
        )
        .unwrap();
    assert!(out.contains("\"status\":\"valid\""), "{out}");
    // Searching again reuses the engine's cache.
    let first = e
        .call(Op::Search, &serde_json::to_string(&s).unwrap())
        .unwrap();
    let again = e
        .call(Op::Search, &serde_json::to_string(&s).unwrap())
        .unwrap();
    let ev = |t: &str| serde_json::from_str::<serde_json::Value>(t).unwrap()["evaluated"].clone();
    assert!(ev(&again).as_u64().unwrap() < ev(&first).as_u64().unwrap());
    let _ = ValidationStatus::Valid;
}
