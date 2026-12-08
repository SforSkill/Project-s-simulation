//! `ps-lineup`: the lineup engine from the command line.
//!
//! JSON in, JSON out, the same code as the server and the browser. Meant for
//! the site's jobs (revalidation after a patch, pre-generation for a new map,
//! search from a replay), the render pipeline (video plans, render checks)
//! and benchmarks. Never run on a competitive server: it is CPU heavy.
//!
//! ```text
//! ps-lineup search      --content DIR --map M --request req.json [--records]
//! ps-lineup revalidate  --content DIR --records recs.json [--trials N] [--replace BUDGET]
//! ps-lineup pregenerate --content DIR --map M [--kinds smoke,flash,molotov,he] [--budget N]
//! ps-lineup replay      --content DIR --replay file.psr [--slot N]
//! ps-lineup anchors     --content DIR --map M [--stance standing|crouched]
//! ps-lineup video-plan  --content DIR --record rec.json [--fps 30] [--cut full|short]
//! ps-lineup video-check --content DIR --record rec.json
//! ps-lineup vision      --content DIR --record rec.json --capture a.png[,b.png…]
//! ps-lineup bench       --content DIR [--maps a,b] [--budget N]
//! ```

mod replay;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use glam::Vec3;
use ps_lineup::anchors::{crosshair_anchors, position_anchors};
use ps_lineup::export::{
    LineupRecord, ValidationStatus, pregeneration_targets, replacement_request, revalidate_report,
};
use ps_lineup::search::{SearchRequest, search};
use ps_lineup::video::{Cut, plan_in};
use ps_lineup::vision::{Gray, check, project, stability};
use ps_lineup::{LineupWorld, SearchMode, Stance, Target};
use ps_sim::{GameData, Level, SimConfig};
use ps_weapons::GrenadeKind;
use serde_json::{Value, json};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn need(args: &[String], name: &str) -> Result<String, String> {
    arg(args, name).ok_or_else(|| format!("{name} manquant"))
}

fn read(p: &str) -> Result<String, String> {
    std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))
}

fn data(args: &[String]) -> Result<Arc<GameData>, String> {
    let dir = arg(args, "--content")
        .map(PathBuf::from)
        .unwrap_or_else(ps_sim_core::config::find_data_dir);
    Ok(Arc::new(GameData::load(&dir)?))
}

fn world(d: &GameData, map: &str) -> Result<LineupWorld, String> {
    let def = d
        .maps
        .get(map)
        .ok_or_else(|| format!("carte inconnue {map}"))?
        .clone();
    let level = Arc::new(Level::build(def, &d.materials, &d.movement).map_err(|e| e.to_string())?);
    Ok(LineupWorld::new(level, d, &SimConfig::default()))
}

fn out(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn kinds(s: &str) -> Result<Vec<GrenadeKind>, String> {
    s.split(',')
        .map(|k| match k.trim() {
            "smoke" => Ok(GrenadeKind::Smoke),
            "flash" => Ok(GrenadeKind::Flash),
            "molotov" => Ok(GrenadeKind::Molotov),
            "he" => Ok(GrenadeKind::He),
            o => Err(format!("grenade inconnue {o}")),
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).cloned().unwrap_or_default();
    let r = match cmd.as_str() {
        "search" => cmd_search(&args),
        "revalidate" => cmd_revalidate(&args),
        "pregenerate" => cmd_pregenerate(&args),
        "replay" => replay::cmd_replay(&args),
        "anchors" => cmd_anchors(&args),
        "video-plan" => cmd_video_plan(&args),
        "video-check" => cmd_video_check(&args),
        "vision" => cmd_vision(&args),
        "bench" => cmd_bench(&args),
        _ => Err(
            "usage : ps-lineup search|revalidate|pregenerate|replay|anchors|video-plan|video-check|vision|bench (voir l'aide en tête de main.rs)"
                .into(),
        ),
    };
    if let Err(e) = r {
        eprintln!("ps-lineup : {e}");
        std::process::exit(1);
    }
}

fn cmd_search(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let w = world(&d, &need(args, "--map")?)?;
    let req = request(&read(&need(args, "--request")?)?)?;
    req.validate()?;
    let t = Instant::now();
    let res = search(&w, &req, &AtomicBool::new(false), &|p| {
        eprintln!(
            "{:?} : {} simulations, {} départs, {} valides",
            p.stage, p.evaluated, p.starts, p.valid
        );
    });
    let records: Vec<LineupRecord> = if flag(args, "--records") {
        res.solutions
            .iter()
            .map(|s| LineupRecord::from_solution(&w, &req.target, s))
            .collect()
    } else {
        Vec::new()
    };
    out(&json!({
        "elapsed_ms": t.elapsed().as_millis() as u64,
        "result": res,
        "records": records,
    }));
    Ok(())
}

/// A request where only `kind`, `target` and `mode` are required: the other
/// fields take the defaults of `SearchRequest::new`.
fn request(text: &str) -> Result<SearchRequest, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let field = |k: &str| {
        v.get(k)
            .cloned()
            .ok_or_else(|| format!("champ {k} manquant"))
    };
    let base = SearchRequest::new(
        serde_json::from_value(field("kind")?).map_err(|e| format!("kind : {e}"))?,
        serde_json::from_value(field("target")?).map_err(|e| format!("target : {e}"))?,
        serde_json::from_value(field("mode")?).map_err(|e| format!("mode : {e}"))?,
    );
    let mut merged = serde_json::to_value(&base).map_err(|e| e.to_string())?;
    if let (Some(m), Some(o)) = (merged.as_object_mut(), v.as_object()) {
        for (k, x) in o {
            m.insert(k.clone(), x.clone());
        }
    }
    serde_json::from_value(merged).map_err(|e| e.to_string())
}

/// Revalidates saved records against the current content. Incompatible or
/// to-revalidate lineups get replacement proposals when `--replace` is given.
fn cmd_revalidate(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let recs: Vec<LineupRecord> =
        serde_json::from_str(&read(&need(args, "--records")?)?).map_err(|e| e.to_string())?;
    let trials: u32 = arg(args, "--trials")
        .and_then(|t| t.parse().ok())
        .unwrap_or(128);
    let replace: Option<u64> = arg(args, "--replace").and_then(|b| b.parse().ok());
    let mut worlds: std::collections::HashMap<String, LineupWorld> = Default::default();
    let mut reports = Vec::new();
    for rec in &recs {
        if !worlds.contains_key(&rec.deps.map) {
            match world(&d, &rec.deps.map) {
                Ok(w) => {
                    worlds.insert(rec.deps.map.clone(), w);
                }
                Err(e) => {
                    reports.push(json!({
                        "id": rec.id, "status": ValidationStatus::Incompatible,
                        "reasons": [format!("carte absente du contenu : {e}")],
                    }));
                    continue;
                }
            }
        }
        let w = &worlds[&rec.deps.map];
        let report = revalidate_report(w, rec, trials);
        let mut replacements = Vec::new();
        if let Some(budget) = replace
            && matches!(
                report.status,
                ValidationStatus::Incompatible | ValidationStatus::ToRevalidate
            )
        {
            for req in replacement_request(rec, budget) {
                let r = search(w, &req, &AtomicBool::new(false), &|_| {});
                replacements.extend(
                    r.solutions
                        .iter()
                        .take(3)
                        .map(|s| LineupRecord::from_solution(w, &rec.target, s)),
                );
            }
        }
        reports.push(json!({ "report": report, "replacements": replacements }));
    }
    out(&json!({ "reports": reports }));
    Ok(())
}

/// Lineups for a new map, for the map designers to review: never published
/// as such (status `draft` on the site).
fn cmd_pregenerate(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let map = need(args, "--map")?;
    let w = world(&d, &map)?;
    let ks = kinds(&arg(args, "--kinds").unwrap_or_else(|| "smoke,flash,molotov".into()))?;
    let budget: u64 = arg(args, "--budget")
        .and_then(|b| b.parse().ok())
        .unwrap_or(150_000);
    let max_targets: usize = arg(args, "--max-targets")
        .and_then(|b| b.parse().ok())
        .unwrap_or(usize::MAX);
    let mut drafts = Vec::new();
    let t = Instant::now();
    for (name, target) in pregeneration_targets(&w).into_iter().take(max_targets) {
        for &kind in &ks {
            // A zone is for smokes (coverage); points for the others.
            let target = match (kind, target) {
                (GrenadeKind::Smoke, t) => t,
                (_, Target::Area { min, max, .. }) => Target::Point {
                    pos: (min + max) * 0.5,
                    radius: ((max - min) * Vec3::new(1.0, 0.0, 1.0)).length() * 0.5,
                },
                (_, t) => t,
            };
            let mut req = SearchRequest::new(
                kind,
                target,
                SearchMode::Inverse {
                    max_distance: 1800.0,
                },
            );
            req.anchored_only = false;
            req.budget = budget;
            req.max_solutions = 3;
            req.max_positions = 96;
            req.profile = Some(ps_lineup::score::Profile::Reproducible);
            let r = search(&w, &req, &AtomicBool::new(false), &|_| {});
            for s in &r.solutions {
                drafts.push(json!({
                    "target_name": name,
                    "record": LineupRecord::from_solution(&w, &target, s),
                }));
            }
            eprintln!(
                "{name} {kind:?} : {} solution(s), {} simulations",
                r.solutions.len(),
                r.evaluated
            );
        }
    }
    out(&json!({
        "map": map,
        "elapsed_ms": t.elapsed().as_millis() as u64,
        "drafts": drafts,
    }));
    Ok(())
}

fn cmd_anchors(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let map = need(args, "--map")?;
    let w = world(&d, &map)?;
    let stance = match arg(args, "--stance").as_deref() {
        Some("crouched") => Stance::Crouched,
        _ => Stance::Standing,
    };
    let b = w.level.def.bounds();
    let a = position_anchors(&w, b.min, b.max, stance, 32.0, 20_000);
    let mut by_kind: std::collections::BTreeMap<String, usize> = Default::default();
    for x in &a {
        *by_kind.entry(format!("{:?}", x.kind)).or_default() += 1;
    }
    let landmarks = ps_lineup::anchors::candidates(&w);
    let mut lk: std::collections::BTreeMap<String, usize> = Default::default();
    for x in landmarks {
        *lk.entry(format!("{:?}", x.kind)).or_default() += 1;
    }
    out(&json!({
        "map": map,
        "version": w.level.def.version,
        "position_anchors": a.len(),
        "position_by_kind": by_kind,
        "landmark_candidates": landmarks.len(),
        "landmark_by_kind": lk,
        "positions": a,
    }));
    Ok(())
}

fn load_record(args: &[String]) -> Result<LineupRecord, String> {
    serde_json::from_str(&read(&need(args, "--record")?)?).map_err(|e| e.to_string())
}

fn cmd_video_plan(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let rec = load_record(args)?;
    let fps: u32 = arg(args, "--fps")
        .and_then(|f| f.parse().ok())
        .unwrap_or(30);
    let cut = match arg(args, "--cut").as_deref() {
        Some("short") => Cut::Short,
        _ => Cut::Full,
    };
    let eye = match rec.spec.stance {
        Stance::Standing => d.movement.eye_height,
        Stance::Crouched => d.movement.duck_eye_height,
    };
    let w = world(&d, &rec.deps.map)?;
    let p = plan_in(&w, &rec, eye, fps, cut);
    out(&serde_json::to_value(&p).map_err(|e| e.to_string())?);
    Ok(())
}

/// Physical fidelity of a video: the plan's grenade path must be the one a
/// full server simulation (`Sim`, a player pressing the buttons) produces.
fn cmd_video_check(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let rec = load_record(args)?;
    let w = world(&d, &rec.deps.map)?;
    let native = replay::native_throw(&d, &w, &rec.spec)?;
    let lineup = ps_lineup::throw::simulate_at(&w, &rec.spec, native.2, true);
    let same_path = native.0.len() <= lineup.points.len().saturating_sub(1)
        && native.0[..] == lineup.points[1..=native.0.len()];
    let stored_end_ok = rec.end.distance(lineup.end) <= 0.01;
    let native_end = native.1;
    out(&json!({
        "id": rec.id,
        "native_ticks": native.0.len(),
        "same_path_bit_for_bit": same_path,
        "native_end": native_end,
        "lineup_end": lineup.end,
        "record_end_matches": stored_end_ok,
        "ok": same_path && stored_end_ok,
    }));
    Ok(())
}

fn load_png(path: &Path) -> Result<Gray, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(f));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("PNG trop grande")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let ch = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => return Err("PNG RGB ou RGBA attendue".into()),
    };
    Gray::from_srgb8(info.width as usize, info.height as usize, &buf, ch)
        .ok_or_else(|| "PNG illisible".to_string())
}

/// Visual check of the record's aim landmark on real renders: the first
/// capture is the reference (game resolution, shadows on); the others
/// (other resolutions, shadows off) give the stability.
fn cmd_vision(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let rec = load_record(args)?;
    let captures: Vec<PathBuf> = need(args, "--capture")?
        .split(',')
        .map(PathBuf::from)
        .collect();
    let x = rec
        .crosshair
        .as_ref()
        .ok_or("ce lineup n'a pas de repère de visée")?;
    let eye = rec.spec.feet
        + Vec3::Y
            * match rec.spec.stance {
                Stance::Standing => d.movement.eye_height,
                Stance::Crouched => d.movement.duck_eye_height,
            };
    // Captures are taken aiming at the landmark itself (setang = its view).
    let vfov = ps_lineup::anchors::vertical_fov_deg(ps_lineup::anchors::GAME_FOV_43);
    let mut results = Vec::new();
    let mut first: Option<(Gray, (f32, f32))> = None;
    for c in &captures {
        let g = load_png(c)?;
        let px = project(
            eye,
            x.anchor.view,
            x.anchor.point,
            vfov,
            g.w as u32,
            g.h as u32,
        )
        .ok_or("repère derrière la caméra")?;
        let v = check(&g, px.0, px.1);
        let stab = first.as_ref().map(|(g0, p0)| {
            // Same view, other resolution: compare at the same relative spot.
            let sx = g0.w as f32 / g.w as f32;
            let sy = g0.h as f32 / g.h as f32;
            let scaled = if (sx - 1.0).abs() < 1e-3 && (sy - 1.0).abs() < 1e-3 {
                g.clone()
            } else {
                resample(&g, g0.w, g0.h)
            };
            stability(g0, *p0, &scaled, (px.0 * sx, px.1 * sy))
        });
        results.push(json!({
            "capture": c.display().to_string(),
            "size": [g.w, g.h],
            "pixel": [px.0, px.1],
            "check": v,
            "stability_vs_first": stab,
        }));
        if first.is_none() {
            first = Some((g, px));
        }
    }
    out(&json!({ "id": rec.id, "landmark": x.anchor.point, "results": results }));
    Ok(())
}

fn resample(g: &Gray, w: usize, h: usize) -> Gray {
    let mut o = Gray::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let sx = (x as f32 + 0.5) * g.w as f32 / w as f32 - 0.5;
            let sy = (y as f32 + 0.5) * g.h as f32 / h as f32 - 0.5;
            o.px[y * w + x] = g.at(sx.round() as isize, sy.round() as isize);
        }
    }
    o
}

/// Measured performance: per map, one zone search around the attackers'
/// spawn towards the first bomb site (or the map centre).
fn cmd_bench(args: &[String]) -> Result<(), String> {
    let d = data(args)?;
    let maps: Vec<String> = match arg(args, "--maps") {
        Some(m) => m.split(',').map(str::to_string).collect(),
        None => d.maps.keys().cloned().collect(),
    };
    let budget: u64 = arg(args, "--budget")
        .and_then(|b| b.parse().ok())
        .unwrap_or(200_000);
    let threads: usize = arg(args, "--threads")
        .and_then(|b| b.parse().ok())
        .unwrap_or(0);
    let mut rows = Vec::new();
    for m in maps {
        let w = world(&d, &m)?;
        let t0 = Instant::now();
        let cands = ps_lineup::anchors::candidates(&w).len();
        let landmarks_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let def = &w.level.def;
        // Landing in the middle of the first bomb site (or of the map).
        let target = pregeneration_targets(&w)
            .into_iter()
            .map(|(_, t)| t)
            .next()
            .unwrap_or_else(|| {
                let b = def.bounds();
                Target::Point {
                    pos: (b.min + b.max) * 0.5 * Vec3::new(1.0, 0.0, 1.0),
                    radius: 128.0,
                }
            });
        let mut req = SearchRequest::new(
            GrenadeKind::Smoke,
            target,
            SearchMode::Inverse {
                max_distance: 1800.0,
            },
        );
        req.budget = budget;
        req.threads = threads;
        req.max_positions = 64;
        let t = Instant::now();
        let r = search(&w, &req, &AtomicBool::new(false), &|_| {});
        let s = t.elapsed().as_secs_f64();
        let anchored = r
            .solutions
            .iter()
            .filter(|s| {
                s.position.kind != ps_lineup::PositionAnchorKind::Free
                    && s.crosshair.as_ref().is_some_and(|x| x.offset_deg < 0.05)
            })
            .count();
        let eye = w.eye(def.spawns[0].pos, Stance::Standing);
        let t1 = Instant::now();
        let lm = crosshair_anchors(&w, eye, 2500.0).len();
        rows.push(json!({
            "map": m,
            "landmark_candidates": cands,
            "landmark_candidates_ms": landmarks_ms,
            "visible_landmarks_from_spawn": lm,
            "visible_landmarks_ms": t1.elapsed().as_secs_f64() * 1000.0,
            "search_s": s,
            "simulations": r.evaluated,
            "simulations_per_s": r.evaluated as f64 / s.max(1e-9),
            "cache_hits": r.cache_hits,
            "starts": r.starts,
            "rejected_starts": r.rejected,
            "solutions": r.solutions.len(),
            "fully_anchored_solutions": anchored,
            "best_quality": r.solutions.first().map(|s| s.scores.quality),
            "best_robustness_rate": r.solutions.first().map(|s| s.robustness.rate),
        }));
    }
    out(&json!({
        "threads": if threads == 0 {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
        } else {
            threads
        },
        "budget": budget,
        "maps": rows,
    }));
    Ok(())
}
