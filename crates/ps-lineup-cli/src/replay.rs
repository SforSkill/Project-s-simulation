//! Throws read from a replay (search mode G, "Import depuis un replay") and
//! the full-server run of a lineup (video fidelity).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use glam::Vec3;
use ps_lineup::throw::{Motion, MoveKeys, simulate_at};
use ps_lineup::{LineupWorld, SearchMode, Stance, ThrowMode, ThrowSpec};
use ps_sim::{Controller, GameData, GameEvent, Sim, SimConfig};
use ps_sim_core::cmd::{ButtonEvent, Buttons, UserCmd};
use ps_sim_core::{PlayerId, Team, ViewAngles};
use serde_json::json;

use crate::{arg, data, need, out, world};

#[derive(Clone, Copy)]
struct Snap {
    feet: Vec3,
    vel: Vec3,
    duck: f32,
    view: ViewAngles,
    start_view: ViewAngles,
}

/// Re-simulates the replay; every new grenade is matched to its thrower's
/// state at the start of the throw tick, and the import is checked by
/// simulating it again with the lineup engine (`import_error`: distance
/// between the engine's first position and the replay's).
pub fn cmd_replay(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let path = need(args, "--replay")?;
    let bytes = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
    let header = ps_sim_net::record::read_replay(&bytes)?.header;
    let only: Option<u8> = arg(args, "--slot").and_then(|s| s.parse().ok());
    let w = world(&d, &header.map)?;
    let mut snaps: HashMap<u8, Snap> = HashMap::new();
    let mut seen: HashSet<u16> = HashSet::new();
    let mut throws = Vec::new();
    ps_sim_net::record::play(d.clone(), &bytes[..], |sim: &mut Sim| {
        let dt = 1.0 / sim.cfg.tick_rate as f64;
        for g in sim.grenades.clone() {
            if !seen.insert(g.id) {
                continue;
            }
            let slot = g.thrower.0;
            if only.is_some_and(|o| o != slot) {
                continue;
            }
            let Some(s) = snaps.get(&slot).copied() else {
                continue;
            };
            let tick = (g.thrown_at / dt).round() as u32;
            let stance = if s.duck >= 0.5 {
                Stance::Crouched
            } else {
                Stance::Standing
            };
            let motion = if s.vel.length() < 1e-3 {
                Motion::Still
            } else {
                Motion::Release { velocity: s.vel }
            };
            // The buttons and the exact aim are not stored in the grenade:
            // keep the combination that reproduces its first position.
            let mut best: Option<(f32, ThrowSpec)> = None;
            for view in [s.view, s.start_view] {
                for mode in ThrowMode::ALL {
                    let spec = ThrowSpec {
                        kind: g.kind,
                        feet: s.feet,
                        view,
                        stance,
                        mode,
                        motion,
                    };
                    let t = simulate_at(&w, &spec, tick, true);
                    let e = t.points.get(1).map_or(f32::MAX, |p| p.distance(g.pos));
                    if best.as_ref().is_none_or(|b| e < b.0) {
                        best = Some((e, spec));
                    }
                }
            }
            if let Some((e, spec)) = best {
                let name = sim.player(g.thrower).map(|p| p.name.clone());
                throws.push(json!({
                    "tick": tick,
                    "slot": slot,
                    "player": name,
                    "spec": spec,
                    "import_error": e,
                    "end": simulate_at(&w, &spec, tick, false).end,
                }));
            }
        }
        for p in sim.players.iter().flatten() {
            snaps.insert(
                p.id.0,
                Snap {
                    feet: p.mv.origin,
                    vel: p.mv.velocity,
                    duck: p.mv.duck_amount,
                    view: p.view,
                    start_view: p.last_cmd.view_start,
                },
            );
        }
    })?;
    let mut feet: Vec<Vec3> = Vec::new();
    for t in &throws {
        if let Ok(s) = serde_json::from_value::<ThrowSpec>(t["spec"].clone())
            && !feet.iter().any(|f| f.distance(s.feet) < 8.0)
        {
            feet.push(s.feet);
        }
    }
    out(&json!({
        "map": header.map,
        "throws": throws,
        "search_mode": SearchMode::Positions { feet },
    }));
    Ok(())
}

/// Runs `spec` in a full training `Sim`: a human player placed at the feet,
/// pressing and releasing the real buttons through the real motion. Returns
/// the grenade position after every tick, the detonation point and the tick
/// the motion started (pass it to `simulate_at` for a bit-exact comparison).
pub fn native_throw(
    d: &Arc<GameData>,
    w: &LineupWorld,
    spec: &ThrowSpec,
) -> Result<(Vec<Vec3>, Option<Vec3>, u32), String> {
    if matches!(spec.motion, Motion::Release { .. }) {
        return Err("un lancer importé (vitesse enregistrée) ne se rejoue pas aux boutons".into());
    }
    let rules = d.rules_profile("training")?;
    let mut sim = Sim::new(d.clone(), w.level.clone(), rules, SimConfig::default(), 1)?;
    let id = sim
        .add_player("T", Controller::Human, Some(Team::Attack))
        .ok_or("joueur refusé")?;
    let none = || -> Vec<Option<UserCmd>> { (0..64).map(|_| None).collect() };
    for _ in 0..160 {
        sim.step(&mut none());
    }
    let wid = sim
        .data
        .catalog
        .grenade(spec.kind)
        .ok_or("grenade absente du catalogue")?;
    {
        let p = sim.player_mut(id).ok_or("joueur")?;
        p.mv.origin = spec.feet;
        p.mv.velocity = Vec3::ZERO;
        p.inv.grenades = vec![wid];
        p.view = spec.view;
    }
    let view = spec.view;
    let hold = |sim: &mut Sim, b: u32, select: u8| {
        let mut c = none();
        c[id.0 as usize] = Some(UserCmd {
            buttons_start: Buttons(b),
            view_start: view,
            view_end: view,
            weapon_select: select,
            ..Default::default()
        });
        sim.step(&mut c);
    };
    let duck = if spec.stance == Stance::Crouched {
        Buttons::DUCK
    } else {
        0
    };
    let attack = match spec.mode {
        ThrowMode::Full => Buttons::ATTACK,
        ThrowMode::Mid => Buttons::ATTACK | Buttons::ATTACK2,
        ThrowMode::Lob => Buttons::ATTACK2,
    };
    hold(&mut sim, duck, 4);
    for _ in 0..200 {
        hold(&mut sim, duck, 0);
    }
    for _ in 0..21 {
        hold(&mut sim, duck | attack, 0);
    }
    let (keys, run, jump_at, ticks) = match spec.motion {
        Motion::Still => (MoveKeys::default(), 0, None, 0),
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
        Motion::Release { .. } => unreachable!(),
    };
    let walk = matches!(spec.motion, Motion::Run { walk: true, .. });
    let script = |k: u32| {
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
    let start = sim.tick;
    for k in 0..ticks {
        hold(&mut sim, duck | attack | script(k), 0);
    }
    let keep = duck | script(ticks);
    let ev0 = sim.events.len();
    let mut c = none();
    c[id.0 as usize] = Some(UserCmd {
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
    sim.step(&mut c);
    let mut path = Vec::new();
    let mut end = None;
    for _ in 0..4000 {
        // The detonation event of a step comes with the grenade's removal:
        // read it before looking at the grenades.
        if let Some(pos) = sim.events[ev0.min(sim.events.len())..]
            .iter()
            .find_map(|e| match e {
                GameEvent::GrenadeDetonated { pos, .. } => Some(*pos),
                _ => None,
            })
        {
            end = Some(pos);
            break;
        }
        if let Some(g) = sim.grenades.first() {
            path.push(g.pos);
        } else if !path.is_empty() {
            break;
        }
        hold(&mut sim, keep, 0);
    }
    let _ = PlayerId(0);
    Ok((path, end, start))
}
