//! Deterministic replays: every input that changes the simulation goes through
//! [`apply`], and the recorder stores those inputs per tick. Replaying them on a
//! fresh `Sim` with the same data reproduces the match exactly (bots included,
//! since they are part of the simulation).

use ps_replay::{ReplayError, ReplayFile, ReplayReader, ReplayWriter, Status};
use ps_rules::RulesConfig;
use ps_sim::bots::BotTuning;
use ps_sim::data::GameData;
use ps_sim::level::Level;
use ps_sim::player::Controller;
use ps_sim::sim::{Sim, SimConfig};
use ps_sim::training::Teleport;
use ps_sim_core::cmd::UserCmd;
use ps_sim_core::{MAX_PLAYERS, PlayerId, Team};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SimInput {
    Join {
        slot: u8,
        name: String,
        bot: bool,
        team: Option<Team>,
    },
    Leave {
        slot: u8,
    },
    Team {
        slot: u8,
        team: Team,
    },
    Buy {
        slot: u8,
        item: String,
    },
    ForceStart,
    /// Training command (`setpos` / `setang` / `setstance`): refused by the
    /// simulation outside the training mode. Added last: older variants keep
    /// their wire tag.
    Teleport {
        slot: u8,
        to: Teleport,
    },
    /// Hand-over of a player to another controller (Replay & Retry, branch
    /// replays): `bot` with an optional skill profile, or a human driven by
    /// live commands. Never produced by a competitive server.
    Control {
        slot: u8,
        bot: bool,
        tuning: Option<BotTuning>,
    },
    /// Training loadout (scenarios): health, armour, weapons. Refused outside
    /// the training mode, like `Teleport`.
    Loadout {
        slot: u8,
        loadout: ps_sim::training::Loadout,
    },
    /// Training operation (`setvelocity`, `give`, `reset_round`). Refused
    /// outside the training mode. Added last: older variants keep their tag.
    Training {
        slot: u8,
        op: ps_sim::training::TrainingOp,
    },
}

/// Where a replay comes from when it is not a recorded match. Stored after the
/// header in version 2 files, so older readers ignore it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Origin {
    pub kind: OriginKind,
    /// SHA-256 of the parent replay (when it was a complete file).
    pub parent_digest: Option<[u8; 32]>,
    /// Tick of the parent where this replay starts to differ (branch, retry)
    /// or stops (checkpoint).
    pub parent_tick: u32,
    /// Player concerned (the one retried), if any.
    pub slot: Option<u8>,
    /// Free text: the edit, the scenario id...
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OriginKind {
    /// Counterfactual branch of a replay (the parent stays untouched).
    Branch,
    /// The parent cut at `parent_tick`: a playable checkpoint. Loading it
    /// re-simulates its inputs and resumes at its end.
    Checkpoint,
    /// A human took over `slot` at `parent_tick` (Replay & Retry).
    Retry,
    /// A generated training scenario.
    Scenario,
}

/// The state of the simulation is hashed into the frame every this many ticks
/// ([`deep_state_hash`]): readers check that they rebuild the native state.
pub const STATE_HASH_EVERY: u32 = 128;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayHeader {
    pub game_version: String,
    pub map: String,
    pub profile: String,
    pub rules: RulesConfig,
    pub sim: SimConfig,
    pub seed: u64,
    pub data_fingerprint: u64,
    pub started_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayFrame {
    pub tick: u32,
    pub inputs: Vec<SimInput>,
    pub cmds: Vec<(u8, UserCmd)>,
}

/// Applies an input; returns the slot for joins.
pub fn apply(sim: &mut Sim, input: &SimInput) -> Result<Option<PlayerId>, String> {
    match input {
        SimInput::Join {
            slot,
            name,
            bot,
            team,
        } => {
            let c = if *bot {
                Controller::Bot
            } else {
                Controller::Human
            };
            let id = sim.add_player(name, c, *team).ok_or("serveur complet")?;
            if id.0 != *slot && *slot != u8::MAX {
                return Err(format!("slot attendu {slot}, obtenu {}", id.0));
            }
            Ok(Some(id))
        }
        SimInput::Leave { slot } => {
            sim.remove_player(PlayerId(*slot));
            Ok(None)
        }
        SimInput::Team { slot, team } => sim.set_team(PlayerId(*slot), *team).map(|_| None),
        SimInput::Buy { slot, item } => sim.buy(PlayerId(*slot), item).map(|_| None),
        SimInput::ForceStart => {
            sim.force_start();
            Ok(None)
        }
        SimInput::Teleport { slot, to } => {
            sim.training_teleport(PlayerId(*slot), *to).map(|_| None)
        }
        SimInput::Control { slot, bot, tuning } => {
            let c = if *bot {
                Controller::Bot
            } else {
                Controller::Human
            };
            sim.set_controller(PlayerId(*slot), c, *tuning)
                .map(|_| None)
        }
        SimInput::Loadout { slot, loadout } => {
            sim.training_loadout(PlayerId(*slot), loadout).map(|_| None)
        }
        SimInput::Training { slot, op } => sim.training_op(PlayerId(*slot), op).map(|_| None),
    }
}

pub struct Recorder<W: Write> {
    w: ReplayWriter<W>,
    frame: ReplayFrame,
    state: Option<u64>,
}

fn encode<T: Serialize>(m: &T) -> Vec<u8> {
    postcard::to_stdvec(m).expect("serializable replay data")
}

/// Encodes a frame with its optional state hash appended (version 2).
pub fn encode_frame(f: &ReplayFrame, state: Option<u64>) -> Vec<u8> {
    let mut b = encode(f);
    if let Some(h) = state {
        b.extend_from_slice(&encode(&h));
    }
    b
}

/// Decodes a frame and the state hash recorded with it, if any.
pub fn decode_frame(b: &[u8]) -> Result<(ReplayFrame, Option<u64>), String> {
    let (f, rest): (ReplayFrame, &[u8]) =
        postcard::take_from_bytes(b).map_err(|_| "trame de replay illisible".to_string())?;
    let state = if rest.is_empty() {
        None
    } else {
        Some(postcard::from_bytes::<u64>(rest).map_err(|_| "hash d'état illisible".to_string())?)
    };
    Ok((f, state))
}

/// Encodes the header, with the origin appended when there is one.
pub fn encode_header(h: &ReplayHeader, origin: Option<&Origin>) -> Vec<u8> {
    let mut b = encode(h);
    if let Some(o) = origin {
        b.extend_from_slice(&encode(o));
    }
    b
}

/// Decodes the header and the origin stored after it, if any.
pub fn decode_header(b: &[u8]) -> Result<(ReplayHeader, Option<Origin>), String> {
    let (h, rest): (ReplayHeader, &[u8]) =
        postcard::take_from_bytes(b).map_err(|_| "en-tête de replay illisible".to_string())?;
    let origin = if rest.is_empty() {
        None
    } else {
        Some(postcard::from_bytes::<Origin>(rest).map_err(|_| "origine illisible".to_string())?)
    };
    Ok((h, origin))
}

impl<W: Write> Recorder<W> {
    pub fn new(out: W, header: &ReplayHeader) -> Result<Self, ReplayError> {
        Self::with_origin(out, header, None)
    }

    /// A recorder for a replay derived from another one (branch, checkpoint,
    /// retry, scenario).
    pub fn with_origin(
        out: W,
        header: &ReplayHeader,
        origin: Option<&Origin>,
    ) -> Result<Self, ReplayError> {
        let w = ReplayWriter::new(out, &encode_header(header, origin))?;
        Ok(Self {
            w,
            frame: ReplayFrame {
                tick: 0,
                inputs: Vec::new(),
                cmds: Vec::new(),
            },
            state: None,
        })
    }

    /// Writes frames recorded elsewhere (the parent of a retry, the set-up
    /// of a scenario) before the live ones, with their state hashes.
    pub fn prefix(
        &mut self,
        frames: &[ReplayFrame],
        states: &[Option<u64>],
    ) -> Result<(), ReplayError> {
        for (i, f) in frames.iter().enumerate() {
            self.w
                .frame(f.tick, &encode_frame(f, states.get(i).copied().flatten()))?;
        }
        Ok(())
    }

    /// Records an input applied before the step of `tick`.
    pub fn input(&mut self, tick: u32, i: SimInput) {
        self.frame.tick = tick;
        self.frame.inputs.push(i);
    }

    /// Like [`Self::step`], from the simulation about to be stepped: every
    /// [`STATE_HASH_EVERY`] ticks, the frame also carries the hash of the
    /// state before the step ([`deep_state_hash`]).
    pub fn step_sim(&mut self, sim: &Sim, cmds: &[Option<UserCmd>]) -> Result<(), ReplayError> {
        if sim.tick.is_multiple_of(STATE_HASH_EVERY) {
            self.state = Some(deep_state_hash(sim));
        }
        self.step(sim.tick, cmds)
    }

    /// Records the commands used by the step of `tick` and closes the frame.
    pub fn step(&mut self, tick: u32, cmds: &[Option<UserCmd>]) -> Result<(), ReplayError> {
        self.frame.tick = tick;
        self.frame.cmds = cmds
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.as_ref().map(|c| (i as u8, c.clone())))
            .collect();
        // Empty frames every second keep a cut file playable up to its end.
        if !self.frame.inputs.is_empty()
            || !self.frame.cmds.is_empty()
            || self.state.is_some()
            || tick.is_multiple_of(128)
        {
            self.w.frame(tick, &encode_frame(&self.frame, self.state))?;
        }
        self.frame.inputs.clear();
        self.frame.cmds.clear();
        self.state = None;
        Ok(())
    }

    /// Marks the end of the recording: `tick` is the simulation tick reached.
    pub fn finish(&mut self, tick: u32) -> Result<(), ReplayError> {
        self.finish_signed(tick, |_| None)
    }

    /// Ends the recording and signs it: `sign` receives the SHA-256 of the
    /// file and returns the signature to store (the server's Ed25519 key).
    pub fn finish_signed(
        &mut self,
        tick: u32,
        sign: impl FnOnce(&[u8; 32]) -> Option<Vec<u8>>,
    ) -> Result<(), ReplayError> {
        let end = ReplayFrame {
            tick,
            inputs: Vec::new(),
            cmds: Vec::new(),
        };
        self.w.frame(tick, &encode_frame(&end, None))?;
        let digest = self.w.close()?;
        let sig = sign(&digest);
        self.w.finish(sig.as_deref())
    }

    pub fn frames(&self) -> u64 {
        self.w.frames
    }

    pub fn bytes(&self) -> u64 {
        self.w.bytes
    }

    pub fn flush(&mut self) -> Result<(), ReplayError> {
        self.w.flush()
    }

    pub fn into_inner(self) -> W {
        self.w.into_inner()
    }
}

/// Hash of the whole simulation state that a replay must reproduce: players
/// (movement, aim, inventory, hand, money, statistics...), grenades, smokes,
/// fires, dropped items, bomb, rules state and the hidden random stream.
/// Floats are hashed through their exact formatting, so the hash is identical
/// on every machine that computes the same bits. Bot brains are not included
/// (their state is a consequence of the rest).
pub fn deep_state_hash(sim: &Sim) -> u64 {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(16 * 1024);
    let _ = write!(s, "{}|{:?}|", sim.tick, sim.hidden_state());
    for p in sim.iter_players() {
        let _ = write!(s, "{p:?}|");
    }
    let _ = write!(
        s,
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        sim.grenades, sim.smokes, sim.fires, sim.drops, sim.bomb, sim.rules
    );
    let mut h: u64 = 0xcbf29ce484222325;
    for x in s.as_bytes() {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// A replay file read whole: header, origin, frames with their recorded state
/// hashes, and how the file ends.
#[derive(Debug, Clone)]
pub struct ReplayData {
    pub version: u32,
    pub header: ReplayHeader,
    pub origin: Option<Origin>,
    pub frames: Vec<ReplayFrame>,
    /// Recorded state hashes, by frame index.
    pub states: Vec<Option<u64>>,
    pub status: Status,
    pub digest: Option<[u8; 32]>,
    pub signature: Option<Vec<u8>>,
}

/// Reads a whole replay, version 1 or 2. A damaged or unfinished file is read
/// up to its last good frame (`status` says so).
pub fn read_replay(bytes: &[u8]) -> Result<ReplayData, String> {
    let f = ReplayFile::parse(bytes).map_err(|e| e.to_string())?;
    let (header, origin) = decode_header(f.header)?;
    let mut frames = Vec::new();
    let mut states = Vec::new();
    for fr in f.frames().map_err(|e| e.to_string())? {
        let (frame, state) = decode_frame(&fr.payload)?;
        frames.push(frame);
        states.push(state);
    }
    Ok(ReplayData {
        version: f.version,
        header,
        origin,
        frames,
        states,
        status: f.status,
        digest: f.signed_digest(),
        signature: f.signature.map(|s| s.to_vec()),
    })
}

/// Writes `frames` (those before `until`) as a new replay with `origin`,
/// ending at `until`. A checkpoint is the parent's frames cut at its tick.
pub fn write_replay(
    header: &ReplayHeader,
    origin: Option<&Origin>,
    frames: &[ReplayFrame],
    states: &[Option<u64>],
    until: u32,
) -> Result<Vec<u8>, String> {
    let mut w =
        ReplayWriter::new(Vec::new(), &encode_header(header, origin)).map_err(|e| e.to_string())?;
    for (i, f) in frames.iter().enumerate().filter(|(_, f)| f.tick < until) {
        w.frame(f.tick, &encode_frame(f, states.get(i).copied().flatten()))
            .map_err(|e| e.to_string())?;
    }
    let end = ReplayFrame {
        tick: until,
        inputs: Vec::new(),
        cmds: Vec::new(),
    };
    w.frame(until, &encode_frame(&end, None))
        .map_err(|e| e.to_string())?;
    w.finish(None).map_err(|e| e.to_string())?;
    Ok(w.into_inner())
}

/// FNV hash of the gameplay state (used to verify replays and determinism).
pub fn state_hash(sim: &Sim) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut eat = |b: &[u8]| {
        for x in b {
            h ^= *x as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    };
    eat(&sim.tick.to_le_bytes());
    for p in sim.iter_players() {
        eat(&[p.id.0, p.alive as u8, p.team.to_u8()]);
        eat(&p.health.to_le_bytes());
        eat(&p.money.to_le_bytes());
        for c in p.mv.origin.to_array() {
            eat(&c.to_le_bytes());
        }
        eat(&p.stats.kills.to_le_bytes());
    }
    eat(&sim.rules.scores[0].to_le_bytes());
    eat(&sim.rules.scores[1].to_le_bytes());
    h
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReplaySummary {
    pub header: ReplayHeader,
    pub ticks: u32,
    pub frames: u64,
    pub truncated: bool,
    pub final_hash: u64,
    pub scores: [u16; 2],
    pub kills: usize,
    /// Recorded state hashes compared with the re-simulated state.
    pub state_checks: u32,
    /// First tick where the re-simulated state differs from the recorded one.
    pub first_state_mismatch: Option<u32>,
    /// The recording was closed properly (version 2: index reached).
    pub finished: bool,
    pub origin: Option<Origin>,
}

/// Re-simulates a replay from its inputs. `on_tick` sees the sim after each step.
pub fn play<R: Read>(
    data: Arc<GameData>,
    input: R,
    mut on_tick: impl FnMut(&mut Sim),
) -> Result<ReplaySummary, String> {
    let mut r = ReplayReader::open(input).map_err(|e| e.to_string())?;
    let (header, origin) = decode_header(&r.header)?;
    if header.data_fingerprint != data.fingerprint() {
        return Err("les données de jeu diffèrent de celles de l'enregistrement".into());
    }
    let def = data
        .maps
        .get(&header.map)
        .ok_or_else(|| format!("carte inconnue {}", header.map))?
        .clone();
    let level =
        Arc::new(Level::build(def, &data.materials, &data.movement).map_err(|e| e.to_string())?);
    let mut sim = Sim::new(
        data,
        level,
        header.rules.clone(),
        header.sim.clone(),
        header.seed,
    )?;
    let mut cmds: Vec<Option<UserCmd>> = (0..MAX_PLAYERS).map(|_| None).collect();
    let mut frames = 0;
    let mut kills = 0;
    let mut state_checks = 0;
    let mut first_state_mismatch = None;
    while let Some(f) = r.next_frame() {
        let (frame, state) = decode_frame(&f)?;
        frames += 1;
        while sim.tick < frame.tick {
            sim.step(&mut cmds);
            kills += sim
                .drain()
                .0
                .iter()
                .filter(|e| matches!(e, ps_sim::GameEvent::Kill { .. }))
                .count();
            on_tick(&mut sim);
        }
        let check = |sim: &Sim, checks: &mut u32, first: &mut Option<u32>| {
            if let Some(h) = state
                && sim.tick == frame.tick
            {
                *checks += 1;
                if first.is_none() && deep_state_hash(sim) != h {
                    *first = Some(frame.tick);
                }
            }
        };
        if frame.inputs.is_empty() && frame.cmds.is_empty() {
            check(&sim, &mut state_checks, &mut first_state_mismatch);
            // Time marker: nothing happened at this tick (yet).
            continue;
        }
        for i in &frame.inputs {
            apply(&mut sim, i)?;
        }
        check(&sim, &mut state_checks, &mut first_state_mismatch);
        for (slot, c) in frame.cmds {
            if let Some(x) = cmds.get_mut(slot as usize) {
                *x = Some(c);
            }
        }
        sim.step(&mut cmds);
        kills += sim
            .drain()
            .0
            .iter()
            .filter(|e| matches!(e, ps_sim::GameEvent::Kill { .. }))
            .count();
        on_tick(&mut sim);
    }
    Ok(ReplaySummary {
        ticks: sim.tick,
        frames,
        truncated: r.truncated,
        final_hash: state_hash(&sim),
        scores: sim.rules.scores,
        kills,
        header,
        state_checks,
        first_state_mismatch,
        finished: r.version == 1 || r.finished,
        origin,
    })
}
