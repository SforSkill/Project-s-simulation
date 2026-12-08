//! The lineup engine (`ps-lineup`) for the browser.
//!
//! Same code as the native engine, compiled to `wasm32-unknown-unknown`: no
//! second physics. The interface is JSON in, JSON out, through one shared
//! buffer, so the page needs no generated glue (see `js/ps-lineup.mjs`):
//!
//! 1. `ps_buffer(len)` returns a pointer to `len` bytes; the page writes the
//!    UTF-8 JSON request there;
//! 2. `ps_call(op)` runs operation `op` ([`Op`]) and returns 0 on success, 1 on
//!    error;
//! 3. `ps_output_ptr()` / `ps_output_len()` give the JSON answer (or
//!    `{"error": "..."}`).
//!
//! The browser has one thread: searches run with `threads = 1`, and
//! `SearchResult::elapsed_ms` is 0 (no clock in `wasm32-unknown-unknown`).
//! [`Engine`] is the same API for native callers and tests.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ps_lineup::export::{LineupRecord, revalidate};
use ps_lineup::search::SearchRequest;
use ps_lineup::throw::simulate;
use ps_lineup::{LineupWorld, Solution, Target, ThrowSpec};
use ps_sim::{DataSources, GameData, Level, SimConfig};
use serde::{Deserialize, Serialize};

/// Operations of `ps_call`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Op {
    /// [`InitRequest`] → [`InitAnswer`].
    Init = 0,
    /// [`ThrowSpec`] → `Trajectory`.
    Simulate = 1,
    /// [`SearchRequest`] → `SearchResult`.
    Search = 2,
    /// [`RecordRequest`] → [`LineupRecord`] (with `commands`).
    Record = 3,
    /// [`LineupRecord`] → `ValidationStatus`.
    Revalidate = 4,
    /// [`FloorRequest`] → [`FloorAnswer`]: the floor under a point of the 2D
    /// plan, so that a page can turn a click into a 3D target or zone.
    Floor = 5,
    /// [`SensitivityRequest`] → `Sensitivity` (tolerances of one lineup).
    Sensitivity = 6,
    /// [`AnchorsRequest`] → [`AnchorsAnswer`] (position and aim landmarks).
    Anchors = 7,
    /// [`ReportRequest`] → `RevalidationReport` (after a patch).
    Report = 8,
    /// [`SimilarityRequest`] → [`SimilarityAnswer`] (near-duplicates).
    Similarity = 9,
    /// [`ToleranceRequest`] → `ToleranceMap` (valid aims around a lineup).
    Tolerance = 10,
    /// [`CalloutsRequest`] → [`CalloutsAnswer`]: the map's callouts (map
    /// labels) with their floor, for selection by callout.
    Callouts = 11,
}

impl Op {
    pub fn from_u32(op: u32) -> Option<Op> {
        Some(match op {
            0 => Op::Init,
            1 => Op::Simulate,
            2 => Op::Search,
            3 => Op::Record,
            4 => Op::Revalidate,
            5 => Op::Floor,
            6 => Op::Sensitivity,
            7 => Op::Anchors,
            8 => Op::Report,
            9 => Op::Similarity,
            10 => Op::Tolerance,
            11 => Op::Callouts,
            _ => return None,
        })
    }
}

/// Data files' texts (from `Project-s-content`) and the map to load.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitRequest {
    pub weapons: String,
    pub materials: String,
    pub movement: String,
    pub rules: String,
    /// `[label, RON text]` per map. `map` is enough to simulate; give every
    /// map of the content version for `data_fingerprint` to match the game's.
    pub maps: Vec<(String, String)>,
    pub map: String,
}

impl InitRequest {
    /// Reads the data files under `dir` (`configs/`, every `maps/*.ron`, so
    /// that `data_fingerprint` matches the game's): what the page downloads.
    /// Native only (tests, reference answers).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_dir(dir: &std::path::Path, map: &str) -> Result<InitRequest, String> {
        let read = |p: std::path::PathBuf| {
            std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))
        };
        let cfg = dir.join("configs");
        Ok(InitRequest {
            weapons: read(cfg.join("weapons.toml"))?,
            materials: read(cfg.join("materials.toml"))?,
            movement: read(cfg.join("movement.toml"))?,
            rules: read(cfg.join("rules.toml"))?,
            maps: {
                let mdir = dir.join("maps");
                let mut paths: Vec<_> = std::fs::read_dir(&mdir)
                    .map_err(|e| format!("{}: {e}", mdir.display()))?
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("ron"))
                    .collect();
                paths.sort();
                let mut maps = Vec::new();
                for p in paths {
                    let label = p.file_name().map(|n| n.to_string_lossy().into_owned());
                    maps.push((label.unwrap_or_default(), read(p)?));
                }
                maps
            },
            map: map.to_string(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitAnswer {
    pub map: String,
    /// `GameData::fingerprint` of the data given, in hexadecimal (a JSON
    /// number loses 64-bit precision in JavaScript). Equal to the game's when
    /// every map was given.
    pub data_fingerprint: String,
    /// Dependencies a saved lineup records (map, hashes, simulation version).
    pub deps: ps_lineup::LineupDeps,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecordRequest {
    pub target: Target,
    pub solution: Solution,
}

/// A saved lineup and the console block that reproduces it in training.
#[derive(Debug, Clone, Serialize)]
pub struct RecordAnswer {
    pub record: LineupRecord,
    pub commands: String,
}

/// A point of the plan (`x`, `z`) and, optionally, the height to look down
/// from (default: the top of the map, i.e. the highest floor).
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct FloorRequest {
    pub x: f32,
    pub z: f32,
    #[serde(default)]
    pub from_y: Option<f32>,
}

/// Feet height of a standing player on the floor found, and whether that
/// spot is reachable on foot. `y` is `None` when there is no floor (inside a
/// wall, outside the map).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct FloorAnswer {
    pub y: Option<f32>,
    pub reachable: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SensitivityRequest {
    pub spec: ThrowSpec,
    pub target: Target,
    #[serde(default)]
    pub model: Option<ps_lineup::ErrorModel>,
    #[serde(default = "default_trials")]
    pub trials: u32,
    #[serde(default)]
    pub seed: u64,
}

fn default_trials() -> u32 {
    64
}

#[derive(Debug, Clone, Deserialize)]
pub struct AnchorsRequest {
    pub min: glam::Vec3,
    pub max: glam::Vec3,
    pub stance: ps_lineup::Stance,
    /// Aim landmarks seen from this eye, if given.
    #[serde(default)]
    pub eye: Option<glam::Vec3>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnchorsAnswer {
    pub map: String,
    pub map_version: u32,
    pub positions: Vec<ps_lineup::PositionAnchor>,
    pub crosshair: Vec<ps_lineup::CrosshairAnchor>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReportRequest {
    pub record: LineupRecord,
    #[serde(default)]
    pub trials: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SimilarityRequest {
    pub a: LineupRecord,
    pub b: LineupRecord,
}

#[derive(Debug, Clone, Serialize)]
pub struct SimilarityAnswer {
    pub similarity: ps_lineup::export::Similarity,
    pub verdict: ps_lineup::export::DupVerdict,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToleranceRequest {
    pub spec: ThrowSpec,
    pub target: Target,
    pub range_deg: f32,
    pub step_deg: f32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CalloutsRequest {}

#[derive(Debug, Clone, Serialize)]
pub struct Callout {
    pub name: String,
    pub pos: glam::Vec3,
    /// Feet height of a player standing at the callout, if there is a floor.
    pub floor: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CalloutsAnswer {
    pub callouts: Vec<Callout>,
}

/// A loaded map, ready to simulate. Keeps the simulations of past searches
/// ([`ps_lineup::search::EvalCache`]): a search repeated with other weights or
/// a larger budget reuses every throw already simulated.
pub struct Engine {
    world: LineupWorld,
    cache: ps_lineup::search::EvalCache,
}

fn json<T: Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

fn parse<'a, T: Deserialize<'a>>(s: &'a str) -> Result<T, String> {
    serde_json::from_str(s).map_err(|e| format!("requête JSON invalide : {e}"))
}

impl Engine {
    /// Parses the data, builds the map, as the server does at map load.
    pub fn init(req: &InitRequest) -> Result<(Engine, InitAnswer), String> {
        let maps: Vec<(&str, &str)> = req
            .maps
            .iter()
            .map(|(l, t)| (l.as_str(), t.as_str()))
            .collect();
        let data = GameData::from_sources(&DataSources {
            weapons: &req.weapons,
            materials: &req.materials,
            movement: &req.movement,
            rules: &req.rules,
            maps: &maps,
        })?;
        let def = data
            .maps
            .get(&req.map)
            .ok_or_else(|| format!("carte inconnue {}", req.map))?
            .clone();
        let level = Arc::new(
            Level::build(def, &data.materials, &data.movement).map_err(|e| e.to_string())?,
        );
        let world = LineupWorld::new(level, &data, &SimConfig::default());
        let answer = InitAnswer {
            map: req.map.clone(),
            data_fingerprint: format!("{:016x}", data.fingerprint()),
            deps: ps_lineup::LineupDeps::of(&world),
        };
        Ok((
            Engine {
                world,
                cache: ps_lineup::search::EvalCache::new(),
            },
            answer,
        ))
    }

    pub fn world(&self) -> &LineupWorld {
        &self.world
    }

    /// Runs one JSON operation other than `Init`.
    pub fn call(&self, op: Op, input: &str) -> Result<String, String> {
        match op {
            Op::Init => Err("Init se fait par Engine::init".into()),
            Op::Simulate => json(&simulate(&self.world, &parse::<ThrowSpec>(input)?)),
            Op::Search => {
                let mut req: SearchRequest = parse(input)?;
                req.validate()?;
                // One thread in the browser; native callers get the same result
                // (the search is deterministic for a given request).
                req.threads = 1;
                json(&ps_lineup::search::search_with_cache(
                    &self.world,
                    &req,
                    &self.cache,
                    &AtomicBool::new(false),
                    &|_| {},
                ))
            }
            Op::Record => {
                let r: RecordRequest = parse(input)?;
                let record = LineupRecord::from_solution(&self.world, &r.target, &r.solution);
                let commands = record.commands();
                json(&RecordAnswer { record, commands })
            }
            Op::Revalidate => json(&revalidate(&self.world, &parse::<LineupRecord>(input)?)),
            Op::Floor => json(&self.floor(&parse::<FloorRequest>(input)?)?),
            Op::Sensitivity => {
                let r: SensitivityRequest = parse(input)?;
                r.spec.motion.validate()?;
                let model = r.model.unwrap_or_else(|| {
                    ps_lineup::ErrorModel::for_motion(4.0, false, &r.spec.motion)
                });
                model.validate()?;
                if r.trials > 2_000 {
                    return Err("trials dépasse 2000".into());
                }
                json(&ps_lineup::robust::sensitivity(
                    &self.world,
                    &r.spec,
                    &r.target,
                    &model,
                    r.trials,
                    r.seed,
                ))
            }
            Op::Anchors => {
                let r: AnchorsRequest = parse(input)?;
                if !(r.min.is_finite() && r.max.is_finite()) {
                    return Err("zone invalide".into());
                }
                let positions = ps_lineup::anchors::position_anchors(
                    &self.world,
                    r.min,
                    r.max,
                    r.stance,
                    16.0,
                    2_000,
                );
                let crosshair = match r.eye {
                    Some(e) if e.is_finite() => {
                        ps_lineup::anchors::crosshair_anchors(&self.world, e, 2500.0)
                    }
                    _ => Vec::new(),
                };
                let def = &self.world.level.def;
                json(&AnchorsAnswer {
                    map: def.name.clone(),
                    map_version: def.version,
                    positions,
                    crosshair,
                })
            }
            Op::Report => {
                let r: ReportRequest = parse(input)?;
                if r.trials > 2_000 {
                    return Err("trials dépasse 2000".into());
                }
                json(&ps_lineup::export::revalidate_report(
                    &self.world,
                    &r.record,
                    r.trials,
                ))
            }
            Op::Similarity => {
                let r: SimilarityRequest = parse(input)?;
                json(&SimilarityAnswer {
                    similarity: ps_lineup::export::similarity(&r.a, &r.b),
                    verdict: ps_lineup::export::classify(&r.a, &r.b),
                })
            }
            Op::Tolerance => {
                let r: ToleranceRequest = parse(input)?;
                r.spec.motion.validate()?;
                if !(r.step_deg.is_finite()
                    && r.range_deg.is_finite()
                    && r.step_deg >= 0.05
                    && r.range_deg > 0.0
                    && r.range_deg / r.step_deg <= 40.0)
                {
                    return Err("grille invalide (au plus 81 × 81 cases)".into());
                }
                json(&ps_lineup::robust::tolerance_map(
                    &self.world,
                    &r.spec,
                    &r.target,
                    r.range_deg,
                    r.step_deg,
                ))
            }
            Op::Callouts => {
                let _: CalloutsRequest = parse(input)?;
                let callouts = self
                    .world
                    .level
                    .def
                    .labels
                    .iter()
                    .map(|l| Callout {
                        name: l.text.clone(),
                        pos: l.pos,
                        floor: self
                            .world
                            .snap_to_floor(
                                l.pos + glam::Vec3::Y * 64.0,
                                ps_lineup::Stance::Standing,
                                512.0,
                            )
                            .map(|f| f.y),
                    })
                    .collect();
                json(&CalloutsAnswer { callouts })
            }
        }
    }

    /// The floor under (`x`, `z`), looking down from `from_y` or the top of
    /// the map: the highest floor reachable on foot, else the highest floor
    /// (a roof, a box top). Steps down [`FLOOR_STEP`] at a time, so a start
    /// inside a brush (ceiling, roof) does not hide the floors below it.
    pub fn floor(&self, r: &FloorRequest) -> Result<FloorAnswer, String> {
        let def = &self.world.level.def;
        let (top, bottom) = (def.bounds_max.y, def.bounds_min.y);
        let from = r.from_y.unwrap_or(top).min(top);
        if !(r.x.is_finite() && r.z.is_finite() && from.is_finite()) {
            return Err("point invalide".into());
        }
        let mut first = None;
        let mut y = from;
        while y >= bottom {
            let p = glam::Vec3::new(r.x, y, r.z);
            if let Some(f) = self
                .world
                .snap_to_floor(p, ps_lineup::Stance::Standing, FLOOR_STEP)
            {
                if self.world.reachable(f) {
                    return Ok(FloorAnswer {
                        y: Some(f.y),
                        reachable: true,
                    });
                }
                first.get_or_insert(f.y);
            }
            y -= FLOOR_STEP;
        }
        Ok(FloorAnswer {
            y: first,
            reachable: false,
        })
    }
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Runs `op` on the input buffer; stores the answer. Safe Rust: the exported
/// functions below only forward to it.
pub fn dispatch(op: u32) -> u32 {
    // The input is consumed: no second copy of a large request.
    let input = INPUT.with(|b| String::from_utf8(std::mem::take(&mut *b.borrow_mut())));
    let result = match (input, Op::from_u32(op)) {
        (Err(_), _) => Err("la requête n'est pas de l'UTF-8".to_string()),
        (_, None) => Err(format!("opération inconnue {op}")),
        (Ok(s), Some(Op::Init)) => parse::<InitRequest>(&s)
            .and_then(|r| Engine::init(&r))
            .and_then(|(e, a)| {
                ENGINE.with(|g| *g.borrow_mut() = Some(e));
                json(&a)
            }),
        (Ok(s), Some(op)) => ENGINE.with(|g| match g.borrow().as_ref() {
            Some(e) => e.call(op, &s),
            None => Err("moteur non initialisé (appeler Init)".into()),
        }),
    };
    let (code, out) = match result {
        Ok(s) => (0, s),
        Err(e) => (
            1,
            json(&serde_json::json!({ "error": e })).unwrap_or_default(),
        ),
    };
    OUTPUT.with(|o| *o.borrow_mut() = out);
    code
}

/// Resizes the input buffer to `len` zeroed bytes and returns its address.
pub fn buffer(len: usize) -> *mut u8 {
    if len > MAX_INPUT {
        return std::ptr::null_mut();
    }
    INPUT.with(|b| {
        let mut b = b.borrow_mut();
        b.clear();
        b.resize(len, 0);
        b.as_mut_ptr()
    })
}

/// Height scanned per step by [`Engine::floor`].
pub const FLOOR_STEP: f32 = 32.0;

/// Largest request accepted (the game data of all maps fit well under it).
/// `buffer` returns a null pointer past it, instead of trapping on allocation.
pub const MAX_INPUT: usize = 64 << 20;

/// Native hosts and tests: replaces the input buffer (what the page does by
/// writing into the memory `ps_buffer` returned).
pub fn set_input(bytes: &[u8]) {
    INPUT.with(|b| *b.borrow_mut() = bytes.to_vec());
}

/// Native hosts and tests: the last answer.
pub fn output() -> String {
    OUTPUT.with(|o| o.borrow().clone())
}

pub fn output_ptr() -> *const u8 {
    OUTPUT.with(|o| o.borrow().as_ptr())
}

pub fn output_len() -> usize {
    OUTPUT.with(|o| o.borrow().len())
}

/// WebAssembly exports. `no_mangle` is the only reason for `unsafe_code`
/// here: no unsafe block, no pointer is dereferenced on the Rust side (the
/// page writes into the buffer `ps_buffer` returned, through its own view of
/// the linear memory).
#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
mod exports {
    #[unsafe(no_mangle)]
    pub extern "C" fn ps_buffer(len: usize) -> *mut u8 {
        super::buffer(len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ps_call(op: u32) -> u32 {
        super::dispatch(op)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ps_output_ptr() -> *const u8 {
        super::output_ptr()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ps_output_len() -> usize {
        super::output_len()
    }
}
