//! The browser engine, run natively on the same content files.

use ps_sim::{GameData, Level, Sim, SimConfig};
use ps_sim_core::cmd::{Buttons, UserCmd};
use ps_sim_core::{PlayerId, ViewAngles};
use ps_sim_net::record::{Recorder, ReplayHeader, SimInput, apply, deep_state_hash};
use ps_sim_wasm::{Engine, InitRequest, Op};
use std::sync::Arc;

fn init() -> (Engine, Arc<GameData>) {
    let dir = ps_sim_core::config::find_data_dir();
    let req = InitRequest::from_dir(&dir).unwrap();
    let (e, a) = Engine::init(&req).unwrap();
    assert!(a.maps.contains(&"ps_citadel".to_string()));
    assert!(a.weapons.iter().any(|w| !w.recoil_pattern.is_empty()));
    let d = e.data().clone();
    (e, d)
}

/// A 20 s match on Citadel, two scripted humans, four bots.
fn record(d: &Arc<GameData>) -> (Vec<u8>, Vec<u64>) {
    let mut rules = d.rules_profile("competitive").unwrap();
    rules.warmup_time = 0.0;
    rules.freeze_time = 1.0;
    let h = ReplayHeader {
        game_version: "test".into(),
        map: "ps_citadel".into(),
        profile: "competitive".into(),
        rules: rules.clone(),
        sim: SimConfig::default(),
        seed: 5,
        data_fingerprint: d.fingerprint(),
        started_unix: 0,
    };
    let level =
        Arc::new(Level::build(d.maps["ps_citadel"].clone(), &d.materials, &d.movement).unwrap());
    let mut sim = Sim::new(d.clone(), level, rules, SimConfig::default(), 5).unwrap();
    let mut rec = Recorder::new(Vec::new(), &h).unwrap();
    for i in 0..6u8 {
        let input = SimInput::Join {
            slot: i,
            name: format!("P{i}"),
            bot: i > 1,
            team: None,
        };
        apply(&mut sim, &input).unwrap();
        rec.input(sim.tick, input);
    }
    apply(&mut sim, &SimInput::ForceStart).unwrap();
    rec.input(sim.tick, SimInput::ForceStart);
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    let mut hashes = Vec::new();
    for _ in 0..128 * 20 {
        for (s, turn) in [(0usize, 0.0f32), (1, 180.0)] {
            let t = sim.tick;
            let view = ViewAngles::new(0.0, (t / 64 % 8) as f32 * 45.0 + turn);
            cmds[s] = Some(UserCmd {
                tick: t,
                buttons_start: Buttons(
                    Buttons::FORWARD | if t % 64 < 6 { Buttons::ATTACK } else { 0 },
                ),
                view_start: view,
                view_end: view,
                ..Default::default()
            });
        }
        rec.step_sim(&sim, &cmds).unwrap();
        sim.step(&mut cmds);
        sim.drain();
        hashes.push(deep_state_hash(&sim));
    }
    rec.finish(sim.tick).unwrap();
    (rec.into_inner(), hashes)
}

fn call(e: &mut Engine, op: Op, input: &[u8]) -> serde_json::Value {
    let out = e
        .call(op, input)
        .unwrap_or_else(|err| panic!("{op:?}: {err}"));
    serde_json::from_str(&out).unwrap()
}

#[test]
fn replay_reconstruction_gives_the_native_states() {
    let (mut e, d) = init();
    let (bytes, _) = record(&d);
    let info = call(&mut e, Op::ReplayLoad, &bytes);
    assert_eq!(info["status"], "complete");
    assert_eq!(info["end"], 2560);
    assert_eq!(info["recorded_states"], 20);
    // Forward, then back (keyframe), then forward again.
    let a = call(
        &mut e,
        Op::ReplayFrames,
        br#"{"from":0,"to":2560,"every":4}"#,
    );
    assert_eq!(a["states"].as_array().unwrap().len(), 641);
    assert_eq!(a["state_checks"], 20);
    assert!(a["first_state_mismatch"].is_null());
    let p0 = &a["states"][300]["players"][0];
    assert!(p0["pos"].is_array() && p0["vel"].is_array() && p0["health"].is_number());
    assert!(
        !a["shots"].as_array().unwrap().is_empty(),
        "the humans shoot"
    );
    let b = call(
        &mut e,
        Op::ReplayFrames,
        br#"{"from":1200,"to":1204,"every":1}"#,
    );
    assert_eq!(b["states"][0]["tick"], 1200);
    assert_eq!(b["states"][0]["players"], a["states"][300]["players"]);
    assert!(
        b["simulated"].as_u64().unwrap() < 1280,
        "seek from a keyframe"
    );
}

#[test]
fn a_scenario_runs_with_live_commands() {
    let (mut e, d) = init();
    let rifle = d
        .catalog
        .weapons
        .iter()
        .find(|w| w.slot == ps_weapons::Slot::Primary)
        .unwrap()
        .id
        .clone();
    let level = Level::build(d.maps["ps_duel_lab"].clone(), &d.materials, &d.movement).unwrap();
    let (mins, maxs) = ps_movement::controller::hull_for(&d.movement, false);
    let feet = level
        .nav
        .nodes
        .iter()
        .map(|n| *n + glam::Vec3::Y * 2.0)
        .find(|p| !level.world.box_in_solid(*p, mins, maxs))
        .unwrap();
    let scenario = serde_json::json!({
        "version": 1, "id": "web.test", "title": "t", "map": "ps_duel_lab", "source": null,
        "player": {"feet": feet.to_array(), "view": [0.0, 0.0], "crouched": false,
                   "loadout": {"health": 100, "armor": 0, "helmet": false, "weapons": [rifle]}},
        "opponents": [], "time_limit_s": 3.0,
        "success": {"kill_all": false, "survive": true, "max_damage_taken": null, "min_hits": null},
        "metrics": [], "difficulty": 0.5
    });
    let s = call(&mut e, Op::ScenarioStart, scenario.to_string().as_bytes());
    assert_eq!(s["tick"], 0);
    let cmds: Vec<_> = (0..64)
        .map(|i| serde_json::json!({"buttons": if i % 16 == 0 { Buttons::ATTACK } else { 0 }, "pitch": 0.0, "yaw": i as f32}))
        .collect();
    let req = serde_json::json!({ "cmds": cmds }).to_string();
    // Weapon deployment first, then shots.
    let mut shots = 0;
    let mut st = serde_json::Value::Null;
    for k in 1..=6 {
        st = call(&mut e, Op::ScenarioStep, req.as_bytes());
        assert_eq!(st["tick"], 64 * k);
        shots += st["shots"].as_array().unwrap().len();
    }
    assert!(shots > 0);
    assert_eq!(st["attempt"]["reason"], "time_up");
    assert_eq!(st["attempt"]["success"], true);
    let r = call(&mut e, Op::ScenarioReplay, b"");
    assert!(r["bytes"].as_u64().unwrap() > 100);
    let _ = PlayerId(0);
}

#[test]
fn recoil_and_sensitivity_come_from_the_game_data() {
    let (mut e, d) = init();
    let w = d
        .catalog
        .weapons
        .iter()
        .find(|w| w.recoil_pattern.len() > 5)
        .unwrap();
    let req = serde_json::json!({ "weapon": w.id, "shots": 10 }).to_string();
    let r = call(&mut e, Op::Recoil, req.as_bytes());
    let pattern = r["pattern"].as_array().unwrap();
    assert_eq!(pattern.len(), 10);
    assert_eq!(pattern[0], serde_json::json!([0.0, 0.0]));
    assert_eq!(
        pattern[3][0].as_f64().unwrap() as f32,
        ps_weapons::recoil_offset(w, 3.0).0
    );
    let s = call(
        &mut e,
        Op::Sensitivity,
        br#"{"sensitivity":2.0,"dpi":800,"fov43":90}"#,
    );
    // 360 / (2 × 0.022) counts at 800 DPI.
    let expected = 360.0 / (2.0 * 0.022) / 800.0 * 2.54;
    assert!((s["cm_per_360"].as_f64().unwrap() - expected).abs() < 0.01);
    assert!(
        e.call(Op::Recoil, br#"{"weapon":"nope","shots":3}"#)
            .is_err()
    );
}

/// Reconstruction speed (run with `--ignored --nocapture`, release build).
#[test]
#[ignore]
fn bench_reconstruction() {
    let (mut e, d) = init();
    let (bytes, _) = record(&d);
    let t = std::time::Instant::now();
    call(&mut e, Op::ReplayLoad, &bytes);
    let a = call(
        &mut e,
        Op::ReplayFrames,
        br#"{"from":0,"to":2560,"every":4}"#,
    );
    let dt = t.elapsed().as_secs_f64();
    println!(
        "2560 ticks (20 s, 6 players) reconstructed with states every 4 ticks in {:.1} ms: {:.0} ticks/s ({:.0}x real time); {} bytes JSON",
        dt * 1e3,
        2560.0 / dt,
        2560.0 / dt / 128.0,
        a.to_string().len()
    );
}

#[test]
fn damage_uses_the_server_rules_in_the_server_order() {
    use ps_weapons::damage::{
        HitGroup, PenetrationInput, apply_armor, distance_falloff, penetrate,
    };
    let (mut e, d) = init();
    let rifle = d.catalog.get(d.catalog.by_name("rifle").unwrap()).clone();
    // No wall, point blank, chest, no armor: weapon damage × chest multiplier.
    let a = call(
        &mut e,
        Op::Damage,
        br#"{"weapon":"rifle","distance":0,"group":"chest"}"#,
    );
    assert_eq!(a["health"], (rifle.damage * rifle.chest_mult) as u32);
    assert_eq!(a["passed"], true);
    // Through wood at range into a helmeted head: the wall comes first (as in
    // Sim::fire), then the hit group and the falloff, then the armor split.
    let wood = d.materials.get(d.materials.id_of("wood").unwrap()).clone();
    let (mut dmg, mut pow) = (rifle.damage, rifle.penetration);
    let ok = penetrate(
        &mut dmg,
        &mut pow,
        PenetrationInput {
            thickness: 6.0,
            modifier: wood.penetration_modifier,
            retention_per_unit: wood.damage_retention_per_unit,
            entry_loss: wood.entry_loss,
        },
    );
    assert!(ok);
    let raw = dmg * HitGroup::Head.multiplier(&rifle) * distance_falloff(&rifle, 900.0);
    let (h, ar) = apply_armor(raw, HitGroup::Head, 100, true, rifle.armor_ratio);
    let a = call(
        &mut e,
        Op::Damage,
        br#"{"weapon":"rifle","material":"wood","thickness":6,"distance":900,"group":"head","armor":100,"helmet":true}"#,
    );
    assert_eq!(a["health"], h);
    assert_eq!(a["armor"], ar);
    assert!((a["raw"].as_f64().unwrap() - raw as f64).abs() < 1e-4);
    // Arms have their own multiplier (the old TypeScript copy had none).
    let a = call(
        &mut e,
        Op::Damage,
        br#"{"weapon":"rifle","distance":0,"group":"arms"}"#,
    );
    assert!((a["multiplier"].as_f64().unwrap() - rifle.arms_mult as f64).abs() < 1e-6);
    // An impenetrable material stops the bullet.
    let a = call(
        &mut e,
        Op::Damage,
        br#"{"weapon":"rifle","material":"clip","thickness":1,"distance":0,"group":"chest"}"#,
    );
    assert_eq!(a["passed"], false);
    assert_eq!(a["health"], 0);
    // Unknown names and negative values are refused.
    assert!(
        e.call(
            Op::Damage,
            br#"{"weapon":"nope","distance":0,"group":"chest"}"#
        )
        .is_err()
    );
    assert!(
        e.call(
            Op::Damage,
            br#"{"weapon":"rifle","distance":-1,"group":"chest"}"#
        )
        .is_err()
    );
    assert!(
        e.call(
            Op::Damage,
            br#"{"weapon":"rifle","distance":0,"group":"toe"}"#
        )
        .is_err()
    );
}
