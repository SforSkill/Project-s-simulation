//! The command line on real content: a recorded training session with two
//! throws (still, then jumping) is imported back exactly.

use std::process::Command;
use std::sync::Arc;

use ps_sim::training::TrainingOp;
use ps_sim::{GameData, GameEvent, Level, Sim, SimConfig};
use ps_sim_core::cmd::{ButtonEvent, Buttons, UserCmd};
use ps_sim_core::{PlayerId, Team, Vec3};
use ps_sim_net::record::{Recorder, ReplayHeader, SimInput, apply};
use serde_json::Value;

fn bin(sub: &str) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ps-lineup"));
    c.arg(sub)
        .arg("--content")
        .arg(ps_sim_core::config::find_data_dir());
    c
}

fn run(c: &mut Command) -> Value {
    let o = c.output().expect("ps-lineup");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).expect("JSON")
}

struct Session {
    sim: Sim,
    rec: Recorder<Vec<u8>>,
    id: PlayerId,
}

impl Session {
    fn step(&mut self, buttons: u32, select: u8, release: Option<u32>) -> Vec<GameEvent> {
        let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
        let view = self.sim.player(self.id).unwrap().view;
        cmds[self.id.0 as usize] = Some(UserCmd {
            buttons_start: Buttons(buttons),
            view_start: view,
            view_end: view,
            weapon_select: select,
            events: release
                .map(|b| {
                    vec![ButtonEvent {
                        frac: 0,
                        buttons: Buttons(b),
                        view,
                    }]
                })
                .unwrap_or_default(),
            ..Default::default()
        });
        self.rec.step_sim(&self.sim, &cmds).unwrap();
        self.sim.step(&mut cmds);
        self.sim.drain().0
    }

    fn input(&mut self, i: SimInput) {
        apply(&mut self.sim, &i).unwrap();
        self.rec.input(self.sim.tick, i);
    }

    /// Takes a smoke out, pulls the pin, runs `jump_ticks` ticks of jump
    /// (0: still), releases, and returns the detonation point.
    fn throw(&mut self, jump_ticks: u32) -> Vec3 {
        self.input(SimInput::Training {
            slot: 0,
            op: TrainingOp::Give("smoke".into()),
        });
        self.step(0, 4, None);
        for _ in 0..200 {
            self.step(0, 0, None);
        }
        for _ in 0..21 {
            self.step(Buttons::ATTACK, 0, None);
        }
        for _ in 0..jump_ticks {
            self.step(Buttons::ATTACK | Buttons::JUMP, 0, None);
        }
        let keep = if jump_ticks > 0 { Buttons::JUMP } else { 0 };
        self.step(keep | Buttons::ATTACK, 0, Some(keep));
        for _ in 0..4000 {
            for e in self.step(0, 0, None) {
                if let GameEvent::GrenadeDetonated { pos, .. } = e {
                    // Let the player land before the next throw.
                    for _ in 0..128 {
                        self.step(0, 0, None);
                    }
                    return pos;
                }
            }
        }
        panic!("no detonation");
    }
}

#[test]
fn replay_throws_are_imported_exactly() {
    let d = Arc::new(GameData::load(&ps_sim_core::config::find_data_dir()).unwrap());
    let level =
        Arc::new(Level::build(d.maps["ps_citadel"].clone(), &d.materials, &d.movement).unwrap());
    let rules = d.rules_profile("training").unwrap();
    let header = ReplayHeader {
        game_version: "test".into(),
        map: "ps_citadel".into(),
        profile: "training".into(),
        rules: rules.clone(),
        sim: SimConfig::default(),
        seed: 7,
        data_fingerprint: d.fingerprint(),
        started_unix: 0,
    };
    let sim = Sim::new(d.clone(), level, rules, SimConfig::default(), 7).unwrap();
    let rec = Recorder::new(Vec::new(), &header).unwrap();
    let mut s = Session {
        sim,
        rec,
        id: PlayerId(0),
    };
    s.input(SimInput::Join {
        slot: 0,
        name: "T".into(),
        bot: false,
        team: Some(Team::Attack),
    });
    for _ in 0..160 {
        s.step(0, 0, None);
    }
    let still = s.throw(0);
    let jump = s.throw(14);
    s.rec.finish(s.sim.tick).unwrap();
    s.rec.flush().unwrap();
    let bytes = s.rec.into_inner();
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli_throws.psr");
    std::fs::write(&path, &bytes).unwrap();

    let v = run(bin("replay").arg("--replay").arg(&path));
    let throws = v["throws"].as_array().unwrap();
    assert_eq!(throws.len(), 2, "{v}");
    for (t, real) in throws.iter().zip([still, jump]) {
        assert!(t["import_error"].as_f64().unwrap() < 1e-3, "{t}");
        let end: Vec3 = serde_json::from_value(t["end"].clone()).unwrap();
        assert!(end.distance(real) < 1e-3, "{end} vs {real}");
    }
    assert_eq!(throws[0]["spec"]["motion"]["type"], "still");
    assert_eq!(throws[1]["spec"]["motion"]["type"], "release");
    assert_eq!(v["search_mode"]["type"], "positions");
}

#[test]
fn unknown_command_and_bad_request_fail_cleanly() {
    let o = bin("nope").output().unwrap();
    assert!(!o.status.success());
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let req = dir.join("bad_req.json");
    std::fs::write(&req, r#"{"kind":"smoke"}"#).unwrap();
    let o = bin("search")
        .args(["--map", "ps_citadel", "--request"])
        .arg(&req)
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("target"));
}

#[test]
fn search_then_video_plan_and_check() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let req = dir.join("req.json");
    std::fs::write(
        &req,
        r#"{"kind":"smoke","target":{"type":"point","pos":[0.0,0.03125,0.0],"radius":160.0},
            "mode":{"type":"inverse","max_distance":1500.0},"budget":40000,
            "max_positions":24,"robustness_trials":32,"max_solutions":2}"#,
    )
    .unwrap();
    let v = run(bin("search")
        .args(["--map", "ps_citadel", "--records", "--request"])
        .arg(&req));
    let recs = v["records"].as_array().unwrap();
    assert!(!recs.is_empty(), "{v}");
    let rec = dir.join("rec.json");
    std::fs::write(&rec, recs[0].to_string()).unwrap();
    let p = run(bin("video-plan")
        .args(["--cut", "short", "--record"])
        .arg(&rec));
    assert!(p["frames"].as_array().unwrap().len() > 30);
    let c = run(bin("video-check").args(["--record"]).arg(&rec));
    assert_eq!(c["ok"], true, "{c}");
    // The native game's own detonation is reported, and it is the record's.
    assert_eq!(c["native_end"], c["lineup_end"], "{c}");
    assert!(c["native_end"].is_array(), "{c}");
}
