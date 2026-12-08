//! Measures the lineup engine on a shipped map.
//!
//! ```sh
//! PS_CONTENT_DIR=../Project-s-content cargo run --release -p ps-lineup --example lineup_bench -- ps_citadel
//! ```
//!
//! Throws a smoke from around the attack spawn to the first bomb site and
//! prints throughput, timings and the best lineups. Numbers depend on the
//! machine: record them with the CPU in docs/lineup-engine.md.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use ps_lineup::anchors::{crosshair_anchors, position_anchors};
use ps_lineup::search::search;
use ps_lineup::throw::simulate_end;
use ps_lineup::{LineupWorld, SearchMode, SearchRequest, Stance, Target, ThrowMode, ThrowSpec};
use ps_sim::{GameData, Level, SimConfig};
use ps_sim_core::{Team, Vec3, ViewAngles};
use ps_weapons::GrenadeKind;

fn main() {
    let map = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "ps_citadel".into());
    let data = Arc::new(GameData::load(&ps_sim_core::config::find_data_dir()).expect("game data"));
    let def = data.maps.get(&map).expect("unknown map").clone();
    let t = Instant::now();
    let level = Arc::new(Level::build(def, &data.materials, &data.movement).expect("level"));
    let world = LineupWorld::new(level.clone(), &data, &SimConfig::default());
    println!(
        "map {map}: {} brushes, {} nav nodes, level build {} ms",
        level.world.brushes.len(),
        level.nav.len(),
        t.elapsed().as_millis()
    );

    let spawn = level
        .def
        .spawns
        .iter()
        .find(|s| s.team == Team::Attack)
        .expect("attack spawn")
        .pos;
    let site = level.def.bomb_sites.first().expect("bomb site");
    let site_c = (site.min + site.max) * 0.5;

    // Raw throughput: a fan of throws from the spawn.
    let feet = world
        .snap_to_floor(spawn + Vec3::Y * 16.0, Stance::Standing, 64.0)
        .expect("spawn floor");
    let n = 20_000;
    let t = Instant::now();
    let mut ticks = 0usize;
    for i in 0..n {
        let spec = ThrowSpec {
            kind: GrenadeKind::Smoke,
            feet,
            view: ViewAngles::new(-30.0 + (i % 100) as f32, (i / 100) as f32 * 1.8),
            stance: Stance::Standing,
            mode: ThrowMode::Full,
            motion: Default::default(),
        };
        ticks += (simulate_end(&world, &spec).flight_time / world.dt as f32) as usize;
    }
    let s = t.elapsed().as_secs_f64();
    println!(
        "simulate: {n} throws in {:.2} s = {:.0} throws/s on one thread ({:.0} ticks per throw)",
        s,
        n as f64 / s,
        ticks as f64 / n as f64
    );

    // Search zone: around the walkable spot closest to 1000 units from the site
    // (a smoke rolls far: beyond ~2000 units nothing reaches the site).
    println!("spawn -> site: {:.0} units", spawn.distance(site_c));
    let from = level
        .nav
        .nodes
        .iter()
        .copied()
        .min_by(|a, b| {
            (a.distance(site_c) - 1000.0)
                .abs()
                .total_cmp(&(b.distance(site_c) - 1000.0).abs())
        })
        .expect("nav nodes");
    let zone_min = from - Vec3::new(256.0, 64.0, 256.0);
    let zone_max = from + Vec3::new(256.0, 64.0, 256.0);
    let t = Instant::now();
    let pa = position_anchors(&world, zone_min, zone_max, Stance::Standing, 32.0, 400);
    println!(
        "position anchors: {} in {} ms",
        pa.len(),
        t.elapsed().as_millis()
    );
    let t = Instant::now();
    let ca = crosshair_anchors(&world, world.eye(feet, Stance::Standing), 2500.0);
    println!(
        "crosshair anchors from spawn: {} in {} ms",
        ca.len(),
        t.elapsed().as_millis()
    );

    for anchored in [false, true] {
        let mut req = SearchRequest::new(
            GrenadeKind::Smoke,
            Target::Area {
                min: site_c - Vec3::new(128.0, 0.0, 128.0),
                max: site_c + Vec3::new(128.0, 112.0, 128.0),
                min_coverage: 0.3,
            },
            SearchMode::Zone {
                min: zone_min,
                max: zone_max,
            },
        );
        req.anchored_only = anchored;
        req.budget = 400_000;
        let t = Instant::now();
        let r = search(&world, &req, &AtomicBool::new(false), &|p| {
            println!(
                "  {:?}: {} sims, {} valid, {} ms",
                p.stage, p.evaluated, p.valid, p.elapsed_ms
            );
        });
        let s = t.elapsed().as_secs_f64();
        println!(
            "search (anchored_only = {anchored}): {} starts, {} sims in {:.2} s ({:.0}/s, {} threads), {} solutions, budget exhausted: {}",
            r.starts,
            r.evaluated,
            s,
            r.evaluated as f64 / s,
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
            r.solutions.len(),
            r.budget_exhausted
        );
        for (i, sol) in r.solutions.iter().take(5).enumerate() {
            println!(
                "  #{i} q={:.2} effect={:.2} rob={:.2} [{:.2}..{:.2}, n={}] pos={:?}({:.1}) xhair={} mode={:?} pareto={}",
                sol.scores.quality,
                sol.scores.effect,
                sol.robustness.rate,
                sol.robustness.ci_low,
                sol.robustness.ci_high,
                sol.robustness.trials,
                sol.position.kind,
                sol.scores.position,
                sol.crosshair
                    .as_ref()
                    .map(|x| format!("{:.2}°", x.offset_deg))
                    .unwrap_or_else(|| "-".into()),
                sol.spec.mode,
                sol.pareto
            );
        }
    }
}
