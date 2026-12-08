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
