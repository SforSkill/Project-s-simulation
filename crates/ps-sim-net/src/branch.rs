//! Counterfactual replays: seek anywhere in a `.psrp` replay, then branch the
//! match with different commands ("what if this player had not peeked?") and
//! compare the branch with what really happened.
//!
//! No second engine and no second format: the replay frames are the ones of
//! [`crate::record`], and a branch is the same `Sim` (cloned at the branch
//! tick) stepped with the recorded commands, except where the caller edits
//! them. Bots re-decide in the branch, since they are part of the simulation.
//! Seeking uses keyframes (clones of the whole simulation state) taken while
//! the replay is loaded.

use crate::record::{
    Origin, OriginKind, ReplayFrame, ReplayHeader, SimInput, apply, deep_state_hash, read_replay,
    state_hash, write_replay,
};
use ps_replay::Status;
use ps_sim::GameEvent;
use ps_sim::data::GameData;
use ps_sim::level::Level;
use ps_sim::sim::Sim;
use ps_sim_core::MAX_PLAYERS;
use ps_sim_core::cmd::UserCmd;
use std::sync::Arc;

/// Longest replay [`Timeline::load`] accepts: 3 hours at 128 Hz. A replay
/// can come from outside (upload, download): its length is checked before
/// anything is allocated for it.
pub const MAX_TICKS: u32 = 128 * 3600 * 3;
/// Most keyframes kept (each one is a whole simulation state): past it, the
/// keyframes are spaced further apart than asked.
pub const MAX_KEYFRAMES: u32 = 512;
/// Longest branch past the end of the recording: 10 minutes at 128 Hz.
pub const MAX_BRANCH_TAIL: u32 = 128 * 600;

/// A position in the replay: the simulation state, the commands read for
/// the coming tick (`Sim::step` consumes them; a missing command holds the
/// player's last buttons, as in `play`) and the next frame to read.
#[derive(Clone)]
pub struct Cursor {
    pub sim: Sim,
    pub cmds: Vec<Option<UserCmd>>,
    next: usize,
    /// Recorded inputs (join, buy...) refused in a branch, where they may no
    /// longer make sense (a buy by a player who is now dead).
    pub refused_inputs: u32,
    /// Commands the last step simulated (after the edit), by slot.
    pub last_cmds: Vec<(u8, UserCmd)>,
    /// Result of the native-state check of the last step, when its frame
    /// carried a recorded state hash: `Some(true)` if the state matched.
    pub last_state_check: Option<bool>,
}

/// Edits the commands of one tick before it is simulated. Arguments: the tick
/// and the commands, indexed by slot, already set to the recorded ones.
pub type Edit<'a> = &'a mut dyn FnMut(u32, &mut [Option<UserCmd>]);

/// A replay loaded in memory, with keyframes for fast seeking.
pub struct Timeline {
    pub header: ReplayHeader,
    pub origin: Option<Origin>,
    /// How the file ends (complete, interrupted, damaged, version 1).
    pub status: Status,
    /// SHA-256 of the file, when it was complete.
    pub digest: Option<[u8; 32]>,
    /// Recorded state hashes checked against the re-simulation while loading.
    pub state_checks: u32,
    /// First tick where the re-simulated state differs from the recorded one
    /// (`None`: every check passed).
    pub first_state_mismatch: Option<u32>,
    frames: Vec<ReplayFrame>,
    states: Vec<Option<u64>>,
    keys: Vec<Cursor>,
    every: u32,
    end: u32,
    /// Hash of the state after each tick (`state_hash`), index = tick - 1.
    hashes: Vec<u64>,
}

/// Events of a tick range, with the tick that produced them.
pub type Events = Vec<(u32, GameEvent)>;

/// Result of a branch, compared with the recorded match on the same ticks.
pub struct Branch {
    pub from: u32,
    pub until: u32,
    /// What happened in the recorded match on `from..until`.
    pub recorded: Events,
    /// What happens in the branch on `from..until`.
    pub alternative: Events,
    /// First tick after which the gameplay state differs from the recording
    /// (`state_hash`); `None` if the branch never diverged.
    pub diverged_at: Option<u32>,
    /// The branch at `until`, to inspect or continue.
    pub end: Cursor,
}

fn no_edit(_: u32, _: &mut [Option<UserCmd>]) {}

impl Timeline {
    /// Reads a replay and simulates it once, keeping a keyframe every
    /// `keyframe_every` ticks (at least 1, and spaced so that there are at
    /// most [`MAX_KEYFRAMES`]). Fails like `record::play` when the game data
    /// differ from the recording, and for a replay longer than [`MAX_TICKS`].
    pub fn load(data: Arc<GameData>, bytes: &[u8], keyframe_every: u32) -> Result<Self, String> {
        let rd = read_replay(bytes)?;
        let header = rd.header;
        if header.data_fingerprint != data.fingerprint() {
            return Err("les données de jeu diffèrent de celles de l'enregistrement".into());
        }
        let frames = rd.frames;
        for (i, frame) in frames.iter().enumerate() {
            if frame.tick >= MAX_TICKS {
                return Err(format!(
                    "replay trop long : tick {} (maximum {MAX_TICKS})",
                    frame.tick
                ));
            }
            if i > 0 && frames[i - 1].tick > frame.tick {
                return Err(format!("trame hors d'ordre au tick {}", frame.tick));
            }
        }
        // Same end as `play`: the last frame's tick, plus its step when it
        // carries inputs or commands.
        let end = frames.last().map_or(0, |f| {
            f.tick + u32::from(!f.inputs.is_empty() || !f.cmds.is_empty())
        });
        let def = data
            .maps
            .get(&header.map)
            .ok_or_else(|| format!("carte inconnue {}", header.map))?
            .clone();
        let level = Arc::new(
            Level::build(def, &data.materials, &data.movement).map_err(|e| e.to_string())?,
        );
        let sim = Sim::new(
            data,
            level,
            header.rules.clone(),
            header.sim.clone(),
            header.seed,
        )?;
        let mut t = Timeline {
            header,
            origin: rd.origin,
            status: rd.status,
            digest: rd.digest,
            state_checks: 0,
            first_state_mismatch: None,
            frames,
            states: rd.states,
            keys: Vec::new(),
            every: keyframe_every.max(1).max(end.div_ceil(MAX_KEYFRAMES)),
            end,
            hashes: Vec::with_capacity(end as usize),
        };
        let mut c = Cursor {
            sim,
            cmds: (0..MAX_PLAYERS).map(|_| None).collect(),
            next: 0,
            refused_inputs: 0,
            last_cmds: Vec::new(),
            last_state_check: None,
        };
        while c.sim.tick < t.end {
            if c.sim.tick.is_multiple_of(t.every) {
                t.keys.push(c.clone());
            }
            t.step(&mut c, &mut no_edit, true)?;
            if let Some(ok) = c.last_state_check {
                t.state_checks += 1;
                if !ok && t.first_state_mismatch.is_none() {
                    t.first_state_mismatch = Some(c.sim.tick - 1);
                }
            }
            t.hashes.push(state_hash(&c.sim));
        }
        if t.keys.is_empty() || c.sim.tick.is_multiple_of(t.every) {
            t.keys.push(c);
        }
        Ok(t)
    }

    /// Recorded frames (inputs and commands per tick).
    pub fn frames(&self) -> &[ReplayFrame] {
        &self.frames
    }

    /// Recorded state hashes, by frame index.
    pub fn states(&self) -> &[Option<u64>] {
        &self.states
    }

    /// A playable checkpoint at `tick`: the replay cut there, as a new
    /// `.psrp` whose origin points to this one. Loading it re-simulates its
    /// inputs and resumes exactly at `tick` (same state hash). The parent
    /// replay is not modified.
    pub fn checkpoint(&self, tick: u32, slot: Option<u8>, note: &str) -> Result<Vec<u8>, String> {
        if tick > self.end {
            return Err(format!("tick {tick} après la fin du replay ({})", self.end));
        }
        let origin = Origin {
            kind: OriginKind::Checkpoint,
            parent_digest: self.digest,
            parent_tick: tick,
            slot,
            note: note.to_string(),
        };
        write_replay(
            &self.header,
            Some(&origin),
            &self.frames,
            &self.states,
            tick,
        )
    }

    /// Like [`Self::branch`], and also writes the branch as its own replay:
    /// the parent's frames up to `from`, then the inputs and commands actually
    /// simulated in the branch (refused inputs left out), with `origin`. The
    /// branch replay plays back on its own, to the same state hash.
    pub fn record_branch(
        &self,
        from: u32,
        until: u32,
        edit: Edit,
        kind: OriginKind,
        slot: Option<u8>,
        note: &str,
        extra_inputs: &[SimInput],
    ) -> Result<(Branch, Vec<u8>), String> {
        let mut frames: Vec<ReplayFrame> = self
            .frames
            .iter()
            .filter(|f| f.tick < from)
            .cloned()
            .collect();
        let mut states: Vec<Option<u64>> = self
            .frames
            .iter()
            .zip(&self.states)
            .filter(|(f, _)| f.tick < from)
            .map(|(_, s)| *s)
            .collect();
        let mut alt = self.at(from)?;
        for i in extra_inputs {
            apply(&mut alt.sim, i)?;
        }
        let mut pending_inputs: Vec<SimInput> = extra_inputs.to_vec();
        let mut alternative = Vec::new();
        let mut diverged_at = None;
        while alt.sim.tick < until {
            let t = alt.sim.tick;
            let mut applied = Vec::new();
            let ev = self.step_inner(&mut alt, edit, false, Some(&mut applied))?;
            pending_inputs.extend(applied);
            frames.push(ReplayFrame {
                tick: t,
                inputs: std::mem::take(&mut pending_inputs),
                cmds: alt.last_cmds.clone(),
            });
            states.push(None);
            alternative.extend(ev.into_iter().map(|e| (t, e)));
            if diverged_at.is_none()
                && self
                    .recorded_hash(alt.sim.tick)
                    .is_none_or(|h| h != state_hash(&alt.sim))
            {
                diverged_at = Some(alt.sim.tick);
            }
        }
        let until_rec = until.min(self.end);
        let mut rec = self.at(from)?;
        let mut recorded = Vec::new();
        while rec.sim.tick < until_rec {
            let t = rec.sim.tick;
            recorded.extend(
                self.step(&mut rec, &mut no_edit, true)?
                    .into_iter()
                    .map(|e| (t, e)),
            );
        }
        let origin = Origin {
            kind,
            parent_digest: self.digest,
            parent_tick: from,
            slot,
            note: note.to_string(),
        };
        let bytes = write_replay(&self.header, Some(&origin), &frames, &states, until)?;
        Ok((
            Branch {
                from,
                until,
                recorded,
                alternative,
                diverged_at,
                end: alt,
            },
            bytes,
        ))
    }

    /// Last tick of the replay (the tick `record::play` reaches).
    pub fn end(&self) -> u32 {
        self.end
    }

    /// Recorded state hash after `tick` (1..=end).
    pub fn recorded_hash(&self, tick: u32) -> Option<u64> {
        tick.checked_sub(1)
            .and_then(|i| self.hashes.get(i as usize))
            .copied()
    }

    /// The recorded match at `tick` (0..=end): nearest keyframe, then the
    /// recorded frames.
    pub fn at(&self, tick: u32) -> Result<Cursor, String> {
        if tick > self.end {
            return Err(format!("tick {tick} après la fin du replay ({})", self.end));
        }
        let k = (tick / self.every) as usize;
        let mut c = self.keys[k.min(self.keys.len() - 1)].clone();
        while c.sim.tick < tick {
            self.step(&mut c, &mut no_edit, true)?;
        }
        Ok(c)
    }

    /// Simulates one tick from `c`: reads the recorded frames of this tick,
    /// lets `edit` change the commands, steps. Returns the tick's events.
    /// `strict`: a refused recorded input is an error (recording) instead of
    /// being counted (branch).
    pub fn step(&self, c: &mut Cursor, edit: Edit, strict: bool) -> Result<Vec<GameEvent>, String> {
        self.step_inner(c, edit, strict, None)
    }

    fn step_inner(
        &self,
        c: &mut Cursor,
        edit: Edit,
        strict: bool,
        mut applied: Option<&mut Vec<SimInput>>,
    ) -> Result<Vec<GameEvent>, String> {
        let tick = c.sim.tick;
        c.last_state_check = None;
        while let Some(f) = self.frames.get(c.next).filter(|f| f.tick <= tick) {
            let index = c.next;
            c.next += 1;
            if f.tick < tick {
                // Only possible for a frame read late: never in a well-formed replay.
                continue;
            }
            for i in &f.inputs {
                match apply(&mut c.sim, i) {
                    Ok(_) => {
                        if let Some(a) = applied.as_deref_mut() {
                            a.push(i.clone());
                        }
                    }
                    Err(e) => {
                        if strict {
                            return Err(format!("tick {tick} : {e}"));
                        }
                        c.refused_inputs += 1;
                    }
                }
            }
            for (slot, cmd) in &f.cmds {
                if let Some(x) = c.cmds.get_mut(*slot as usize) {
                    *x = Some(cmd.clone());
                }
            }
            // The recorded hash is the state right before the step, inputs
            // applied (`Recorder::step_sim`).
            if strict && let Some(Some(h)) = self.states.get(index) {
                c.last_state_check = Some(deep_state_hash(&c.sim) == *h);
            }
        }
        edit(tick, &mut c.cmds);
        c.last_cmds = c
            .cmds
            .iter()
            .enumerate()
            .filter_map(|(i, x)| x.as_ref().map(|x| (i as u8, x.clone())))
            .collect();
        c.sim.step(&mut c.cmds);
        Ok(c.sim.drain().0)
    }

    /// Branches the match at `from` and simulates it until `until` with the
    /// commands edited by `edit`; compares it with the recording.
    pub fn branch(&self, from: u32, until: u32, edit: Edit) -> Result<Branch, String> {
        if from > until {
            return Err(format!("intervalle vide : {from} > {until}"));
        }
        if until > self.end.saturating_add(MAX_BRANCH_TAIL) {
            return Err(format!(
                "branche trop longue : {until} dépasse la fin du replay ({}) de plus de {MAX_BRANCH_TAIL} ticks",
                self.end
            ));
        }
        let until_rec = until.min(self.end);
        let mut rec = self.at(from)?;
        let mut recorded = Vec::new();
        while rec.sim.tick < until_rec {
            let t = rec.sim.tick;
            recorded.extend(
                self.step(&mut rec, &mut no_edit, true)?
                    .into_iter()
                    .map(|e| (t, e)),
            );
        }
        let mut alt = self.at(from)?;
        let mut alternative = Vec::new();
        let mut diverged_at = None;
        while alt.sim.tick < until {
            let t = alt.sim.tick;
            alternative.extend(
                self.step(&mut alt, edit, false)?
                    .into_iter()
                    .map(|e| (t, e)),
            );
            if diverged_at.is_none()
                && self
                    .recorded_hash(alt.sim.tick)
                    .is_none_or(|h| h != state_hash(&alt.sim))
            {
                diverged_at = Some(alt.sim.tick);
            }
        }
        Ok(Branch {
            from,
            until,
            recorded,
            alternative,
            diverged_at,
            end: alt,
        })
    }
}

/// Edit that replaces the commands of one slot on `from..until` by `f(tick)`;
/// `None` from `f` keeps the recorded command. A retry: the player replays the
/// moment while every other player keeps their recorded inputs.
pub fn override_slot(
    slot: u8,
    mut f: impl FnMut(u32) -> Option<UserCmd>,
) -> impl FnMut(u32, &mut [Option<UserCmd>]) {
    move |tick, cmds| {
        if let (Some(cmd), Some(x)) = (f(tick), cmds.get_mut(slot as usize)) {
            *x = Some(cmd);
        }
    }
}
