//! The lineup engine must give exactly what the server gives: a real `Sim`
//! match, a player pressing and releasing the attack buttons, compared bit for
//! bit with `ps_lineup::throw::simulate_at`.

mod common;

use ps_lineup::throw::{Outcome, simulate_at};
use ps_lineup::{Stance, ThrowMode, ThrowSpec};
use ps_sim::{Controller, GameEvent, Sim};
use ps_sim_core::cmd::{ButtonEvent, Buttons, UserCmd};
use ps_sim_core::{PlayerId, Team, Vec3, ViewAngles};
use ps_weapons::GrenadeKind;

fn none() -> Vec<Option<UserCmd>> {
    (0..64).map(|_| None).collect()
}

fn hold(sim: &mut Sim, id: PlayerId, buttons: u32, view: ViewAngles, select: u8) {
    let mut cmds = none();
    cmds[id.0 as usize] = Some(UserCmd {
        buttons_start: Buttons(buttons),
        view_start: view,
        view_end: view,
        weapon_select: select,
        ..Default::default()
    });
    sim.step(&mut cmds);
}

/// Throws a smoke natively. Returns the feet, the release tick, the grenade
/// position after every tick and the detonation point.
fn native_throw(
    feet: Vec3,
    view: ViewAngles,
    attack: u32,
    duck: bool,
) -> (ps_lineup::LineupWorld, Vec3, u32, Vec<Vec3>, Option<Vec3>) {
    let (world, mut sim) = common::world_and_sim(common::yard());
    let id = sim
        .add_player("T", Controller::Human, Some(Team::Attack))
        .unwrap();
    for _ in 0..160 {
        sim.step(&mut none());
    }
    let smoke = sim.data.catalog.by_name("smoke").expect("smoke in catalog");
    {
        let p = sim.player_mut(id).unwrap();
        p.mv.origin = feet;
        p.mv.velocity = Vec3::ZERO;
        p.inv.grenades = vec![smoke];
        p.view = view;
    }
    let d = if duck { Buttons::DUCK } else { 0 };
    hold(&mut sim, id, d, view, 4);
    // Settle on the floor, finish crouching, finish deploying.
    for _ in 0..200 {
        hold(&mut sim, id, d, view, 0);
    }
    hold(&mut sim, id, d | attack, view, 0);
    for _ in 0..20 {
        hold(&mut sim, id, d | attack, view, 0);
    }
    let p = sim.player(id).unwrap();
    assert!(
        p.mv.on_ground && p.mv.velocity.length() < 1e-3,
        "player at rest"
    );
    assert_eq!(p.mv.duck_amount, if duck { 1.0 } else { 0.0 });
    let settled = p.mv.origin;
    let release = sim.tick;
    let ev0 = sim.events.len();
    // Release encoded as a client does: the tick starts with the buttons still
    // held and a transition at frac 0. (Changing `buttons_start` instead loses
    // the previous buttons in `UserCmd::segments`, and every throw becomes a
    // full throw: see docs/lineup-engine.md, known issues.)
    let mut cmds = none();
    cmds[id.0 as usize] = Some(UserCmd {
        buttons_start: Buttons(d | attack),
        view_start: view,
        view_end: view,
        events: vec![ButtonEvent {
            frac: 0,
            buttons: Buttons(d),
            view,
        }],
        ..Default::default()
    });
    sim.step(&mut cmds);
    let mut path = Vec::new();
    let mut end = None;
    for _ in 0..2000 {
        if let Some(g) = sim.grenades.first() {
            path.push(g.pos);
        }
        if let Some(pos) = sim.events[ev0..].iter().find_map(|e| match e {
            GameEvent::GrenadeDetonated { pos, .. } => Some(*pos),
            _ => None,
        }) {
            end = Some(pos);
            break;
        }
        hold(&mut sim, id, d, view, 0);
    }
    (world, settled, release, path, end)
}

fn check(view: ViewAngles, attack: u32, mode: ThrowMode, duck: bool) {
    let (world, feet, release, path, end) =
        native_throw(Vec3::new(0.0, 0.5, 0.0), view, attack, duck);
    let end = end.expect("native smoke detonated");
    let spec = ThrowSpec {
        kind: GrenadeKind::Smoke,
        feet,
        view,
        stance: if duck {
            Stance::Crouched
        } else {
            Stance::Standing
        },
        mode,
    };
    let traj = simulate_at(&world, &spec, release, true);
    assert_eq!(traj.outcome, Outcome::Detonated);
    // Bit-identical: same functions, same inputs, same clock.
    assert_eq!(traj.end, end, "detonation point");
    // traj.points[0] is the release point; then one point per tick.
    assert_eq!(
        &traj.points[1..=path.len()],
        &path[..],
        "per-tick positions"
    );
    assert!(!traj.bounces.is_empty(), "the scene makes the smoke bounce");
}

#[test]
fn full_throw_matches_native_simulation() {
    // Towards the wall at z = -900, slightly up: bounces off it, then the floor.
    check(
        ViewAngles::new(15.0, 0.0),
        Buttons::ATTACK,
        ThrowMode::Full,
        false,
    );
}

#[test]
fn lob_and_mid_throws_match_native_simulation() {
    check(
        ViewAngles::new(30.0, 10.0),
        Buttons::ATTACK2,
        ThrowMode::Lob,
        false,
    );
    check(
        ViewAngles::new(5.0, -20.0),
        Buttons::ATTACK | Buttons::ATTACK2,
        ThrowMode::Mid,
        false,
    );
}

#[test]
fn crouched_throw_matches_native_simulation() {
    check(
        ViewAngles::new(20.0, 5.0),
        Buttons::ATTACK,
        ThrowMode::Full,
        true,
    );
}
