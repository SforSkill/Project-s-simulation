//! Shared test scene: a flat floor with walls, a crate and a ledge.
#![allow(dead_code, reason = "each test file uses a subset")]

use std::sync::Arc;

use ps_lineup::LineupWorld;
use ps_physics::map::{BrushDef, MapDef, SpawnDef};
use ps_sim::{GameData, Level, Sim, SimConfig};
use ps_sim_core::{Team, Vec3};

pub fn data() -> Arc<GameData> {
    let dir = ps_sim_core::config::find_data_dir();
    Arc::new(GameData::load(&dir).expect("game data"))
}

pub fn bx(min: (f32, f32, f32), max: (f32, f32, f32), mat: &str) -> BrushDef {
    BrushDef::Box {
        min: Vec3::new(min.0, min.1, min.2),
        max: Vec3::new(max.0, max.1, max.2),
        mat: mat.into(),
        players: true,
        bullets: true,
    }
}

/// Yard: floor, a back wall (z = 200..216) and a side wall (x = -216..-200)
/// meeting in a concave corner at (-200, 0, 200); a wall across the yard at
/// z = -900 (x -400..400, 300 high) to bounce off; a crate at (600, 0, -300).
pub fn yard() -> MapDef {
    MapDef {
        name: "test_yard".into(),
        display_name: "Yard".into(),
        version: 1,
        modes: vec!["training".into()],
        brushes: vec![
            bx((-3000.0, -32.0, -3000.0), (3000.0, 0.0, 3000.0), "concrete"),
            bx((-216.0, 0.0, 200.0), (400.0, 256.0, 216.0), "concrete"),
            bx((-216.0, 0.0, -200.0), (-200.0, 256.0, 216.0), "concrete"),
            bx((-400.0, 0.0, -916.0), (400.0, 300.0, -900.0), "concrete"),
            bx((560.0, 0.0, -340.0), (640.0, 64.0, -260.0), "wood"),
        ],
        spawns: vec![
            SpawnDef {
                team: Team::Attack,
                pos: Vec3::new(0.0, 1.0, 0.0),
                yaw: 0.0,
            },
            SpawnDef {
                team: Team::Defense,
                pos: Vec3::new(0.0, 1.0, -600.0),
                yaw: 180.0,
            },
        ],
        dm_spawns: vec![],
        bomb_sites: vec![],
        buy_zones: vec![],
        targets: vec![],
        labels: vec![],
        bounds_min: Vec3::new(-3000.0, -64.0, -3000.0),
        bounds_max: Vec3::new(3000.0, 1024.0, 3000.0),
        sky_color: [0.5, 0.6, 0.7],
    }
}

pub fn level(def: MapDef, d: &GameData) -> Arc<Level> {
    Arc::new(Level::build(def, &d.materials, &d.movement).expect("level"))
}

pub fn world_and_sim(def: MapDef) -> (LineupWorld, Sim) {
    let d = data();
    let lvl = level(def, &d);
    let cfg = SimConfig::default();
    let rules = d.rules_profile("training").expect("profile");
    let world = LineupWorld::new(lvl.clone(), &d, &cfg);
    let sim = Sim::new(d, lvl, rules, cfg, 42).expect("sim");
    (world, sim)
}
