//! Counterfactual replays: seeking reproduces the recording exactly, a branch
//! without edits never diverges, an edited branch diverges and is
//! deterministic.

use ps_sim::{GameData, Level, Sim, SimConfig};
use ps_sim_core::ViewAngles;
use ps_sim_core::cmd::{Buttons, UserCmd};
use ps_sim_net::branch::{Timeline, override_slot};
use ps_sim_net::record::{Recorder, ReplayHeader, SimInput, apply, play, state_hash};
use std::sync::Arc;

fn data() -> Arc<GameData> {
    let dir = ps_sim_core::config::find_data_dir();
    Arc::new(GameData::load(&dir).expect("game data"))
}

const HUMAN: u8 = 0;
const TICKS: u32 = 128 * 30;

fn walk(tick: u32) -> UserCmd {
    // Forward, turning slowly: a scripted "human".
    let view = ViewAngles::new(0.0, (tick / 64 % 8) as f32 * 45.0);
    UserCmd {
        tick,
        buttons_start: Buttons(Buttons::FORWARD),
        view_start: view,
        view_end: view,
        ..Default::default()
    }
}

/// A 30 s competitive match: one scripted human and five bots. Returns the
/// replay, the state hash after every tick and the first tick at which the
/// human moves (end of the freeze time).
fn record(d: &Arc<GameData>) -> (Vec<u8>, Vec<u64>, u32) {
    let level =
        Arc::new(Level::build(d.maps["ps_citadel"].clone(), &d.materials, &d.movement).unwrap());
    let mut rules = d.rules_profile("competitive").unwrap();
    rules.warmup_time = 0.0;
    let header = ReplayHeader {
        game_version: "test".into(),
        map: "ps_citadel".into(),
        profile: "competitive".into(),
        rules: rules.clone(),
        sim: SimConfig::default(),
        seed: 7,
        data_fingerprint: d.fingerprint(),
        started_unix: 0,
    };
    let mut sim = Sim::new(d.clone(), level, rules, SimConfig::default(), 7).unwrap();
    let mut rec = Recorder::new(Vec::new(), &header).unwrap();
    for i in 0..6u8 {
        let input = SimInput::Join {
            slot: i,
            name: format!("P{i}"),
            bot: i != HUMAN,
            team: None,
        };
        apply(&mut sim, &input).unwrap();
        rec.input(sim.tick, input);
    }
    apply(&mut sim, &SimInput::ForceStart).unwrap();
    rec.input(sim.tick, SimInput::ForceStart);
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    let mut hashes = Vec::new();
    let mut moves = None;
    for _ in 0..TICKS {
        let before = sim.player(ps_sim_core::PlayerId(HUMAN)).unwrap().mv.origin;
        cmds[HUMAN as usize] = Some(walk(sim.tick));
        rec.step(sim.tick, &cmds).unwrap();
        sim.step(&mut cmds);
        sim.drain();
        hashes.push(state_hash(&sim));
        let after = sim.player(ps_sim_core::PlayerId(HUMAN)).unwrap().mv.origin;
        // Tick 0 places the players on their spawns: not a move.
        if moves.is_none() && sim.tick > 1 && before.distance(after) > 0.5 {
            moves = Some(sim.tick - 1);
        }
    }
    rec.finish(sim.tick).unwrap();
    rec.flush().unwrap();
    (rec.into_inner(), hashes, moves.expect("the human moves"))
}

#[test]
fn seeking_reproduces_the_recording() {
    let d = data();
    let (bytes, hashes, _) = record(&d);
    let summary = play(d.clone(), &bytes[..], |_| {}).unwrap();
    let t = Timeline::load(d, &bytes, 128 * 4).unwrap();
    assert_eq!(t.end(), summary.ticks);
    assert_eq!(t.recorded_hash(t.end()), Some(summary.final_hash));
    for tick in [1, 300, 512, 513, 2900, TICKS] {
        let c = t.at(tick).unwrap();
        assert_eq!(c.sim.tick, tick);
        assert_eq!(state_hash(&c.sim), hashes[tick as usize - 1], "tick {tick}");
        assert_eq!(t.recorded_hash(tick), Some(hashes[tick as usize - 1]));
    }
    assert!(t.at(TICKS + 1).is_err());
}

#[test]
fn branch_without_edit_does_not_diverge() {
    let d = data();
    let (bytes, _, _) = record(&d);
    let t = Timeline::load(d, &bytes, 128 * 4).unwrap();
    let b = t.branch(600, 1600, &mut |_, _| {}).unwrap();
    assert_eq!(b.diverged_at, None);
    assert_eq!(b.recorded, b.alternative);
    assert_eq!(b.end.sim.tick, 1600);
    assert_eq!(b.end.refused_inputs, 0);
}

#[test]
fn edited_branch_diverges_deterministically() {
    let d = data();
    let (bytes, _, moves) = record(&d);
    let t = Timeline::load(d, &bytes, 128 * 4).unwrap();
    let from = moves + 64;
    let until = from + 512;
    // Retry: the human stands still instead of walking.
    let still = |tick: u32| {
        Some(UserCmd {
            tick,
            ..Default::default()
        })
    };
    let mut e1 = override_slot(HUMAN, still);
    let b1 = t.branch(from, until, &mut e1).unwrap();
    let mut e2 = override_slot(HUMAN, still);
    let b2 = t.branch(from, until, &mut e2).unwrap();
    let at = b1.diverged_at.expect("standing still changes the match");
    assert!(at > from && at <= from + 2, "diverges right away, at {at}");
    assert_eq!(b1.diverged_at, b2.diverged_at);
    assert_eq!(b1.alternative, b2.alternative);
    assert_eq!(state_hash(&b1.end.sim), state_hash(&b2.end.sim));
    let rec = t.at(until).unwrap();
    let p_rec = rec
        .sim
        .player(ps_sim_core::PlayerId(HUMAN))
        .unwrap()
        .mv
        .origin;
    let p_alt = b1
        .end
        .sim
        .player(ps_sim_core::PlayerId(HUMAN))
        .unwrap()
        .mv
        .origin;
    assert!(p_rec.distance(p_alt) > 16.0, "{p_rec} vs {p_alt}");
}

#[test]
fn untrusted_replays_are_bounded() {
    let d = data();
    let rules = d.rules_profile("competitive").unwrap();
    let header = ReplayHeader {
        game_version: "test".into(),
        map: "ps_citadel".into(),
        profile: "competitive".into(),
        rules,
        sim: SimConfig::default(),
        seed: 1,
        data_fingerprint: d.fingerprint(),
        started_unix: 0,
    };
    // One frame announcing ~4 billion ticks: refused before any allocation.
    let mut rec = Recorder::new(Vec::new(), &header).unwrap();
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    cmds[0] = Some(walk(0));
    rec.step(u32::MAX - 1, &cmds).unwrap();
    rec.flush().unwrap();
    let e = Timeline::load(d.clone(), &rec.into_inner(), 1)
        .err()
        .expect("refused");
    assert!(e.contains("trop long"), "{e}");
    // A branch far past the end of a real replay is refused too.
    let (bytes, _, _) = record(&d);
    let t = Timeline::load(d, &bytes, 1).unwrap();
    let far = t.end() + ps_sim_net::branch::MAX_BRANCH_TAIL + 1;
    let e = t.branch(0, far, &mut |_, _| {}).err().expect("refused");
    assert!(e.contains("trop longue"), "{e}");
}
