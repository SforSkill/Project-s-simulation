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
    /// A corner at the back of a recess at most four players wide: the side
    /// walls guide the player in (renfoncement).
    Niche,
    /// No physical reference (fallback, given only when nothing better exists).
    Free,
}

/// What the player leans against, as a player sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    #[default]
    Wall,
    /// Free-standing post, at most 128 × 128 units, taller than a player.
    Pillar,
    /// A crate (material `crate`).
    Crate,
    /// Lower than a standing player: a low wall, a box, a ledge.
    Obstacle,
}

impl Feature {
    pub fn fr(self) -> &'static str {
        match self {
            Feature::Wall => "le mur",
            Feature::Pillar => "le pilier",
            Feature::Crate => "la caisse",
            Feature::Obstacle => "l'obstacle",
        }
    }

    pub fn en(self) -> &'static str {
        match self {
            Feature::Wall => "the wall",
            Feature::Pillar => "the pillar",
            Feature::Crate => "the crate",
            Feature::Obstacle => "the obstacle",
        }
    }
}

/// Classifies brush `i` for the instructions.
pub fn feature_of(world: &LineupWorld, brush: u32) -> Feature {
    let cw = &world.level.world;
    let Some(b) = cw.brushes.get(brush as usize) else {
        return Feature::Wall;
    };
    if world.material_name(brush).contains("crate") {
        return Feature::Crate;
    }
    let e = b.bounds.max - b.bounds.min;
    if e.y < world.movement.hull_height {
        return Feature::Obstacle;
    }
    if e.x <= 128.0 && e.z <= 128.0 {
        // Free-standing: nothing solid against any of its four sides.
        let c = (b.bounds.min + b.bounds.max) * 0.5;
        let free = [
            Vec3::new(b.bounds.max.x + 2.0, c.y, c.z),
            Vec3::new(b.bounds.min.x - 2.0, c.y, c.z),
            Vec3::new(c.x, c.y, b.bounds.max.z + 2.0),
            Vec3::new(c.x, c.y, b.bounds.min.z - 2.0),
        ]
        .iter()
        .all(|&p| !cw.point_in_solid(p));
        if free {
            return Feature::Pillar;
        }
    }
    Feature::Wall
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
    /// What each contact is (same order as `contacts`).
    #[serde(default)]
    pub features: Vec<Feature>,
    /// Material of each contact surface (same order as `contacts`).
    #[serde(default)]
    pub surfaces: Vec<String>,
    /// 0..1: how firmly the spot holds the player (1 = blocked in every
    /// horizontal direction that matters).
    #[serde(default)]
    pub stability: f32,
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

pub fn rel_dir(d: Vec3, view: ViewAngles) -> RelDir {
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
            features: Vec::new(),
            surfaces: Vec::new(),
            stability: 0.2,
        }
    }
}

fn anchor_id(kind: PositionAnchorKind, p: Vec3) -> String {
    let k = match kind {
        PositionAnchorKind::Corner => "c",
        PositionAnchorKind::WallEnd => "w",
        PositionAnchorKind::Niche => "n",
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
                    if let Some((wb, brush_b)) = push_to_wall(world, wa, b, reach, stance)
                        && touching(world, wb, a, stance)
                        && touching(world, wb, b, stance)
                        && world.can_stand(wb, stance)
                        && in_box(wb, lo, hi)
                    {
                        // A wall facing the second one, the recess being at
                        // most four players wide, closes a recess around
                        // the spot: the side walls guide the player in.
                        let recess = push_to_wall(
                            world,
                            wb,
                            -b,
                            world.movement.hull_half_width * 6.0 + 0.5,
                            stance,
                        )
                        .is_some();
                        add(
                            corner(world, wb, stance, (a, brush), (b, brush_b), recess),
                            &mut out,
                        );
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

/// Position Anchor Score: the kind's base value (how exactly a player lands
/// on the spot), −0.1 crouched, +0.05 when a contact is distinctive (crate,
/// pillar), clamped to 0..1.
pub fn position_anchor_score(
    kind: PositionAnchorKind,
    stance: Stance,
    features: &[Feature],
) -> f32 {
    let base: f32 = match kind {
        PositionAnchorKind::Corner | PositionAnchorKind::Niche => 1.0,
        PositionAnchorKind::WallEnd => 0.7,
        PositionAnchorKind::Free => 0.2,
    };
    let crouch = if stance == Stance::Crouched { 0.1 } else { 0.0 };
    let distinct = if features
        .iter()
        .any(|f| matches!(f, Feature::Crate | Feature::Pillar))
    {
        0.05
    } else {
        0.0
    };
    (base - crouch + distinct).clamp(0.0, 1.0)
}

fn corner(
    world: &LineupWorld,
    feet: Vec3,
    stance: Stance,
    (a, brush_a): (Vec3, u32),
    (b, brush_b): (Vec3, u32),
    recess: bool,
) -> PositionAnchor {
    let kind = if recess {
        PositionAnchorKind::Niche
    } else {
        PositionAnchorKind::Corner
    };
    let features = vec![feature_of(world, brush_a), feature_of(world, brush_b)];
    PositionAnchor {
        id: anchor_id(kind, feet),
        kind,
        feet,
        stance,
        contacts: vec![a, b],
        slide: None,
        tolerance: 1.0,
        score: position_anchor_score(kind, stance, &features),
        features,
        surfaces: vec![
            world.material_name(brush_a).to_string(),
            world.material_name(brush_b).to_string(),
        ],
        stability: 1.0,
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
        let features = vec![feature_of(world, brush)];
        let a = PositionAnchor {
            id: anchor_id(PositionAnchorKind::WallEnd, feet),
            kind: PositionAnchorKind::WallEnd,
            feet,
            stance,
            contacts: vec![into],
            slide: Some(dir),
            tolerance: 4.0,
            score: position_anchor_score(PositionAnchorKind::WallEnd, stance, &features),
            features,
            surfaces: vec![world.material_name(brush).to_string()],
            stability: 0.7,
        };
        if best.is_none() {
            best = Some(a);
        }
    }
    best
}

/// What makes a crosshair landmark recognizable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandmarkKind {
    /// Outer corner of a brush, standing out against what is behind it.
    #[default]
    ConvexCorner,
    /// Where an edge of one brush meets another surface (architectural
    /// intersection: a wall top against a taller wall, a beam in a corner).
    ConcaveCorner,
    /// End of the line where two different materials meet on one face
    /// (material and texture transition: each material has its own texture).
    MaterialSeam,
}

impl LandmarkKind {
    /// Recognizability of the kind itself (multiplies the score).
    pub fn weight(self) -> f32 {
        match self {
            LandmarkKind::ConvexCorner => 1.0,
            LandmarkKind::ConcaveCorner => 0.95,
            LandmarkKind::MaterialSeam => 0.9,
        }
    }
}

/// A landmark of the map, before any point of view: computed once per map.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub point: Vec3,
    pub kind: LandmarkKind,
    pub brush: u32,
    /// The other brush (seam, intersection), if any.
    pub other: Option<u32>,
    /// Outward directions of the faces meeting at the point (sign of each
    /// axis for a corner; the face normal for a seam).
    pub outward: Vec3,
    /// Shortest visible edge leaving the point, units (apparent size).
    pub edge: f32,
}

/// Screen resolutions checked (width, height). The game keeps the vertical
/// field of view whatever the aspect ratio (Hor+, `settings::vertical_fov`).
pub const RESOLUTIONS: [(u32, u32); 5] = [
    (1280, 720),
    (1024, 768),
    (1920, 1080),
    (2560, 1080),
    (2560, 1440),
];

/// Horizontal field of view of the game at 4:3, degrees (`settings::FOV`).
pub const GAME_FOV_43: f32 = 84.0;

/// Smallest size, in pixels, of the edges around a landmark for a player to
/// find it again (assumption: 6 px, to check with players).
pub const MIN_LANDMARK_PX: f32 = 6.0;

/// Vertical field of view from the 4:3 horizontal one, degrees (same formula
/// as the client's `settings::vertical_fov`).
pub fn vertical_fov_deg(hfov_43_deg: f32) -> f32 {
    let h = hfov_43_deg.to_radians();
    (2.0 * ((h * 0.5).tan() * 0.75).atan()).to_degrees()
}

/// Where the crosshair landmark sits on screen and how big it looks.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ScreenCompat {
    /// Apparent size of the landmark's edges at each resolution, pixels.
    pub px: Vec<(u32, u32, f32)>,
    /// Resolutions where it is at least [`MIN_LANDMARK_PX`].
    pub resolutions_ok: u32,
    /// Horizontal fields of view (4:3) where it stays big enough at 720p:
    /// the game's own and wider ones a later setting could allow.
    pub fovs_ok: Vec<f32>,
    /// Drawn the same at every graphics setting: brush geometry and material
    /// colours are, sun shadows are not used to find it.
    pub quality_independent: bool,
}

/// Apparent size and screen compatibility of an edge of `edge` units seen
/// from `distance` units.
pub fn screen_compat(edge: f32, distance: f32) -> ScreenCompat {
    let ang = (edge / distance.max(1.0)).atan().to_degrees();
    let vfov = vertical_fov_deg(GAME_FOV_43);
    let px: Vec<(u32, u32, f32)> = RESOLUTIONS
        .iter()
        .map(|&(w, h)| (w, h, ang * h as f32 / vfov))
        .collect();
    let resolutions_ok = px.iter().filter(|p| p.2 >= MIN_LANDMARK_PX).count() as u32;
    let fovs_ok = [84.0f32, 90.0, 100.0, 106.0]
        .into_iter()
        .filter(|&f| ang * 720.0 / vertical_fov_deg(f) >= MIN_LANDMARK_PX)
        .collect();
    ScreenCompat {
        px,
        resolutions_ok,
        fovs_ok,
        quality_independent: true,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrosshairAnchor {
    pub point: Vec3,
    /// View angles that put the crosshair exactly on `point` (`lookat`).
    pub view: ViewAngles,
    pub distance: f32,
    pub brush: u32,
    /// 0..1: 1 when no other anchor lies within 2° of it, lower when look-alike
    /// landmarks (same kind and material) lie within 10°.
    pub uniqueness: f32,
    /// 0..1 Landmark Quality Score.
    pub score: f32,
    #[serde(default)]
    pub kind: LandmarkKind,
    /// Material of the landmark's brush.
    #[serde(default)]
    pub material: String,
    /// Material on the other side of a seam or intersection.
    #[serde(default)]
    pub other_material: Option<String>,
    /// 0..1 luminance contrast between the landmark's surface and what
    /// surrounds it on screen (render colours of the materials, sky).
    #[serde(default)]
    pub contrast: f32,
    #[serde(default)]
    pub screen: ScreenCompat,
    /// 0..1: static geometry is 1 (nothing in the collision world moves).
    #[serde(default)]
    pub stability: f32,
    /// Which corner of the brush, as the player sees it ("top_left"…).
    #[serde(default)]
    pub corner: Option<String>,
}

/// Angular distance between two unit vectors, degrees: atan2(|u × v|, u · v).
pub fn angular_error_deg(u: Vec3, v: Vec3) -> f32 {
    u.cross(v).length().atan2(u.dot(v)).to_degrees()
}

fn is_box(b: &ps_physics::Brush) -> bool {
    b.planes.len() == 6
        && b.planes
            .iter()
            .all(|p| p.normal.abs().max_element() > 0.9999)
}

/// Every landmark candidate of the map (computed once, cached in the world).
pub fn candidates(world: &LineupWorld) -> &[Candidate] {
    world.landmarks.get_or_init(|| compute_candidates(world))
}

fn compute_candidates(world: &LineupWorld) -> Vec<Candidate> {
    let cw = &world.level.world;
    let mut out = Vec::new();
    for (i, b) in cw.brushes.iter().enumerate() {
        if !b.visible || !b.blocks_bullets {
            continue;
        }
        let (lo, hi) = (b.bounds.min, b.bounds.max);
        let center = (lo + hi) * 0.5;
        let ext = hi - lo;
        let edge = ext.x.min(ext.y).min(ext.z).min(64.0);
        for k in 0..8u8 {
            let c = Vec3::new(
                if k & 1 == 0 { lo.x } else { hi.x },
                if k & 2 == 0 { lo.y } else { hi.y },
                if k & 4 == 0 { lo.z } else { hi.z },
            );
            let s = (c - center).signum();
            // The corner belongs to the brush (ramps miss some bounds corners).
            if !cw.point_in_solid(c - s * 0.75) {
                continue;
            }
            // Just outside each of its three faces: free or not.
            let free = (0..3)
                .filter(|&a| {
                    let mut q = c - s * 1.0;
                    q[a] = c[a] + s[a] * 2.0;
                    !cw.point_in_solid(q)
                })
                .count();
            let kind = match free {
                3 => LandmarkKind::ConvexCorner,
                // Two faces free, the third against another solid: an
                // edge ending on another surface. Corners on the floor or
                // flush in a wall (one face free) are not drawn as points.
                2 => LandmarkKind::ConcaveCorner,
                _ => continue,
            };
            out.push(Candidate {
                point: c,
                kind,
                brush: i as u32,
                other: None,
                outward: s,
                edge,
            });
        }
    }
    out.extend(material_seams(world));
    out
}

/// Ends of the seams between two coplanar faces of different materials
/// (box brushes): a "T" where the seam meets the face's edge.
fn material_seams(world: &LineupWorld) -> Vec<Candidate> {
    let cw = &world.level.world;
    let bs = &cw.brushes;
    let mut out = Vec::new();
    for i in 0..bs.len() {
        for j in (i + 1)..bs.len() {
            let (a, b) = (&bs[i], &bs[j]);
            if a.material == b.material
                || !(a.visible && b.visible && a.blocks_bullets && b.blocks_bullets)
                || !is_box(a)
                || !is_box(b)
            {
                continue;
            }
            for axis in 0..3 {
                for side in [-1.0f32, 1.0] {
                    let pa = if side > 0.0 {
                        a.bounds.max[axis]
                    } else {
                        a.bounds.min[axis]
                    };
                    let pb = if side > 0.0 {
                        b.bounds.max[axis]
                    } else {
                        b.bounds.min[axis]
                    };
                    if (pa - pb).abs() > 0.01 {
                        continue;
                    }
                    let mut n = Vec3::ZERO;
                    n[axis] = side;
                    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                    for (along, across) in [(u, v), (v, u)] {
                        // Faces touching along `along` (one ends where the
                        // other starts), overlapping across.
                        let touch = if (a.bounds.max[along] - b.bounds.min[along]).abs() < 0.01 {
                            a.bounds.max[along]
                        } else if (b.bounds.max[along] - a.bounds.min[along]).abs() < 0.01 {
                            b.bounds.max[along]
                        } else {
                            continue;
                        };
                        let lo = a.bounds.min[across].max(b.bounds.min[across]);
                        let hi = a.bounds.max[across].min(b.bounds.max[across]);
                        if hi - lo < 8.0 {
                            continue;
                        }
                        for (end, dir) in [(lo, -1.0f32), (hi, 1.0)] {
                            let mut p = Vec3::ZERO;
                            p[axis] = pa;
                            p[along] = touch;
                            p[across] = end;
                            // The face is exposed at the seam end...
                            if cw.point_in_solid(p + n * 1.0) {
                                continue;
                            }
                            // ...and ends there (the seam meets an edge).
                            let mut beyond = p - n * 1.0;
                            beyond[across] += dir * 2.0;
                            if cw.point_in_solid(beyond) {
                                continue;
                            }
                            let mut outward = n;
                            outward[across] = dir;
                            out.push(Candidate {
                                point: p,
                                kind: LandmarkKind::MaterialSeam,
                                brush: i as u32,
                                other: Some(j as u32),
                                outward,
                                edge: (hi - lo).min(64.0),
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

/// Luminance seen just beside the landmark, away from its brush: the brush
/// hit by a ray slightly off the point, or the sky.
fn background_luminance(world: &LineupWorld, eye: Vec3, c: &Candidate) -> f32 {
    let cw = &world.level.world;
    let dir = (c.point - eye).normalize_or_zero();
    // Off the point, outward from the brush, perpendicular to the view.
    let off = (c.outward - dir * c.outward.dot(dir)).normalize_or_zero();
    let probe = c.point + off * (c.point.distance(eye) * 0.02).max(2.0);
    let far = eye + (probe - eye).normalize_or_zero() * 8000.0;
    let tr = cw.trace_ray(eye, far, TraceMask::Bullets);
    match tr.brush {
        Some(b) if tr.fraction < 1.0 => world.luminance(b),
        _ => {
            let s = world.level.def.sky_color;
            0.2126 * s[0] + 0.7152 * s[1] + 0.0722 * s[2]
        }
    }
}

/// 0..1 contrast of two luminances (Michelson, |a − b| / (a + b)), with a
/// small floor so that two dark surfaces do not look contrasted.
pub fn contrast(a: f32, b: f32) -> f32 {
    ((a - b).abs() / (a + b + 0.05)).clamp(0.0, 1.0)
}

fn corner_name(outward: Vec3, view: ViewAngles) -> String {
    let v = if outward.y > 0.0 { "top" } else { "bottom" };
    let h = if outward.dot(view.right_flat()) >= 0.0 {
        "right"
    } else {
        "left"
    };
    format!("{v}_{h}")
}

/// Landmark Quality Score: 0.30 uniqueness + 0.20 contrast + 0.15 apparent
/// size + 0.15 proximity + 0.10 stability + 0.10 screen compatibility, times
/// the kind's weight. Weights uncalibrated (`docs/lineup-engine.md`).
pub fn landmark_quality(a: &CrosshairAnchor, max_dist: f32) -> f32 {
    let size = a
        .screen
        .px
        .iter()
        .map(|p| p.2)
        .fold(f32::INFINITY, f32::min);
    let size = if size.is_finite() {
        (size / (4.0 * MIN_LANDMARK_PX)).min(1.0)
    } else {
        0.0
    };
    let proximity = (1.0 - a.distance / max_dist.max(1.0)).clamp(0.0, 1.0);
    let compat = a.screen.resolutions_ok as f32 / RESOLUTIONS.len() as f32;
    (0.30 * a.uniqueness
        + 0.20 * a.contrast
        + 0.15 * size
        + 0.15 * proximity
        + 0.10 * a.stability
        + 0.10 * compat)
        * a.kind.weight()
}

/// Landmarks visible from `eye`, within `max_dist`: convex corners,
/// architectural intersections and material seams of the real geometry,
/// each with its view angles, contrast, screen size and quality score.
pub fn crosshair_anchors(world: &LineupWorld, eye: Vec3, max_dist: f32) -> Vec<CrosshairAnchor> {
    let cw = &world.level.world;
    let mut out = Vec::new();
    for c in candidates(world) {
        let d = c.point.distance(eye);
        if d > max_dist || d < 32.0 {
            continue;
        }
        // Facing the eye: at least one free face turned towards it.
        let to_eye = eye - c.point;
        let facing = (0..3).any(|a| c.outward[a] != 0.0 && c.outward[a] * to_eye[a] > 0.0);
        if !facing {
            continue;
        }
        // Seen directly: the ray from the eye reaches the point.
        let tr = cw.trace_ray(eye, c.point, TraceMask::Bullets);
        if tr.fraction < 1.0 && tr.end.distance(c.point) > 2.0 {
            continue;
        }
        let view = forward_to_angles(c.point - eye);
        if view.pitch.abs() >= 88.0 {
            continue;
        }
        let lum = world.luminance(c.brush);
        let other = match c.other {
            Some(o) => world.luminance(o),
            None => background_luminance(world, eye, c),
        };
        out.push(CrosshairAnchor {
            point: c.point,
            view,
            distance: d,
            brush: c.brush,
            uniqueness: 1.0,
            score: 0.0,
            kind: c.kind,
            material: world.material_name(c.brush).to_string(),
            other_material: c.other.map(|o| world.material_name(o).to_string()),
            contrast: contrast(lum, other),
            screen: screen_compat(c.edge, d),
            stability: 1.0,
            corner: (c.kind != LandmarkKind::MaterialSeam).then(|| corner_name(c.outward, view)),
        });
    }
    // Ambiguity: other anchors within 2° look alike through the crosshair;
    // the same kind on the same material within 10° can be confused.
    let dirs: Vec<Vec3> = out.iter().map(|a| (a.point - eye).normalize()).collect();
    for i in 0..out.len() {
        let mut close = 0.0f32;
        for j in 0..out.len() {
            if j == i {
                continue;
            }
            let e = angular_error_deg(dirs[i], dirs[j]);
            if e < 2.0 {
                close += 1.0;
            } else if e < 10.0 && out[j].kind == out[i].kind && out[j].material == out[i].material {
                close += 0.25;
            }
        }
        let a = &mut out[i];
        a.uniqueness = 1.0 / (1.0 + close);
        a.score = landmark_quality(a, max_dist);
    }
    out.sort_by(|x, y| y.score.total_cmp(&x.score));
    out
}
