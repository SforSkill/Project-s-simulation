//! Training scenarios run by the real simulation: validation, a successful
//! and a failed attempt, scripted and bot opponents, replay of the attempt.

use ps_sim::GameData;
use ps_sim::bots::aim::angles_to;
use ps_sim::training::Loadout;
use ps_sim_core::cmd::{Buttons, UserCmd};
use ps_sim_core::{PlayerId, Vec3};
use ps_sim_net::record::{OriginKind, deep_state_hash, play, read_replay};
use ps_sim_net::scenario::{
    Actor, Control, Opponent, PLAYER_SLOT, Run, Scenario, Success, VERSION, run,
};
use std::sync::Arc;

fn data() -> Arc<GameData> {
    Arc::new(GameData::load(&ps_sim_core::config::find_data_dir()).expect("game data"))
}

fn rifle(d: &GameData) -> String {
    d.catalog
        .weapons
        .iter()
        .find(|w| w.slot == ps_weapons::Slot::Primary && w.kind != ps_weapons::WeaponKind::Grenade)
        .map(|w| w.id.clone())
        .expect("a primary weapon")
}

/// Two free nodes of the map's navigation graph, `gap` units apart along X
/// with a clear line between them.
fn spots(d: &Arc<GameData>, map: &str) -> (Vec3, Vec3) {
    let level = ps_sim::Level::build(d.maps[map].clone(), &d.materials, &d.movement).unwrap();
    let (mins, maxs) = ps_movement::controller::hull_for(&d.movement, false);
    let free = |p: Vec3| !level.world.box_in_solid(p, mins, maxs);
    for n in &level.nav.nodes {
        let a = *n + Vec3::Y * 2.0;
        let b = a + Vec3::new(400.0, 0.0, 0.0);
        let clear = (1..10).all(|k| free(a + Vec3::new(40.0 * k as f32, 0.0, 0.0)));
        if free(a) && free(b) && clear {
            return (a, b);
        }
    }
    panic!("no clear lane on {map}");
}

fn scenario(d: &Arc<GameData>, control: Control) -> Scenario {
    let map = "ps_citadel";
    let (a, b) = spots(d, map);
    let loadout = Loadout {
        health: 100,
        armor: 0,
        helmet: false,
        weapons: vec![rifle(d)],
    };
    Scenario {
        version: VERSION,
        id: "test.lane".into(),
        title: "Couloir".into(),
        map: map.into(),
        source: None,
        player: Actor {
            feet: a.to_array(),
            view: [0.0, -90.0],
            crouched: false,
            loadout: loadout.clone(),
        },
        opponents: vec![Opponent {
            actor: Actor {
                feet: b.to_array(),
                view: [0.0, 90.0],
                crouched: false,
                loadout,
            },
            control,
            delay_s: 0.0,
        }],
        time_limit_s: 6.0,
        success: Success {
            kill_all: true,
            survive: true,
            max_damage_taken: None,
            min_hits: Some(1),
        },
        metrics: vec!["aim.time_to_kill".into()],
        difficulty: 0.3,
    }
}

/// Aims at the opponent's chest and taps every 12 ticks.
fn shooter(sim: &ps_sim::Sim, t: u32) -> Option<UserCmd> {
    let me = sim.player(PlayerId(PLAYER_SLOT))?;
    let foe = sim.player(PlayerId(1))?;
    let eye = me.mv.origin + Vec3::Y * 64.0;
    let view = angles_to(eye, foe.mv.origin + Vec3::Y * 48.0);
    Some(UserCmd {
        buttons_start: Buttons(if t.is_multiple_of(12) {
            Buttons::ATTACK
        } else {
            0
        }),
        view_start: view,
        view_end: view,
        ..Default::default()
    })
}

#[test]
fn validation_rejects_bad_scenarios() {
    let d = data();
    let s = scenario(&d, Control::Still);
    s.validate(&d).unwrap();
    let mut bad = s.clone();
    bad.map = "nope".into();
    assert!(bad.validate(&d).is_err());
    let mut bad = s.clone();
    bad.player.loadout.weapons = vec!["laser".into()];
    assert!(bad.validate(&d).is_err());
    let mut bad = s.clone();
    bad.player.feet = [1e9, 0.0, 0.0];
    assert!(bad.validate(&d).is_err());
    let mut bad = s;
    bad.time_limit_s = 0.0;
    assert!(bad.validate(&d).is_err());
}

#[test]
fn a_still_target_is_killed_and_the_attempt_replays() {
    let d = data();
    let s = scenario(&d, Control::Still);
    let mut r = Run::start(d.clone(), s, "test").unwrap();
    let attempt = loop {
        let live = shooter(&r.sim, r.tick());
        if let Some(a) = r.step(live).unwrap() {
            break a.clone();
        }
    };
    assert!(attempt.success, "{attempt:?}");
    assert_eq!(attempt.reason, "all_killed");
    assert_eq!(attempt.kills, 1);
    assert!(attempt.hits >= 1 && attempt.time_to_first_kill_s.is_some());
    let end = deep_state_hash(&r.sim);
    let bytes = r.replay();
    let rd = read_replay(&bytes).unwrap();
    assert_eq!(rd.origin.unwrap().kind, OriginKind::Scenario);
    let mut last = 0;
    let summary = play(d, &bytes[..], |sim| last = deep_state_hash(sim)).unwrap();
    assert_eq!(summary.first_state_mismatch, None);
    assert!(summary.state_checks > 0);
    assert_eq!(last, end);
}

#[test]
fn doing_nothing_fails_on_time() {
    let d = data();
    let (a, _) = run(d.clone(), scenario(&d, Control::Still), |_, _| None).unwrap();
    assert!(!a.success);
    assert_eq!(a.reason, "time_up");
    assert_eq!(a.ticks, 6 * 128);
}

#[test]
fn scripted_and_bot_opponents_are_deterministic() {
    let d = data();
    let step = UserCmd {
        buttons_start: Buttons(Buttons::BACK),
        ..Default::default()
    };
    let scripted = scenario(
        &d,
        Control::Scripted {
            cmds: vec![step; 64],
        },
    );
    let (a1, r1) = run(d.clone(), scripted.clone(), shooter).unwrap();
    let (a2, r2) = run(d.clone(), scripted, shooter).unwrap();
    assert_eq!((a1, r1), (a2, r2));
    let bot = scenario(&d, Control::Bot { tuning: None });
    let (b1, _) = run(d.clone(), bot.clone(), |_, _| None).unwrap();
    let (b2, _) = run(d, bot, |_, _| None).unwrap();
    assert_eq!(b1, b2);
}
