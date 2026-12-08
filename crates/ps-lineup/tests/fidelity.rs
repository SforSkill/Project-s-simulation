//! The lineup engine must give exactly what the server gives: a real `Sim`
//! match, a player pressing and releasing the attack buttons, compared bit for
//! bit with `ps_lineup::throw::simulate_at`.

mod common;

use ps_lineup::throw::{Outcome, simulate_at};
use ps_lineup::{Motion, Stance, ThrowMode, ThrowSpec};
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
        motion: Default::default(),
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

/// Throws natively after a scripted motion: settles at rest with the attack
/// held, then one command per tick with `script(k)` buttons, then the release
/// at the start of the next tick. Returns the world, the settled feet, the
/// tick the motion starts, the per-tick grenade positions and the end point.
fn native_motion_throw(
    grenade: &str,
    feet: Vec3,
    view: ViewAngles,
    attack: u32,
    duck: bool,
    script: &dyn Fn(u32) -> u32,
    ticks: u32,
) -> (ps_lineup::LineupWorld, Vec3, u32, Vec<Vec3>, Option<Vec3>) {
    let (world, mut sim) = common::world_and_sim(common::yard());
    let id = sim
        .add_player("T", Controller::Human, Some(Team::Attack))
        .unwrap();
    for _ in 0..160 {
        sim.step(&mut none());
    }
    let g = sim
        .data
        .catalog
        .by_name(grenade)
        .expect("grenade in catalog");
    {
        let p = sim.player_mut(id).unwrap();
        p.mv.origin = feet;
        p.mv.velocity = Vec3::ZERO;
        p.inv.grenades = vec![g];
        p.view = view;
    }
    let d = if duck { Buttons::DUCK } else { 0 };
    hold(&mut sim, id, d, view, 4);
    for _ in 0..200 {
        hold(&mut sim, id, d, view, 0);
    }
    for _ in 0..21 {
        hold(&mut sim, id, d | attack, view, 0);
    }
    let settled = sim.player(id).unwrap().mv.origin;
    let start = sim.tick;
    for k in 0..ticks {
        hold(&mut sim, id, d | attack | script(k), view, 0);
    }
    let ev0 = sim.events.len();
    let keep = d | script(ticks);
    let mut cmds = none();
    cmds[id.0 as usize] = Some(UserCmd {
        buttons_start: Buttons(keep | attack),
        view_start: view,
        view_end: view,
        events: vec![ButtonEvent {
            frac: 0,
            buttons: Buttons(keep),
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
        if sim.grenades.is_empty() && !path.is_empty() {
            break;
        }
        hold(&mut sim, id, keep, view, 0);
    }
    (world, settled, start, path, end)
}

fn check_motion(grenade: &str, kind: GrenadeKind, motion: Motion, duck: bool) {
    use ps_lineup::throw::MoveKeys;
    let view = ViewAngles::new(12.0, 8.0);
    let (keys, run, jump_at, ticks) = match motion {
        Motion::Run { keys, ticks, .. } => (keys, ticks, None, ticks),
        Motion::Jump { release_tick } => (MoveKeys::default(), 0, Some(0), release_tick),
        Motion::RunJump {
            keys,
            run_ticks,
            release_tick,
        } => (
            keys,
            run_ticks + release_tick,
            Some(run_ticks),
            run_ticks + release_tick,
        ),
        _ => unreachable!(),
    };
    let walk = matches!(motion, Motion::Run { walk: true, .. });
    let script = move |k: u32| {
        let mut b = 0;
        if k < run {
            b |= keys.buttons();
            if walk {
                b |= Buttons::WALK;
            }
        }
        if jump_at.is_some_and(|j| k >= j) {
            b |= Buttons::JUMP;
        }
        b
    };
    let (world, feet, start, path, end) = native_motion_throw(
        grenade,
        Vec3::new(0.0, 0.5, 0.0),
        view,
        Buttons::ATTACK,
        duck,
        &script,
        ticks,
    );
    let spec = ThrowSpec {
        kind,
        feet,
        view,
        stance: if duck {
            Stance::Crouched
        } else {
            Stance::Standing
        },
        mode: ThrowMode::Full,
        motion,
    };
    let traj = simulate_at(&world, &spec, start, true);
    assert_eq!(traj.release_tick, ticks);
    assert_eq!(traj.thrower.len(), ticks as usize);
    // The motion really happened: the thrower moved or left the ground.
    let last = *traj.thrower.last().expect("motion path");
    if motion.moves() {
        assert!(
            last.distance(feet) > 4.0,
            "{motion:?}: moved {last} from {feet}"
        );
    }
    if motion.jumps() && ticks - run.min(ticks) >= 2
        || matches!(motion, Motion::Jump { release_tick } if release_tick >= 2)
    {
        assert!(last.y > feet.y + 1.0, "{motion:?}: airborne at release");
    }
    assert_eq!(
        &traj.points[1..=path.len()],
        &path[..],
        "{grenade} {motion:?}: per-tick positions"
    );
    if let Some(end) = end {
        assert_eq!(traj.end, end, "{grenade} {motion:?}: detonation point");
    }
}

#[test]
fn running_throw_matches_native_simulation() {
    use ps_lineup::throw::MoveKeys;
    check_motion(
        "smoke",
        GrenadeKind::Smoke,
        Motion::Run {
            keys: MoveKeys::FORWARD,
            walk: false,
            ticks: 40,
        },
        false,
    );
    check_motion(
        "smoke",
        GrenadeKind::Smoke,
        Motion::Run {
            keys: MoveKeys {
                forward: 1,
                right: -1,
            },
            walk: true,
            ticks: 64,
        },
        false,
    );
}

#[test]
fn jump_throws_match_native_simulation() {
    use ps_lineup::throw::MoveKeys;
    for release_tick in [1, 6, 30] {
        check_motion(
            "smoke",
            GrenadeKind::Smoke,
            Motion::Jump { release_tick },
            false,
        );
    }
    check_motion(
        "smoke",
        GrenadeKind::Smoke,
        Motion::RunJump {
            keys: MoveKeys::FORWARD,
            run_ticks: 32,
            release_tick: 10,
        },
        false,
    );
    // Crouch-jump.
    check_motion(
        "smoke",
        GrenadeKind::Smoke,
        Motion::Jump { release_tick: 12 },
        true,
    );
}

#[test]
fn flash_and_molotov_match_native_simulation() {
    use ps_lineup::throw::MoveKeys;
    check_motion(
        "flash",
        GrenadeKind::Flash,
        Motion::Jump { release_tick: 8 },
        false,
    );
    check_motion(
        "molotov",
        GrenadeKind::Molotov,
        Motion::Run {
            keys: MoveKeys::FORWARD,
            walk: false,
            ticks: 20,
        },
        false,
    );
    check_motion(
        "he",
        GrenadeKind::He,
        Motion::Jump { release_tick: 4 },
        true,
    );
}
