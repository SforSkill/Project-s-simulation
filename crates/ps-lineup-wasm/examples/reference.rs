//! Native reference answers for `js/check.mjs`, which runs the same requests
//! through the real `.wasm` and compares the answers byte for byte.
//!
//! ```sh
//! PS_CONTENT_DIR=../Project-s-content cargo run --release -p ps-lineup-wasm --example reference -- ps_citadel > reference.json
//! ```

use ps_lineup::search::SearchRequest;
use ps_lineup::{SearchMode, Stance, Target, ThrowMode, ThrowSpec};
use ps_lineup_wasm::{Engine, InitRequest, Op};
use ps_sim::GameData;
use ps_sim_core::{Team, Vec3, ViewAngles};
use ps_weapons::GrenadeKind;
use serde_json::{Value, json};

fn main() {
    let map = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "ps_citadel".into());
    let dir = ps_sim_core::config::find_data_dir();
    let init = InitRequest::from_dir(&dir, &map).expect("data files");
    let (engine, answer) = Engine::init(&init).expect("init");
    let data = GameData::load(&dir).expect("game data");
    let level = &engine.world().level;
    let spawn = level
        .def
        .spawns
        .iter()
        .find(|s| s.team == Team::Attack)
        .expect("attack spawn")
        .pos;
    let site = level.def.bomb_sites.first().expect("bomb site");
    let site_c = (site.min + site.max) * 0.5;
    let feet = engine
        .world()
        .snap_to_floor(spawn + Vec3::Y * 16.0, Stance::Standing, 64.0)
        .expect("spawn floor");
    // Zone around the walkable spot closest to 1000 u from the site, as the
    // bench of ps-lineup.
    let from = level
        .nav
        .nodes
        .iter()
        .copied()
        .min_by(|a, b| {
            (a.distance(site_c) - 1000.0)
                .abs()
                .total_cmp(&(b.distance(site_c) - 1000.0).abs())
        })
        .expect("nav nodes");
    let spec = ThrowSpec {
        kind: GrenadeKind::Smoke,
        feet,
        view: ViewAngles::new(35.0, 12.5),
        stance: Stance::Standing,
        mode: ThrowMode::Full,
        motion: Default::default(),
    };
    let target = Target::Area {
        min: site_c - Vec3::new(128.0, 0.0, 128.0),
        max: site_c + Vec3::new(128.0, 112.0, 128.0),
        min_coverage: 0.3,
    };
    let mut req = SearchRequest::new(
        GrenadeKind::Smoke,
        target,
        SearchMode::Zone {
            min: from - Vec3::new(256.0, 64.0, 256.0),
            max: from + Vec3::new(256.0, 64.0, 256.0),
        },
    );
    req.budget = 40_000;
    req.max_positions = 12;
    req.robustness_trials = 64;
    req.max_solutions = 3;

    let mut cases: Vec<Value> = Vec::new();
    let mut run = |op: Op, input: String| -> String {
        let output = engine.call(op, &input).expect("call");
        cases.push(json!({ "op": op as u32, "input": input, "output": output }));
        output
    };
    run(Op::Simulate, serde_json::to_string(&spec).unwrap());
    let result: Value =
        serde_json::from_str(&run(Op::Search, serde_json::to_string(&req).unwrap())).unwrap();
    if let Some(best) = result["solutions"].get(0) {
        let rec: Value = serde_json::from_str(&run(
            Op::Record,
            json!({ "target": target, "solution": best }).to_string(),
        ))
        .unwrap();
        run(Op::Revalidate, rec["record"].to_string());
    }
    eprintln!(
        "{map}: {} solutions, {} simulations",
        result["solutions"].as_array().map_or(0, Vec::len),
        result["evaluated"]
    );
    assert_eq!(
        answer.data_fingerprint,
        format!("{:016x}", data.fingerprint())
    );
    println!("{}", json!({ "map": map, "init": answer, "cases": cases }));
}
