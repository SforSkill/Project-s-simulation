//! The map and rules a lineup is computed against.

use std::sync::{Arc, OnceLock};

use glam::Vec3;
use ps_movement::MovementConfig;
use ps_movement::controller::hull_for;
use ps_physics::world::TraceMask;
use ps_sim::grenades::GrenadeConfig;
use ps_sim::{GameData, Level, SimConfig, SmokeConfig};
use ps_sim_core::{Aabb, TickRate};
use ps_weapons::GrenadeKind;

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
    /// Speed cap of the player holding each grenade (`WeaponDef::speed`), for
    /// running and jump throws.
    pub carry: Vec<(GrenadeKind, f32)>,
    /// Surface materials (name and render colour of every brush material).
    pub materials: ps_physics::material::MaterialTable,
    /// Landmark candidates of the map (brush corners, seams), computed once.
    pub(crate) landmarks: Arc<OnceLock<Vec<crate::anchors::Candidate>>>,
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
            carry: [
                GrenadeKind::Flash,
                GrenadeKind::Smoke,
                GrenadeKind::Molotov,
                GrenadeKind::He,
            ]
            .into_iter()
            .filter_map(|k| {
                let id = data.catalog.grenade(k)?;
                Some((k, data.catalog.get(id).speed(0)))
            })
            .collect(),
            materials: data.materials.clone(),
            landmarks: Arc::new(OnceLock::new()),
        }
    }

    /// Material name of brush `i` ("" if unknown).
    pub fn material_name(&self, brush: u32) -> &str {
        self.level
            .world
            .brushes
            .get(brush as usize)
            .map_or("", |b| self.materials.get(b.material).name.as_str())
    }

    /// Relative luminance (Rec. 709, linear) of brush `i`'s render colour.
    pub fn luminance(&self, brush: u32) -> f32 {
        self.level
            .world
            .brushes
            .get(brush as usize)
            .map_or(0.0, |b| {
                let c = self.materials.get(b.material).color;
                0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
            })
    }

    /// Walking distance on the navigation graph from the nearest spawn (any
    /// team), units; `None` when no path exists.
    pub fn walk_from_spawn(&self, feet: Vec3) -> Option<f32> {
        self.level
            .def
            .spawns
            .iter()
            .filter_map(|s| {
                let path = self.level.nav.path(s.pos, feet)?;
                Some(path.windows(2).map(|w| w[0].distance(w[1])).sum::<f32>())
            })
            .min_by(f32::total_cmp)
    }

    /// Walking route from the nearest spawn to `feet` (for the videos).
    pub fn route_from_spawn(&self, feet: Vec3) -> Option<Vec<Vec3>> {
        self.level
            .def
            .spawns
            .iter()
            .filter_map(|s| self.level.nav.path(s.pos, feet))
            .min_by(|a, b| {
                let len = |p: &Vec<Vec3>| p.windows(2).map(|w| w[0].distance(w[1])).sum::<f32>();
                len(a).total_cmp(&len(b))
            })
    }

    /// Callout (map label) nearest to `p`, if any.
    pub fn callout(&self, p: Vec3) -> Option<&str> {
        self.level
            .def
            .labels
            .iter()
            .min_by(|a, b| a.pos.distance(p).total_cmp(&b.pos.distance(p)))
            .map(|l| l.text.as_str())
    }

    /// Speed cap with grenade `kind` in hand (250 if the catalogue lacks it,
    /// the `Player::speed_cap` fallback).
    pub fn carry_speed(&self, kind: GrenadeKind) -> f32 {
        self.carry
            .iter()
            .find(|(k, _)| *k == kind)
            .map_or(250.0, |(_, s)| *s)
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

    /// Every floor a player can stand on in the column (`x`, `z`) between
    /// heights `lo_y` and `hi_y`, highest first. Steps down through solids
    /// (a roof clip, a ceiling, the floor slab itself) instead of giving up
    /// at the first one, so whole-map boxes and multi-level maps work.
    pub fn floors(&self, x: f32, z: f32, lo_y: f32, hi_y: f32, stance: Stance) -> Vec<Vec3> {
        let (mins, maxs) = self.hull(stance);
        let world = &self.level.world;
        let mut out = Vec::new();
        let mut y = hi_y + 1.0;
        let step = 32.0;
        while y >= lo_y - 1.0 && out.len() < 16 {
            let p = Vec3::new(x, y, z);
            if world.box_in_solid(p + Vec3::Y, mins, maxs) {
                y -= step;
                continue;
            }
            match self.snap_to_floor(p, stance, y - lo_y + 2.0) {
                Some(f) if f.y >= lo_y - 1.0 => {
                    out.push(f);
                    // Continue under this floor.
                    y = f.y - step;
                }
                _ => break,
            }
        }
        out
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
