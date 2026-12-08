//! Training commands go through the replay inputs: refused outside training,
//! reproduced exactly by a replay.

use ps_sim::training::Teleport;
use ps_sim::{GameData, Level, Sim, SimConfig};
use ps_sim_core::cmd::UserCmd;
use ps_sim_core::{PlayerId, Vec3, ViewAngles};
use ps_sim_net::record::{Recorder, ReplayHeader, SimInput, apply, play, state_hash};
use std::sync::Arc;

fn data() -> Arc<GameData> {
    Arc::new(GameData::load(&ps_sim_core::config::find_data_dir()).expect("game data"))
}

fn sim(d: &Arc<GameData>, profile: &str) -> (Sim, ReplayHeader) {
    let level =
        Arc::new(Level::build(d.maps["ps_citadel"].clone(), &d.materials, &d.movement).unwrap());
    let rules = d.rules_profile(profile).unwrap();
    let header = ReplayHeader {
        game_version: "test".into(),
        map: "ps_citadel".into(),
        profile: profile.into(),
        rules: rules.clone(),
        sim: SimConfig::default(),
        seed: 3,
        data_fingerprint: d.fingerprint(),
        started_unix: 0,
    };
    (
        Sim::new(d.clone(), level, rules, SimConfig::default(), 3).unwrap(),
        header,
    )
}

fn join(sim: &mut Sim) -> SimInput {
    let i = SimInput::Join {
        slot: 0,
        name: "Joueur".into(),
        bot: false,
        team: Some(ps_sim_core::Team::Attack),
    };
    apply(sim, &i).unwrap();
    i
}

/// Whether a standing or crouched player fits at `feet`.
fn fits(sim: &Sim, feet: Vec3, crouched: bool) -> bool {
    let (mins, maxs) = ps_movement::controller::hull_for(&sim.data.movement, crouched);
    !sim.level.world.box_in_solid(feet, mins, maxs)
}

/// A free spot of the map, whatever its geometry: a navigation node
/// (walkable, flood filled from the spawns) slightly above the floor, where
/// the player also fits 20 and 40 units further along X.
fn spot(sim: &Sim) -> Vec3 {
    let nodes = &sim.level.nav.nodes;
    (0..nodes.len())
        .map(|i| nodes[(i + nodes.len() / 2) % nodes.len()] + Vec3::Y * 2.0)
        .find(|&p| {
            fits(sim, p, false)
                && fits(sim, p + Vec3::new(20.0, 0.0, 0.0), false)
                && fits(sim, p + Vec3::new(40.0, 0.0, 0.0), true)
        })
        .expect("a free spot on the map")
}

#[test]
fn teleport_is_refused_outside_training() {
    let d = data();
    let (mut s, _) = sim(&d, "competitive");
    join(&mut s);
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    for _ in 0..64 {
        s.step(&mut cmds);
    }
    let to = Teleport {
        feet: spot(&s),
        view: ViewAngles::new(10.0, 20.0),
        crouched: false,
    };
    let e = apply(&mut s, &SimInput::Teleport { slot: 0, to }).unwrap_err();
    assert!(e.contains("entraînement"), "{e}");
}

#[test]
fn replay_reproduces_teleports() {
    let d = data();
    let (mut s, header) = sim(&d, "training");
    let mut rec = Recorder::new(Vec::new(), &header).unwrap();
    let j = join(&mut s);
    rec.input(s.tick, j);
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    let target = spot(&s);
    for i in 0..600u32 {
        if i == 200 || i == 400 {
            let to = Teleport {
                feet: target + Vec3::new(i as f32 * 0.1, 0.0, 0.0),
                view: ViewAngles::new(12.5, -40.0 + i as f32 * 0.01),
                crouched: i == 400,
            };
            let input = SimInput::Teleport { slot: 0, to };
            apply(&mut s, &input).unwrap();
            rec.input(s.tick, input);
        }
        rec.step(s.tick, &cmds).unwrap();
        s.step(&mut cmds);
        s.drain();
        if i == 201 {
            let p = s.player(PlayerId(0)).unwrap();
            assert!(p.mv.origin.distance(target + Vec3::new(20.0, 0.0, 0.0)) < 3.0);
            assert_eq!(p.view, ViewAngles::new(12.5, -38.0));
        }
    }
    assert_eq!(s.player(PlayerId(0)).unwrap().mv.duck_amount, 1.0);
    let expected = state_hash(&s);
    rec.finish(s.tick).unwrap();
    rec.flush().unwrap();
    let summary = play(d, &rec.into_inner()[..], |_| {}).unwrap();
    assert_eq!(summary.final_hash, expected);
}

#[test]
fn placement_reads_back_the_teleport() {
    let d = data();
    let (mut s, _) = sim(&d, "training");
    join(&mut s);
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    for _ in 0..64 {
        s.step(&mut cmds);
    }
    let to = Teleport {
        feet: spot(&s),
        view: ViewAngles::new(10.0, 20.0),
        crouched: true,
    };
    apply(&mut s, &SimInput::Teleport { slot: 0, to }).unwrap();
    assert_eq!(s.training_placement(PlayerId(0)), Some(to));
    assert_eq!(s.training_placement(PlayerId(9)), None);
}

#[test]
fn loadout_is_training_only_and_replayed() {
    use ps_sim::training::Loadout;
    let d = data();
    let names: Vec<String> = d
        .catalog
        .weapons
        .iter()
        .filter(|w| {
            !matches!(
                w.kind,
                ps_weapons::WeaponKind::Knife | ps_weapons::WeaponKind::Bomb
            )
        })
        .map(|w| w.id.clone())
        .take(2)
        .collect();
    let l = Loadout {
        health: 37,
        armor: 50,
        helmet: true,
        weapons: names,
    };
    let (mut c, _) = sim(&d, "competitive");
    join(&mut c);
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    for _ in 0..64 {
        c.step(&mut cmds);
    }
    assert!(c.training_loadout(PlayerId(0), &l).is_err());
    let (mut s, header) = sim(&d, "training");
    let mut rec = Recorder::new(Vec::new(), &header).unwrap();
    let j = join(&mut s);
    rec.input(s.tick, j);
    for _ in 0..64 {
        rec.step(s.tick, &cmds).unwrap();
        s.step(&mut cmds);
    }
    let i = SimInput::Loadout {
        slot: 0,
        loadout: l.clone(),
    };
    apply(&mut s, &i).unwrap();
    rec.input(s.tick, i);
    let p = s.player(PlayerId(0)).unwrap();
    assert_eq!((p.health, p.armor, p.helmet), (37, 50, true));
    assert!(p.inv.primary.is_some() || p.inv.secondary.is_some() || !p.inv.grenades.is_empty());
    for _ in 0..32 {
        rec.step(s.tick, &cmds).unwrap();
        s.step(&mut cmds);
    }
    rec.finish(s.tick).unwrap();
    let bytes = rec.into_inner();
    let summary = play(d, &bytes[..], |_| {}).unwrap();
    assert_eq!(summary.final_hash, state_hash(&s));
    // Out-of-range values are refused.
    let bad = Loadout { health: 0, ..l };
    assert!(s.training_loadout(PlayerId(0), &bad).is_err());
}

fn running(profile: &str) -> (Arc<GameData>, Sim, ReplayHeader, Vec<(u32, SimInput)>) {
    let d = data();
    let (mut s, h) = sim(&d, profile);
    let j = join(&mut s);
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    for _ in 0..64 {
        s.step(&mut cmds);
    }
    (d, s, h, vec![(0, j)])
}

#[test]
fn training_ops_are_refused_outside_training() {
    use ps_sim::training::TrainingOp;
    let (_, mut s, _, _) = running("competitive");
    for op in [
        TrainingOp::SetVelocity(Vec3::new(0.0, 200.0, 0.0)),
        TrainingOp::Give("smoke".into()),
        TrainingOp::ResetRound,
    ] {
        let e = apply(&mut s, &SimInput::Training { slot: 0, op }).unwrap_err();
        assert!(e.contains("entraînement"), "{e}");
    }
}

#[test]
fn training_ops_apply_and_replay_exactly() {
    use ps_sim::training::{TrainingCmd, TrainingOp};
    let (d, mut s, _, mut log) = running("training");
    let id = PlayerId(0);
    let here = spot(&s);
    let inputs = [
        SimInput::Teleport {
            slot: 0,
            to: Teleport {
                feet: here,
                view: ViewAngles::new(0.0, 0.0),
                crouched: false,
            },
        },
        SimInput::Training {
            slot: 0,
            op: TrainingOp::Give("smoke".into()),
        },
        SimInput::Training {
            slot: 0,
            op: TrainingOp::Give("flash".into()),
        },
        SimInput::Training {
            slot: 0,
            op: TrainingOp::SetVelocity(Vec3::new(120.0, 250.0, 0.0)),
        },
    ];
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    for i in inputs {
        apply(&mut s, &i).unwrap();
        log.push((s.tick, i));
    }
    let p = s.player(id).unwrap();
    assert_eq!(p.mv.velocity, Vec3::new(120.0, 250.0, 0.0));
    assert!(!p.mv.on_ground);
    let cat = &s.data.catalog;
    let ids: Vec<&str> = p
        .inv
        .grenades
        .iter()
        .map(|w| cat.get(*w).id.as_str())
        .collect();
    assert!(ids.contains(&"smoke") && ids.contains(&"flash"), "{ids:?}");
    // Out of range and unknown items are refused.
    assert!(
        s.training_op(id, &TrainingOp::SetVelocity(Vec3::new(1.0e6, 0.0, 0.0)))
            .is_err()
    );
    assert!(
        s.training_op(id, &TrainingOp::Give("knife".into()))
            .is_err()
    );
    assert!(s.training_op(id, &TrainingOp::Give("nope".into())).is_err());
    // Reports read the state without changing it.
    let state = s
        .training_report(id, &TrainingCmd::GetState)
        .expect("getstate");
    assert!(state.contains("setvelocity 120 250 0"), "{state}");
    assert!(state.contains("smoke") && state.contains("flash"));
    let exact = s.training_report(id, &TrainingCmd::GetPosExact).unwrap();
    assert!(exact.contains("0x") && exact.contains("caméra"), "{exact}");
    assert!(s.training_report(id, &TrainingCmd::SetPos(here)).is_none());
    for _ in 0..30 {
        s.step(&mut cmds);
    }
    apply(
        &mut s,
        &SimInput::Training {
            slot: 0,
            op: TrainingOp::ResetRound,
        },
    )
    .unwrap();
    log.push((
        s.tick,
        SimInput::Training {
            slot: 0,
            op: TrainingOp::ResetRound,
        },
    ));
    assert!(s.grenades.is_empty() && s.smokes.is_empty());
    let end = state_hash(&s);
    // Replaying the log on a fresh sim reaches the same state.
    let (mut r, _) = sim(&d, "training");
    let mut li = 0;
    let target_tick = s.tick;
    while r.tick < target_tick {
        while li < log.len() && log[li].0 <= r.tick {
            apply(&mut r, &log[li].1).unwrap();
            li += 1;
        }
        if r.tick >= target_tick {
            break;
        }
        r.step(&mut cmds);
    }
    while li < log.len() {
        apply(&mut r, &log[li].1).unwrap();
        li += 1;
    }
    assert_eq!(state_hash(&r), end);
}

#[test]
fn lookat_and_getlookat_use_the_engine_eye() {
    use ps_sim::training::TrainingCmd;
    let (_, mut s, _, _) = running("training");
    let id = PlayerId(0);
    let here = spot(&s);
    apply(
        &mut s,
        &SimInput::Teleport {
            slot: 0,
            to: Teleport {
                feet: here,
                view: ViewAngles::new(0.0, 0.0),
                crouched: true,
            },
        },
    )
    .unwrap();
    let mv = s.data.movement.clone();
    let cur = s.training_placement(id).unwrap();
    // A point straight ahead along +X at eye height: yaw −90 (yaw 0 = −Z,
    // positive yaw turns left), pitch 0, from the crouched eye.
    let eye = here + Vec3::Y * mv.duck_eye_height;
    assert_eq!(cur.eye(&mv), eye);
    let t = cur.look_at(eye + Vec3::new(100.0, 0.0, 0.0), &mv).unwrap();
    assert!(
        (t.view.yaw + 90.0).abs() < 1e-3 && t.view.pitch.abs() < 1e-4,
        "{t:?}"
    );
    // 45° up.
    let t = cur
        .look_at(eye + Vec3::new(0.0, 100.0, -100.0), &mv)
        .unwrap();
    assert!(
        (t.view.pitch - 45.0).abs() < 1e-3 && t.view.yaw.abs() < 1e-3,
        "{t:?}"
    );
    assert!(cur.look_at(eye, &mv).is_err());
    // getlookat answers a lookat that points the same way.
    apply(&mut s, &SimInput::Teleport { slot: 0, to: t }).unwrap();
    let ans = s.training_report(id, &TrainingCmd::GetLookAt).unwrap();
    if let Ok(TrainingCmd::LookAt(p)) = TrainingCmd::parse(ans.trim()) {
        let back = s.training_placement(id).unwrap().look_at(p, &mv).unwrap();
        assert!((back.view.pitch - t.view.pitch).abs() < 0.01, "{ans}");
        assert!(
            ps_sim_core::math::wrap_degrees(back.view.yaw - t.view.yaw).abs() < 0.01,
            "{ans}"
        );
    } else {
        assert!(ans.contains("ciel"), "{ans}");
    }
}
