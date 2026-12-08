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
