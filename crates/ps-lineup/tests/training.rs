//! End to end: a lineup found by the engine, reproduced in a training match
//! with the training commands (`Sim::training_teleport`, what `setpos`,
//! `setang` and `setstance` apply), lands exactly where the engine said.

mod common;

use ps_lineup::export::console_commands;
use ps_lineup::throw::{Outcome, simulate_at};
use ps_lineup::{Stance, ThrowMode, ThrowSpec};
use ps_sim::training::Teleport;
use ps_sim::{Controller, GameEvent, Sim};
use ps_sim_core::cmd::{ButtonEvent, Buttons, UserCmd};
use ps_sim_core::{PlayerId, Team, Vec3, ViewAngles};
use ps_weapons::GrenadeKind;

fn cmds(id: PlayerId, buttons: u32, view: ViewAngles, select: u8) -> Vec<Option<UserCmd>> {
    let mut c: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    c[id.0 as usize] = Some(UserCmd {
        buttons_start: Buttons(buttons),
        view_start: view,
        view_end: view,
        weapon_select: select,
        ..Default::default()
    });
    c
}

/// Types the lineup's console block (`setpos`, `setang`, `setstance`),
/// deploys a smoke without moving the mouse, throws; returns the player's
/// feet before the throw, the release tick and the detonation.
fn practise(sim: &mut Sim, id: PlayerId, spec: &ThrowSpec, attack: u32) -> (Vec3, u32, Vec3) {
    let crouched = spec.stance == Stance::Crouched;
    let p = sim.player(id).unwrap();
    let current = Teleport {
        feet: p.mv.origin,
        view: p.view,
        crouched: false,
    };
    let block = console_commands(spec);
    let to = Teleport::parse_block(current, &block).expect("the block parses");
    assert_eq!(to.feet, spec.feet, "{block}");
    assert_eq!(to.view, spec.view, "{block}");
    assert_eq!(to.crouched, crouched);
    sim.training_teleport(id, to).expect("teleport in training");
    let smoke = sim.data.catalog.by_name("smoke").unwrap();
    sim.player_mut(id).unwrap().inv.grenades = vec![smoke];
    let d = if crouched { Buttons::DUCK } else { 0 };
    sim.step(&mut cmds(id, d, spec.view, 4));
    for _ in 0..200 {
        sim.step(&mut cmds(id, d, spec.view, 0));
    }
    for _ in 0..20 {
        sim.step(&mut cmds(id, d | attack, spec.view, 0));
    }
    let feet = sim.player(id).unwrap().mv.origin;
    let release = sim.tick;
    let ev0 = sim.events.len();
    let mut c = cmds(id, d | attack, spec.view, 0);
    c[id.0 as usize].as_mut().unwrap().events = vec![ButtonEvent {
        frac: 0,
        buttons: Buttons(d),
        view: spec.view,
    }];
    sim.step(&mut c);
    for _ in 0..2000 {
        if let Some(pos) = sim.events[ev0..].iter().find_map(|e| match e {
            GameEvent::GrenadeDetonated { pos, .. } => Some(*pos),
            _ => None,
        }) {
            return (feet, release, pos);
        }
        sim.step(&mut cmds(id, d, spec.view, 0));
    }
    panic!("no detonation");
}

fn check(stance: Stance, mode: ThrowMode, attack: u32, view: ViewAngles) {
    let (world, mut sim) = common::world_and_sim(common::yard());
    let id = sim
        .add_player("T", Controller::Human, Some(Team::Attack))
        .unwrap();
    for _ in 0..160 {
        sim.step(&mut (0..64).map(|_| None).collect::<Vec<_>>());
    }
    // A spot away from the spawn, on the floor.
    let feet = world
        .snap_to_floor(Vec3::new(150.371_2, 8.0, -120.917_3), stance, 64.0)
        .unwrap();
    let spec = ThrowSpec {
        kind: GrenadeKind::Smoke,
        feet,
        view,
        stance,
        mode,
        motion: Default::default(),
    };
    let (settled, release, end) = practise(&mut sim, id, &spec, attack);
    assert_eq!(
        settled, spec.feet,
        "the player stays exactly at the setpos position"
    );
    let traj = simulate_at(&world, &spec, release, false);
    assert_eq!(traj.outcome, Outcome::Detonated);
    assert_eq!(traj.end, end, "same detonation point, bit for bit");
}

#[test]
fn teleported_full_throw_lands_where_the_engine_said() {
    check(
        Stance::Standing,
        ThrowMode::Full,
        Buttons::ATTACK,
        ViewAngles::new(20.123_457, 15.987_654),
    );
}

#[test]
fn teleported_crouched_lob_lands_where_the_engine_said() {
    check(
        Stance::Crouched,
        ThrowMode::Lob,
        Buttons::ATTACK2,
        ViewAngles::new(40.000_01, -30.333_334),
    );
}

#[test]
fn teleport_is_refused_where_the_player_does_not_fit() {
    let (_, mut sim) = common::world_and_sim(common::yard());
    let id = sim
        .add_player("T", Controller::Human, Some(Team::Attack))
        .unwrap();
    for _ in 0..160 {
        sim.step(&mut (0..64).map(|_| None).collect::<Vec<_>>());
    }
    let at = |feet| Teleport {
        feet,
        view: ViewAngles::new(0.0, 0.0),
        crouched: false,
    };
    // Inside the crate (560..640, 0..64, -340..-260).
    let e = sim
        .training_teleport(id, at(Vec3::new(600.0, 10.0, -300.0)))
        .unwrap_err();
    assert!(e.contains("mur"), "{e}");
    let e = sim
        .training_teleport(id, at(Vec3::new(0.0, 10.0, 5000.0)))
        .unwrap_err();
    assert!(e.contains("hors"), "{e}");
    let e = sim
        .training_teleport(id, at(Vec3::new(f32::NAN, 10.0, 0.0)))
        .unwrap_err();
    assert!(e.contains("finies"), "{e}");
    let bot = sim
        .add_player("B", Controller::Bot, Some(Team::Defense))
        .unwrap();
    for _ in 0..8 {
        sim.step(&mut (0..64).map(|_| None).collect::<Vec<_>>());
    }
    let e = sim
        .training_teleport(bot, at(Vec3::new(100.0, 1.0, 100.0)))
        .unwrap_err();
    assert!(e.contains("humain"), "{e}");
}
