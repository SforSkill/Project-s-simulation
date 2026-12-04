//! The map and rules a lineup is computed against.

use std::sync::Arc;

use glam::Vec3;
use ps_movement::MovementConfig;
use ps_movement::controller::hull_for;
use ps_physics::world::TraceMask;
use ps_sim::grenades::GrenadeConfig;
use ps_sim::{GameData, Level, SimConfig, SmokeConfig};
use ps_sim_core::{Aabb, TickRate};

use crate::throw::Stance;

/// Everything needed to simulate a throw exactly as the server does.
#[derive(Clone)]
pub struct LineupWorld {
    pub level: Arc<Level>,
    pub grenades: GrenadeConfig,
    pub smoke: SmokeConfig,
    pub movement: MovementConfig,
    /// Seconds per tick (`1 / tick_rate`), as `Sim::dt`.
    pub dt: f64,
    /// Grenades leaving this box are removed (as in `Sim::update_grenades`).
    pub bounds: Aabb,
}

impl LineupWorld {
    pub fn new(level: Arc<Level>, data: &GameData, cfg: &SimConfig) -> Self {
        let bounds = level.def.bounds().expanded(Vec3::splat(512.0));
        Self {
            level,
            grenades: cfg.grenades.clone(),
            smoke: cfg.smoke.clone(),
            movement: data.movement.clone(),
            // Same clock as `Sim::dt` (`TickRate::dt_f64`); `Sim::new` rejects
            // an invalid rate, so the fallback is never used by a real match.
            dt: TickRate::new(cfg.tick_rate)
                .map(|r| r.dt_f64())
                .unwrap_or(1.0 / 128.0),
            bounds,
        }
    }

    /// Eye position for a player standing still on the ground at `feet`.
    pub fn eye(&self, feet: Vec3, stance: Stance) -> Vec3 {
        let h = match stance {
            Stance::Standing => self.movement.eye_height,
            Stance::Crouched => self.movement.duck_eye_height,
        };
        feet + Vec3::Y * h
    }

    pub fn hull(&self, stance: Stance) -> (Vec3, Vec3) {
        hull_for(&self.movement, stance == Stance::Crouched)
    }

    /// The hull fits at `feet` and stands on a floor (at most 2 units below).
    pub fn can_stand(&self, feet: Vec3, stance: Stance) -> bool {
        let (mins, maxs) = self.hull(stance);
        let world = &self.level.world;
        if world.box_in_solid(feet, mins, maxs) {
            return false;
        }
        let down = world.trace_box(feet, feet - Vec3::Y * 2.0, mins, maxs, TraceMask::Players);
        down.hit() && !down.start_solid && down.normal.y > 0.7
    }

    /// The hull at `feet` overlaps solid geometry: no player can be there.
    pub fn in_solid(&self, feet: Vec3, stance: Stance) -> bool {
        let (mins, maxs) = self.hull(stance);
        self.level.world.box_in_solid(feet, mins, maxs)
    }

    /// Drops `p` onto the floor below it (within `max_drop`), if any.
    pub fn snap_to_floor(&self, p: Vec3, stance: Stance, max_drop: f32) -> Option<Vec3> {
        let (mins, maxs) = self.hull(stance);
        let world = &self.level.world;
        let start = p + Vec3::Y * 1.0;
        if world.box_in_solid(start, mins, maxs) {
            return None;
        }
        let tr = world.trace_box(
            start,
            p - Vec3::Y * max_drop,
            mins,
            maxs,
            TraceMask::Players,
        );
        (tr.hit() && !tr.start_solid && tr.normal.y > 0.7).then_some(tr.end)
    }

    /// The position is reachable on foot: close to a node of the navigation
    /// graph, which is flood filled from the spawns.
    pub fn reachable(&self, feet: Vec3) -> bool {
        let nav = &self.level.nav;
        nav.nearest(feet)
            .map(|i| nav.nodes[i as usize].distance(feet) <= nav.cell * 1.5)
            .unwrap_or(false)
    }
}
