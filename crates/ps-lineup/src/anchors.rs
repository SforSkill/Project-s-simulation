//! Landmarks a human can find again, read from the collision geometry.
//!
//! * Position anchors: places where the player's hull is blocked by walls, so
//!   that "back against the wall, then sideways until the crate" lands on the
//!   same spot every time. Found by tracing the real player hull.
//! * Crosshair anchors: convex corners of visible, bullet-blocking brushes, in
//!   direct line of sight from the eye.
//!
//! Nothing is invented: every anchor is a position the movement code accepts
//! or a corner the renderer draws. Texture and decal landmarks need the render
//! assets and are not handled yet (see `docs/lineup-engine.md`).

use glam::Vec3;
use ps_physics::world::TraceMask;
use ps_sim_core::ViewAngles;
use ps_sim_core::math::forward_to_angles;
use serde::{Deserialize, Serialize};

use crate::throw::Stance;
use crate::world::LineupWorld;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionAnchorKind {
    /// Blocked by two perpendicular walls: exact, no judgement needed.
    Corner,
    /// Against one wall, at the place where the wall ends (last contact).
    WallEnd,
    /// No physical reference (fallback, given only when nothing better exists).
    Free,
}

/// Horizontal directions the anchors are built along (world axes).
const AXES: [Vec3; 4] = [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionAnchor {
    /// Stable for a given map geometry: derived from kind and position.
    pub id: String,
    pub kind: PositionAnchorKind,
    pub feet: Vec3,
    pub stance: Stance,
    /// Unit directions from the player into each touching wall.
    pub contacts: Vec<Vec3>,
    /// For a wall end: the direction to slide along the wall to reach it.
    pub slide: Option<Vec3>,
    /// Expected placement error once a player has followed the instructions,
    /// in world units (assumption, to calibrate with human tests).
    pub tolerance: f32,
    /// 0..1 Position Anchor Score (see `docs/lineup-engine.md`).
    pub score: f32,
}

/// One placement instruction, relative to the throw direction, for the UI to word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelDir {
    Front,
    Back,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "step", content = "dir")]
pub enum PlacementStep {
    /// Move in that direction until touching the wall.
    Touch(RelDir),
    /// Slide along the touched wall in that direction until it ends.
    SlideToEnd(RelDir),
    /// Use the coordinates (`setpos`): no physical reference.
    Coordinates,
}

impl PlacementStep {
    /// French wording (the site and the game localize from the structured step).
    pub fn fr(&self) -> String {
        let side = |d: RelDir| match d {
            RelDir::Front => "devant toi",
            RelDir::Back => "derrière toi",
            RelDir::Left => "à ta gauche",
            RelDir::Right => "à ta droite",
        };
        match *self {
            PlacementStep::Touch(RelDir::Back) => {
                "Recule jusqu'à toucher le mur derrière toi.".into()
            }
            PlacementStep::Touch(RelDir::Front) => {
                "Avance jusqu'à toucher le mur devant toi.".into()
            }
            PlacementStep::Touch(d) => {
                format!("Décale-toi jusqu'à toucher l'obstacle {}.", side(d))
            }
            PlacementStep::SlideToEnd(d) => format!(
                "Glisse le long du mur, {}, jusqu'à son extrémité, sans perdre le contact.",
                side(d)
            ),
            PlacementStep::Coordinates => "Place-toi aux coordonnées indiquées (setpos).".into(),
        }
    }
}

fn rel_dir(d: Vec3, view: ViewAngles) -> RelDir {
    let f = view.forward_flat();
    let r = view.right_flat();
    let (df, dr) = (d.dot(f), d.dot(r));
    if df.abs() >= dr.abs() {
        if df >= 0.0 {
            RelDir::Front
        } else {
            RelDir::Back
        }
    } else if dr >= 0.0 {
        RelDir::Right
    } else {
        RelDir::Left
    }
}

impl PositionAnchor {
    /// Steps to reach this anchor, worded relative to the throw direction.
    /// Front/back contacts come first: a player backs into a wall, then slides.
    pub fn steps(&self, view: ViewAngles) -> Vec<PlacementStep> {
        if self.kind == PositionAnchorKind::Free {
            return vec![PlacementStep::Coordinates];
        }
        let mut touches: Vec<RelDir> = self.contacts.iter().map(|&c| rel_dir(c, view)).collect();
        touches.sort_by_key(|d| match d {
            RelDir::Back | RelDir::Front => 0,
            _ => 1,
        });
        let mut out: Vec<PlacementStep> = touches.into_iter().map(PlacementStep::Touch).collect();
        if let Some(s) = self.slide {
            out.push(PlacementStep::SlideToEnd(rel_dir(s, view)));
        }
        out
    }

    /// An anchor-less position (fallback).
    pub fn free(feet: Vec3, stance: Stance) -> Self {
        Self {
            id: anchor_id(PositionAnchorKind::Free, feet),
            kind: PositionAnchorKind::Free,
            feet,
            stance,
            contacts: Vec::new(),
            slide: None,
            tolerance: 12.0,
            score: 0.2,
        }
    }
}

fn anchor_id(kind: PositionAnchorKind, p: Vec3) -> String {
    let k = match kind {
        PositionAnchorKind::Corner => "c",
        PositionAnchorKind::WallEnd => "w",
        PositionAnchorKind::Free => "f",
    };
    format!(
        "{k}:{}:{}:{}",
        p.x.round() as i32,
        p.y.round() as i32,
        p.z.round() as i32
    )
}

/// Moves the hull from `from` along `dir` until a vertical wall stops it within
/// `reach`. Returns the stop position and the brush hit.
fn push_to_wall(
    world: &LineupWorld,
    from: Vec3,
    dir: Vec3,
    reach: f32,
    stance: Stance,
) -> Option<(Vec3, u32)> {
    let (mins, maxs) = world.hull(stance);
    let tr = world
        .level
        .world
        .trace_box(from, from + dir * reach, mins, maxs, TraceMask::Players);
    if tr.start_solid || tr.fraction >= 1.0 || tr.normal.dot(-dir) < 0.9 {
        return None;
    }
    Some((tr.end, tr.brush?))
}

/// Blocked within one unit along `dir`.
fn touching(world: &LineupWorld, feet: Vec3, dir: Vec3, stance: Stance) -> bool {
    push_to_wall(world, feet, dir, 1.0, stance).is_some()
}

/// Position anchors whose feet lie in the box `[min, max]` (y = floor heights to
/// consider). Sampled every `spacing` units, at most `max_samples` samples.
pub fn position_anchors(
    world: &LineupWorld,
    min: Vec3,
    max: Vec3,
    stance: Stance,
    spacing: f32,
    max_samples: usize,
) -> Vec<PositionAnchor> {
    let lo = min.min(max);
    let hi = min.max(max);
    let spacing = spacing.max(4.0);
    let nx = (((hi.x - lo.x) / spacing).ceil() as usize).max(1);
    let nz = (((hi.z - lo.z) / spacing).ceil() as usize).max(1);
    let stride = ((nx * nz) as f32 / max_samples.max(1) as f32)
        .sqrt()
        .ceil()
        .max(1.0) as usize;
    let reach = spacing * 2.0 + world.movement.hull_half_width;
    let drop = (hi.y - lo.y).max(0.0) + 64.0;
    let mut out: Vec<PositionAnchor> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |a: PositionAnchor, out: &mut Vec<PositionAnchor>| {
        let key = (
            (a.feet.x / 2.0).round() as i32,
            (a.feet.y / 2.0).round() as i32,
            (a.feet.z / 2.0).round() as i32,
            a.kind,
        );
        if seen.insert(key) {
            out.push(a);
        }
    };
    for ix in (0..nx).step_by(stride) {
        for iz in (0..nz).step_by(stride) {
            let top = Vec3::new(
                lo.x + (ix as f32 + 0.5) * (hi.x - lo.x) / nx as f32,
                hi.y + 1.0,
                lo.z + (iz as f32 + 0.5) * (hi.z - lo.z) / nz as f32,
            );
            let Some(p) = world.snap_to_floor(top, stance, drop) else {
                continue;
            };
            if p.y < lo.y - 1.0 {
                continue;
            }
            for (i, &a) in AXES.iter().enumerate() {
                let Some((wa, brush)) = push_to_wall(world, p, a, reach, stance) else {
                    continue;
                };
                // Corners: from the first wall, push along each perpendicular axis.
                for &b in AXES.iter().skip(if i < 2 { 2 } else { 0 }).take(2) {
                    if let Some((wb, _)) = push_to_wall(world, wa, b, reach, stance)
                        && touching(world, wb, a, stance)
                        && touching(world, wb, b, stance)
                        && world.can_stand(wb, stance)
                        && in_box(wb, lo, hi)
                    {
                        add(corner(wb, stance, a, b), &mut out);
                    }
                }
                // Wall ends: slide along the wall to where the touched brush ends.
                if let Some(we) = wall_end(world, wa, a, brush, stance, lo, hi) {
                    add(we, &mut out);
                }
            }
        }
    }
    out.retain(|a| world.reachable(a.feet));
    out.sort_by(|x, y| y.score.total_cmp(&x.score).then(x.id.cmp(&y.id)));
    out
}

fn in_box(p: Vec3, lo: Vec3, hi: Vec3) -> bool {
    p.x >= lo.x
        && p.x <= hi.x
        && p.z >= lo.z
        && p.z <= hi.z
        && p.y >= lo.y - 1.0
        && p.y <= hi.y + 1.0
}

fn corner(feet: Vec3, stance: Stance, a: Vec3, b: Vec3) -> PositionAnchor {
    PositionAnchor {
        id: anchor_id(PositionAnchorKind::Corner, feet),
        kind: PositionAnchorKind::Corner,
        feet,
        stance,
        contacts: vec![a, b],
        slide: None,
        tolerance: 1.0,
        score: if stance == Stance::Standing { 1.0 } else { 0.9 },
    }
}

fn wall_end(
    world: &LineupWorld,
    at_wall: Vec3,
    into: Vec3,
    brush: u32,
    stance: Stance,
    lo: Vec3,
    hi: Vec3,
) -> Option<PositionAnchor> {
    let b = world.level.world.brushes.get(brush as usize)?;
    let hw = world.movement.hull_half_width;
    // Perpendicular horizontal axis.
    let along = Vec3::new(into.z.abs(), 0.0, into.x.abs());
    let mut best = None;
    for sign in [1.0f32, -1.0] {
        let dir = along * sign;
        let edge = if sign > 0.0 {
            b.bounds.max.dot(along)
        } else {
            b.bounds.min.dot(along)
        };
        // Last position still touching the brush (what a player feels when the
        // wall "runs out"): the trailing side of the hull half a unit inside
        // the edge.
        let cur = at_wall.dot(along);
        let target = edge + sign * (hw - 0.5);
        let feet = at_wall + along * (target - cur);
        // The slide must be free (nothing in the way) and the spot must stand.
        let (mins, maxs) = world.hull(stance);
        let tr = world
            .level
            .world
            .trace_box(at_wall, feet, mins, maxs, TraceMask::Players);
        if tr.fraction < 1.0
            || !touching(world, feet, into, stance)
            || !world.can_stand(feet, stance)
            || !in_box(feet, lo, hi)
        {
            continue;
        }
        // A wall end only helps if the wall really stops there (not continued
        // by another brush): one hull width further along there is no contact.
        let beyond = feet + dir * (hw + 1.0);
        if touching(world, beyond, into, stance) {
            continue;
        }
        let a = PositionAnchor {
            id: anchor_id(PositionAnchorKind::WallEnd, feet),
            kind: PositionAnchorKind::WallEnd,
            feet,
            stance,
            contacts: vec![into],
            slide: Some(dir),
            tolerance: 4.0,
            score: if stance == Stance::Standing { 0.7 } else { 0.6 },
        };
        if best.is_none() {
            best = Some(a);
        }
    }
    best
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrosshairAnchor {
    pub point: Vec3,
    /// View angles that put the crosshair exactly on `point` (`lookat`).
    pub view: ViewAngles,
    pub distance: f32,
    pub brush: u32,
    /// 0..1: 1 when no other anchor lies within 2° of it.
    pub uniqueness: f32,
    /// 0..1 Landmark Quality Score (geometric part).
    pub score: f32,
}

/// Angular distance between two unit vectors, degrees: atan2(|u × v|, u · v).
pub fn angular_error_deg(u: Vec3, v: Vec3) -> f32 {
    u.cross(v).length().atan2(u.dot(v)).to_degrees()
}

/// Convex brush corners visible from `eye`, within `max_dist`.
pub fn crosshair_anchors(world: &LineupWorld, eye: Vec3, max_dist: f32) -> Vec<CrosshairAnchor> {
    let cw = &world.level.world;
    let mut out = Vec::new();
    for (i, b) in cw.brushes.iter().enumerate() {
        if !b.visible || !b.blocks_bullets {
            continue;
        }
        let (lo, hi) = (b.bounds.min, b.bounds.max);
        let center = (lo + hi) * 0.5;
        for k in 0..8u8 {
            let c = Vec3::new(
                if k & 1 == 0 { lo.x } else { hi.x },
                if k & 2 == 0 { lo.y } else { hi.y },
                if k & 4 == 0 { lo.z } else { hi.z },
            );
            let d = c.distance(eye);
            if d > max_dist || d < 32.0 {
                continue;
            }
            let s = (c - center).signum();
            // The corner belongs to the brush (ramps miss some bounds corners)...
            if !cw.point_in_solid(c - s * 0.75) {
                continue;
            }
            // ...and is convex in the world: just outside each of its three
            // faces there is no other solid continuing the surface.
            let convex = (0..3).all(|a| {
                let mut q = c - s * 1.0;
                q[a] = c[a] + s[a] * 2.0;
                !cw.point_in_solid(q)
            });
            if !convex {
                continue;
            }
            // Seen directly: the ray from the eye reaches the corner.
            let tr = cw.trace_ray(eye, c, TraceMask::Bullets);
            if tr.fraction < 1.0 && tr.end.distance(c) > 2.0 {
                continue;
            }
            let view = forward_to_angles(c - eye);
            if view.pitch.abs() >= 88.0 {
                continue;
            }
            out.push(CrosshairAnchor {
                point: c,
                view,
                distance: d,
                brush: i as u32,
                uniqueness: 1.0,
                score: 0.0,
            });
        }
    }
    // Ambiguity: other anchors within 2° look alike through the crosshair.
    let dirs: Vec<Vec3> = out.iter().map(|a| (a.point - eye).normalize()).collect();
    for i in 0..out.len() {
        let close = (0..out.len())
            .filter(|&j| j != i && angular_error_deg(dirs[i], dirs[j]) < 2.0)
            .count();
        let a = &mut out[i];
        a.uniqueness = 1.0 / (1.0 + close as f32);
        let proximity = (1.0 - a.distance / max_dist.max(1.0)).clamp(0.0, 1.0);
        a.score = 0.6 * a.uniqueness + 0.4 * proximity;
    }
    out.sort_by(|x, y| y.score.total_cmp(&x.score));
    out
}
