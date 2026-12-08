//! Replay & Retry, checkpoints, branch replays and native-state checks.
//!
//! The reference match: two scripted humans and four bots, 30 s on Citadel,
//! recorded with the deep state hash every second (`Recorder::step_sim`).

use ps_replay::Status;
use ps_sim::player::Controller;
use ps_sim::{GameData, Level, Sim, SimConfig};
use ps_sim_core::cmd::{Buttons, UserCmd};
use ps_sim_core::{PlayerId, ViewAngles};
use ps_sim_net::branch::Timeline;
use ps_sim_net::record::{
    OriginKind, Recorder, ReplayHeader, STATE_HASH_EVERY, SimInput, apply, deep_state_hash, play,
    read_replay, write_replay,
};
use ps_sim_net::retry::{Opponents, Retry, RetryPlan, ghost, variations};
use std::sync::Arc;

fn data() -> Arc<GameData> {
    let dir = ps_sim_core::config::find_data_dir();
    Arc::new(GameData::load(&dir).expect("game data"))
}

const A: u8 = 0;
const B: u8 = 1;
const TICKS: u32 = 128 * 40;

fn walk(tick: u32, turn: f32) -> UserCmd {
    let view = ViewAngles::new(0.0, (tick / 64 % 8) as f32 * 45.0 + turn);
    UserCmd {
        tick,
        buttons_start: Buttons(Buttons::FORWARD | if tick % 96 < 8 { Buttons::ATTACK } else { 0 }),
        view_start: view,
        view_end: view,
        ..Default::default()
    }
}

fn header(d: &GameData) -> ReplayHeader {
    let mut rules = d.rules_profile("competitive").unwrap();
    rules.warmup_time = 0.0;
    ReplayHeader {
        game_version: "test".into(),
        map: "ps_citadel".into(),
        profile: "competitive".into(),
        rules,
        sim: SimConfig::default(),
        seed: 11,
        data_fingerprint: d.fingerprint(),
        started_unix: 0,
    }
}

/// Returns the replay, the deep state hash after every tick and the first
/// tick where player A moves (end of the freeze time).
fn record(d: &Arc<GameData>, finish: bool) -> (Vec<u8>, Vec<u64>, u32) {
    let h = header(d);
    let level =
        Arc::new(Level::build(d.maps["ps_citadel"].clone(), &d.materials, &d.movement).unwrap());
    let mut sim = Sim::new(d.clone(), level, h.rules.clone(), h.sim.clone(), h.seed).unwrap();
    let mut rec = Recorder::new(Vec::new(), &h).unwrap();
    for i in 0..6u8 {
        let input = SimInput::Join {
            slot: i,
            name: format!("P{i}"),
            bot: i != A && i != B,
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
        let before = sim.player(PlayerId(A)).unwrap().mv.origin;
        cmds[A as usize] = Some(walk(sim.tick, 0.0));
        cmds[B as usize] = Some(walk(sim.tick, 180.0));
        rec.step_sim(&sim, &cmds).unwrap();
        sim.step(&mut cmds);
        sim.drain();
        hashes.push(deep_state_hash(&sim));
        let after = sim.player(PlayerId(A)).unwrap().mv.origin;
        if moves.is_none() && sim.tick > 1 && before.distance(after) > 0.5 {
            moves = Some(sim.tick - 1);
        }
    }
    if finish {
        rec.finish(sim.tick).unwrap();
    } else {
        rec.flush().unwrap();
    }
    (rec.into_inner(), hashes, moves.expect("A moves"))
}

#[test]
fn reconstructed_states_match_the_native_ones() {
    let d = data();
    let (bytes, hashes, _) = record(&d, true);
    let s = play(d.clone(), &bytes[..], |_| {}).unwrap();
    assert!(s.finished);
    assert_eq!(s.state_checks, TICKS / STATE_HASH_EVERY);
    assert_eq!(s.first_state_mismatch, None);
    let t = Timeline::load(d.clone(), &bytes, 512).unwrap();
    assert_eq!(t.status, Status::Complete);
    assert!(t.digest.is_some());
    assert_eq!(t.state_checks, TICKS / STATE_HASH_EVERY);
    assert_eq!(t.first_state_mismatch, None);
    for tick in [1, 700, 2049, TICKS] {
        assert_eq!(
            deep_state_hash(&t.at(tick).unwrap().sim),
            hashes[tick as usize - 1]
        );
    }
    // Same inputs under another seed: the reconstruction no longer matches
    // the native states, and the check says where.
    let rd = read_replay(&bytes).unwrap();
    let mut h = rd.header.clone();
    h.seed = 12;
    let forged = write_replay(
        &h,
        None,
        &rd.frames,
        &rd.states,
        rd.frames.last().unwrap().tick,
    )
    .unwrap();
    let s = play(d, &forged[..], |_| {}).unwrap();
    assert!(s.first_state_mismatch.is_some());
}

#[test]
fn interrupted_recording_is_still_playable() {
    let d = data();
    let (bytes, hashes, _) = record(&d, false);
    let rd = read_replay(&bytes).unwrap();
    assert_eq!(rd.status, Status::Unfinished);
    let t = Timeline::load(d.clone(), &bytes, 512).unwrap();
    assert_eq!(t.end(), TICKS);
    assert_eq!(
        deep_state_hash(&t.at(TICKS).unwrap().sim),
        hashes[TICKS as usize - 1]
    );
    let s = play(d, &bytes[..], |_| {}).unwrap();
    assert!(!s.finished && s.first_state_mismatch.is_none());
}

#[test]
fn checkpoint_resumes_at_the_exact_state() {
    let d = data();
    let (bytes, hashes, m) = record(&d, true);
    let t = Timeline::load(d.clone(), &bytes, 512).unwrap();
    let at = m + 300;
    let cp = t.checkpoint(at, Some(A), "test").unwrap();
    let rd = read_replay(&cp).unwrap();
    let o = rd.origin.unwrap();
    assert_eq!(o.kind, OriginKind::Checkpoint);
    assert_eq!(
        (o.parent_tick, o.slot, o.parent_digest),
        (at, Some(A), t.digest)
    );
    let c = Timeline::load(d, &cp, 512).unwrap();
    assert_eq!(c.end(), at);
    assert_eq!(c.first_state_mismatch, None);
    assert_eq!(
        deep_state_hash(&c.at(at).unwrap().sim),
        hashes[at as usize - 1]
    );
}

#[test]
fn retry_with_the_recorded_commands_is_the_recorded_match() {
    let d = data();
    let (bytes, hashes, m) = record(&d, true);
    let t = Arc::new(Timeline::load(d, &bytes, 512).unwrap());
    let frames = t.frames().to_vec();
    let mut r = Retry::start(
        t.clone(),
        RetryPlan {
            tick: m + 64,
            slot: A,
            opponents: Opponents::Recorded,
        },
    )
    .unwrap();
    assert!(r.handover.is_empty());
    while r.tick() < m + 1264 {
        let tick = r.tick();
        let live = frames
            .iter()
            .find(|f| f.tick == tick)
            .and_then(|f| f.cmds.iter().find(|(s, _)| *s == A))
            .map(|(_, c)| c.clone());
        r.step(live).unwrap();
        assert_eq!(
            deep_state_hash(&r.cursor.sim),
            hashes[r.tick() as usize - 1],
            "tick {}",
            r.tick()
        );
    }
}

#[test]
fn reactive_retry_hands_the_opponents_to_bots_and_replays_on_its_own() {
    let d = data();
    let (bytes, _, m) = record(&d, true);
    let t = Arc::new(Timeline::load(d.clone(), &bytes, 512).unwrap());
    let mut r = Retry::start(
        t.clone(),
        RetryPlan {
            tick: m + 64,
            slot: A,
            opponents: Opponents::Reactive,
        },
    )
    .unwrap();
    assert_eq!(
        r.cursor.sim.player(PlayerId(B)).unwrap().controller,
        Controller::Bot
    );
    assert_eq!(
        r.cursor.sim.player(PlayerId(A)).unwrap().controller,
        Controller::Human
    );
    // The retried player stands still and looks around.
    for k in 0..600 {
        let view = ViewAngles::new(0.0, k as f32 * 0.6);
        r.step(Some(UserCmd {
            tick: r.tick(),
            view_start: view,
            view_end: view,
            ..Default::default()
        }))
        .unwrap();
    }
    let end = deep_state_hash(&r.cursor.sim);
    let out = r.finish("immobile").unwrap();
    let rd = read_replay(&out).unwrap();
    assert_eq!(rd.origin.as_ref().unwrap().kind, OriginKind::Retry);
    let mut last = 0;
    let s = play(d.clone(), &out[..], |sim| last = deep_state_hash(sim)).unwrap();
    assert_eq!(s.ticks, m + 664);
    assert_eq!(last, end);
    // The parent is untouched.
    let again = Timeline::load(d, &bytes, 512).unwrap();
    assert_eq!(again.digest, t.digest);
}

#[test]
fn ghost_follows_the_recording() {
    let d = data();
    let (bytes, _, m) = record(&d, true);
    let t = Timeline::load(d, &bytes, 512).unwrap();
    let g = ghost(&t, A, m, m + 256, 64).unwrap();
    assert_eq!(
        g.iter().map(|p| p.tick).collect::<Vec<_>>(),
        [m, m + 64, m + 128, m + 192, m + 256]
    );
    for p in &g {
        let c = t.at(p.tick).unwrap();
        assert_eq!(c.sim.player(PlayerId(A)).unwrap().mv.origin, p.feet);
    }
}

#[test]
fn variations_are_reproducible() {
    let d = data();
    let (bytes, _, m) = record(&d, true);
    let t = Arc::new(Timeline::load(d, &bytes, 512).unwrap());
    let plan = RetryPlan {
        tick: m + 64,
        slot: A,
        opponents: Opponents::Reactive,
    };
    let hold = |_: &Sim, _: u32| None;
    let a = variations(t.clone(), &plan, 384, 4, 32, 99, hold).unwrap();
    let b = variations(t, &plan, 384, 4, 32, 99, hold).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.runs.len(), 4);
    assert_eq!(
        a.runs.iter().map(|r| r.delay).collect::<Vec<_>>(),
        [0, 8, 16, 32]
    );
}

#[test]
fn branch_replay_plays_back_to_the_branch_state() {
    let d = data();
    let (bytes, _, m) = record(&d, true);
    let t = Timeline::load(d.clone(), &bytes, 512).unwrap();
    let mut crouch = |_: u32, cmds: &mut [Option<UserCmd>]| {
        if let Some(c) = cmds[A as usize].as_mut() {
            c.buttons_start = Buttons(Buttons::DUCK);
        }
    };
    let (b, out) = t
        .record_branch(
            m + 64,
            m + 864,
            &mut crouch,
            OriginKind::Branch,
            Some(A),
            "accroupi",
            &[],
        )
        .unwrap();
    assert!(b.diverged_at.is_some());
    let mut last = 0;
    let s = play(d, &out[..], |sim| last = deep_state_hash(sim)).unwrap();
    assert_eq!(s.ticks, m + 864);
    assert_eq!(last, deep_state_hash(&b.end.sim));
    assert_eq!(s.origin.unwrap().parent_tick, m + 64);
}

#[test]
fn playback_feed_reproduces_the_recording() {
    use ps_sim_net::retry::Feed;
    let d = data();
    let (bytes, hashes, m) = record(&d, true);
    let t = Timeline::load(d, &bytes, 512).unwrap();
    let mut c = t.at(m).unwrap();
    let mut feed = Feed::playback(&t, m);
    while c.sim.tick < m + 500 {
        feed.before_step(&mut c.sim, &mut c.cmds);
        c.sim.step(&mut c.cmds);
        c.sim.drain();
        assert_eq!(deep_state_hash(&c.sim), hashes[c.sim.tick as usize - 1]);
    }
    assert!(!feed.finished());
}
