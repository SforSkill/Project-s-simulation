//! Shot list of a lineup video, computed from the record alone.
//!
//! The renderer (`ps-client --capture-lineup`) draws the real map, textures,
//! models and lighting; this module decides what the camera does, frame by
//! frame, from data the engine computed: the walking route on the navigation
//! graph, the exact feet and eye, the landmark, the aim, the thrower's motion
//! and the native grenade path. Nothing is animated by hand: the grenade of a
//! frame is the simulated position at that frame's time.
//!
//! Segments (explanatory video): route → placement → landmark → aim → throw
//! (first person) → trajectory (outside view) → result. The short video keeps
//! landmark → aim → throw → trajectory → result.

use glam::Vec3;
use ps_sim_core::ViewAngles;
use ps_sim_core::math::forward_to_angles;
use serde::{Deserialize, Serialize};

use crate::export::{LineupRecord, PATH_STRIDE};
use crate::throw::Stance;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Segment {
    Route,
    Placement,
    Landmark,
    Aim,
    Throw,
    Trajectory,
    Result,
}

impl Segment {
    pub fn title_fr(self) -> &'static str {
        match self {
            Segment::Route => "1. Rejoindre la position",
            Segment::Placement => "2. Se placer",
            Segment::Landmark => "3. Le repère",
            Segment::Aim => "4. Placer le viseur",
            Segment::Throw => "5. Lancer",
            Segment::Trajectory => "6. Trajectoire",
            Segment::Result => "7. Résultat",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cut {
    /// Explanatory video: every segment.
    Full,
    /// Short video: from the landmark to the result.
    Short,
}

/// One frame: where the camera is, what is drawn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub t: f32,
    pub segment: Segment,
    pub eye: Vec3,
    pub view: ViewAngles,
    /// First person (crosshair and viewmodel drawn) or outside camera.
    pub first_person: bool,
    /// Thrower's feet (drawn as the player model in outside shots).
    pub player: Vec3,
    pub crouched: bool,
    /// Grenade position, when one is in flight.
    pub grenade: Option<Vec3>,
    /// Highlight ring around the aim landmark.
    pub highlight: Option<Vec3>,
    /// Draw the path flown so far (outside shots).
    pub trail: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoPlan {
    pub id: String,
    pub map: String,
    pub fps: u32,
    pub cut: Cut,
    pub frames: Vec<Frame>,
    /// Grenade path (native simulation, every tick of the record's stride).
    pub path: Vec<Vec3>,
    pub bounces: Vec<Vec3>,
    /// Text lines shown on every frame (coordinates, aim, stance…).
    pub overlay: Vec<String>,
    /// (segment, French title, start time) for chapters and captions.
    pub chapters: Vec<(Segment, String, f32)>,
    /// French instructions shown during their segment.
    pub captions: Vec<(Segment, String)>,
}

/// Seconds of each still segment.
const HOLD: f32 = 2.0;
/// Walking speed of the route camera, units per second (running with a
/// grenade in hand is 245: a little faster keeps the video short).
const ROUTE_SPEED: f32 = 400.0;

fn lerp_view(a: ViewAngles, b: ViewAngles, f: f32) -> ViewAngles {
    let dy = ps_sim_core::math::wrap_degrees(b.yaw - a.yaw);
    ViewAngles::new(a.pitch + (b.pitch - a.pitch) * f, a.yaw + dy * f)
}

fn smooth(f: f32) -> f32 {
    let f = f.clamp(0.0, 1.0);
    f * f * (3.0 - 2.0 * f)
}

/// Overlay lines: everything a player needs to reproduce the lineup.
pub fn overlay(rec: &LineupRecord) -> Vec<String> {
    let s = &rec.spec;
    let mut v = vec![
        format!("setpos {:.2} {:.2} {:.2}", s.feet.x, s.feet.y, s.feet.z),
        format!("setang {:.2} {:.2} 0", s.view.pitch, s.view.yaw),
        format!(
            "{} · {} · {}",
            match s.stance {
                Stance::Standing => "debout",
                Stance::Crouched => "accroupi",
            },
            match s.mode {
                crate::throw::ThrowMode::Full => "lancer plein",
                crate::throw::ThrowMode::Mid => "mi-force",
                crate::throw::ThrowMode::Lob => "lob",
            },
            match s.motion {
                crate::throw::Motion::Still => "immobile".to_string(),
                crate::throw::Motion::Jump { release_tick } => {
                    format!("saut, relâche à +{release_tick} ticks")
                }
                crate::throw::Motion::Run { ticks, .. } => format!("course {ticks} ticks"),
                crate::throw::Motion::RunJump {
                    run_ticks,
                    release_tick,
                    ..
                } => format!("course {run_ticks} + saut +{release_tick} ticks"),
                crate::throw::Motion::Release { .. } => "lancer importé".to_string(),
            }
        ),
    ];
    if let Some(x) = &rec.crosshair {
        v.push(format!(
            "repère {:.0} {:.0} {:.0}",
            x.anchor.point.x, x.anchor.point.y, x.anchor.point.z
        ));
    }
    v.push(format!(
        "robustesse {:.0} % [{:.0}–{:.0}] (simulée)",
        rec.robustness.rate * 100.0,
        rec.robustness.ci_low * 100.0,
        rec.robustness.ci_high * 100.0
    ));
    if let Some(d) = rec.difficulty {
        v.push(format!("difficulté : {} (estimée)", d.level.fr()));
    }
    v.push(format!("vol {:.2} s", rec.flight_time));
    v
}

/// Outside cameras with a clear view: ray tests against the map's collision
/// (walls, crates, the collision of dressing props).
pub trait Sight {
    /// Nothing blocks the segment `a`–`b`.
    fn clear(&self, a: Vec3, b: Vec3) -> bool;
}

/// No map: every camera is accepted (tests, plans without a world).
pub struct NoSight;

impl Sight for NoSight {
    fn clear(&self, _: Vec3, _: Vec3) -> bool {
        true
    }
}

impl Sight for crate::LineupWorld {
    fn clear(&self, a: Vec3, b: Vec3) -> bool {
        self.level.world.line_of_sight(a, b)
    }
}

/// The best outside camera looking at `looks` (every point should be seen),
/// starting from `wanted`: candidates around `centre` at several azimuths,
/// distances and heights; the first that sees the most points wins (ties:
/// closest to `wanted`).
fn outside_camera(sight: &dyn Sight, wanted: Vec3, centre: Vec3, looks: &[Vec3]) -> Vec3 {
    let seen = |c: Vec3| looks.iter().filter(|p| sight.clear(c, **p)).count();
    let mut best = (seen(wanted), -wanted.distance(wanted), wanted);
    if best.0 == looks.len() {
        return wanted;
    }
    let off = wanted - centre;
    let dist = (off * Vec3::new(1.0, 0.0, 1.0)).length().max(120.0);
    let base = off.z.atan2(off.x);
    for k in 0..16 {
        let a = base + (k as f32) * std::f32::consts::TAU / 16.0;
        for d in [dist, dist * 0.6, dist * 1.4] {
            for h in [off.y.max(80.0), off.y.max(80.0) * 1.8, 60.0] {
                let c = centre + Vec3::new(a.cos() * d, h, a.sin() * d);
                // The camera itself must be in the open.
                if !sight.clear(centre + Vec3::Y * 8.0, c) {
                    continue;
                }
                let n = seen(c);
                let score = (n, -c.distance(wanted), c);
                if score.0 > best.0 || (score.0 == best.0 && score.1 > best.1) {
                    best = score;
                }
            }
        }
        if best.0 == looks.len() && k >= 1 {
            break;
        }
    }
    best.2
}

/// The camera plan of a video at `fps` frames a second.
pub fn plan(rec: &LineupRecord, eye_height: f32, fps: u32, cut: Cut) -> VideoPlan {
    plan_in(&NoSight, rec, eye_height, fps, cut)
}

/// [`plan`] with outside cameras that see the throw (`world`: the map).
pub fn plan_in(
    sight: &dyn Sight,
    rec: &LineupRecord,
    eye_height: f32,
    fps: u32,
    cut: Cut,
) -> VideoPlan {
    let fps = fps.clamp(10, 60);
    let dt = 1.0 / fps as f32;
    let s = &rec.spec;
    let eye = s.feet + Vec3::Y * eye_height;
    let crouched = s.stance == Stance::Crouched;
    let mut frames: Vec<Frame> = Vec::new();
    let mut chapters = Vec::new();
    let mut t = 0.0f32;
    let push = |frames: &mut Vec<Frame>, t: &mut f32, f: Frame| {
        frames.push(Frame { t: *t, ..f });
        *t += dt;
    };
    let base = Frame {
        t: 0.0,
        segment: Segment::Route,
        eye,
        view: s.view,
        first_person: true,
        player: s.feet,
        crouched,
        grenade: None,
        highlight: None,
        trail: 0,
    };
    let landmark_view = rec.crosshair.as_ref().map(|x| x.anchor.view);
    let landmark = rec.crosshair.as_ref().map(|x| x.anchor.point);
    let n = |secs: f32| (secs * fps as f32).round().max(1.0) as usize;

    if cut == Cut::Full {
        // 1. Route: walk the navigation path, looking ahead.
        if rec.route.len() >= 2 {
            chapters.push((Segment::Route, Segment::Route.title_fr().to_string(), t));
            let route = &rec.route;
            let total: f32 = route.windows(2).map(|w| w[0].distance(w[1])).sum();
            let frames_n = n((total / ROUTE_SPEED).clamp(1.0, 12.0));
            let at = |d: f32| {
                let mut acc = 0.0;
                for w in route.windows(2) {
                    let l = w[0].distance(w[1]);
                    if acc + l >= d && l > 0.0 {
                        return w[0].lerp(w[1], (d - acc) / l);
                    }
                    acc += l;
                }
                *route.last().unwrap()
            };
            for k in 0..frames_n {
                let d = total * k as f32 / frames_n as f32;
                let p = at(d);
                let ahead = at((d + 96.0).min(total));
                let dir = Vec3::new(ahead.x - p.x, 0.0, ahead.z - p.z);
                let view = if dir.length() > 1.0 {
                    forward_to_angles(dir)
                } else {
                    s.view
                };
                push(
                    &mut frames,
                    &mut t,
                    Frame {
                        segment: Segment::Route,
                        eye: p + Vec3::Y * eye_height,
                        view: ViewAngles::new(0.0, view.yaw),
                        player: p,
                        crouched: false,
                        ..base.clone()
                    },
                );
            }
        }
        // 2. Placement: come into contact with each wall of the anchor.
        chapters.push((
            Segment::Placement,
            Segment::Placement.title_fr().to_string(),
            t,
        ));
        let mut from = s.feet;
        for c in rec.position.contacts.iter().rev() {
            from -= *c * 40.0;
        }
        if let Some(sl) = rec.position.slide {
            from -= sl * 40.0;
        }
        let k = n(HOLD);
        for i in 0..k {
            let p = from.lerp(s.feet, smooth(i as f32 / (k - 1).max(1) as f32));
            push(
                &mut frames,
                &mut t,
                Frame {
                    segment: Segment::Placement,
                    eye: p + Vec3::Y * eye_height,
                    view: ViewAngles::new(0.0, s.view.yaw),
                    player: p,
                    ..base.clone()
                },
            );
        }
    }
    // 3. Landmark: look at it, highlighted.
    chapters.push((
        Segment::Landmark,
        Segment::Landmark.title_fr().to_string(),
        t,
    ));
    let lv = landmark_view.unwrap_or(s.view);
    let start_view = ViewAngles::new(0.0, s.view.yaw);
    let k = n(HOLD);
    for i in 0..k {
        let f = smooth(i as f32 / (k - 1).max(1) as f32 * 2.0);
        push(
            &mut frames,
            &mut t,
            Frame {
                segment: Segment::Landmark,
                view: lerp_view(start_view, lv, f),
                highlight: landmark,
                ..base.clone()
            },
        );
    }
    // 4. Aim: from the landmark to the exact aim (offset), then hold.
    chapters.push((Segment::Aim, Segment::Aim.title_fr().to_string(), t));
    let k = n(HOLD);
    for i in 0..k {
        let f = smooth(i as f32 / (k / 2).max(1) as f32);
        push(
            &mut frames,
            &mut t,
            Frame {
                segment: Segment::Aim,
                view: lerp_view(lv, s.view, f),
                highlight: landmark,
                ..base.clone()
            },
        );
    }
    // 5. Throw: first person through the motion, the grenade leaving.
    chapters.push((Segment::Throw, Segment::Throw.title_fr().to_string(), t));
    let tick = 1.0 / 128.0;
    let motion_s = rec.thrower.len() as f32 * tick;
    let k = n(motion_s.max(0.5));
    for i in 0..k {
        let ti = i as f32 / k as f32 * motion_s;
        let idx = ((ti / tick) as usize).min(rec.thrower.len().saturating_sub(1));
        let p = rec.thrower.get(idx).copied().unwrap_or(s.feet);
        push(
            &mut frames,
            &mut t,
            Frame {
                segment: Segment::Throw,
                eye: p + Vec3::Y * eye_height,
                player: p,
                ..base.clone()
            },
        );
    }
    let release = rec.thrower.last().copied().unwrap_or(s.feet);
    let release_eye = release + Vec3::Y * eye_height;
    // The first part of the flight is seen from the eye.
    let path = &rec.path;
    let path_dt = PATH_STRIDE as f32 * tick;
    let grenade_at = |time: f32| -> Vec3 {
        let x = (time / path_dt).max(0.0);
        let i = x.floor() as usize;
        if i + 1 >= path.len() {
            return *path.last().unwrap_or(&rec.end);
        }
        path[i].lerp(path[i + 1], x - i as f32)
    };
    let fp = n(0.6);
    for i in 0..fp {
        let time = i as f32 * dt;
        push(
            &mut frames,
            &mut t,
            Frame {
                segment: Segment::Throw,
                eye: release_eye,
                player: release,
                grenade: Some(grenade_at(time)),
                ..base.clone()
            },
        );
    }
    // 6. Trajectory: outside camera, behind and above the thrower, looking at
    // the middle of the path, following the grenade at real speed.
    chapters.push((
        Segment::Trajectory,
        Segment::Trajectory.title_fr().to_string(),
        t,
    ));
    let mid = if path.is_empty() {
        rec.end
    } else {
        let (lo, hi) = path.iter().fold(
            (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |(a, b), p| (a.min(*p), b.max(*p)),
        );
        (lo + hi) * 0.5
    };
    let back = (release - rec.end) * Vec3::new(1.0, 0.0, 1.0);
    let back = back.normalize_or_zero();
    let span = path
        .iter()
        .map(|p| p.distance(mid))
        .fold(0.0f32, f32::max)
        .max(200.0);
    let wanted =
        release + back * (span * 0.6).min(600.0) + Vec3::Y * (span * 0.5).clamp(160.0, 700.0);
    let looks = [release + Vec3::Y * eye_height, mid, rec.end + Vec3::Y * 8.0];
    let cam = outside_camera(sight, wanted, (release + rec.end) * 0.5, &looks);
    let flight = rec.flight_time.max(path_dt);
    let k = n(flight);
    for i in 0..=k {
        let time = flight * i as f32 / k as f32;
        let g = grenade_at(time);
        let look = mid.lerp(g, 0.5);
        push(
            &mut frames,
            &mut t,
            Frame {
                segment: Segment::Trajectory,
                eye: cam,
                view: forward_to_angles(look - cam),
                first_person: false,
                player: release,
                grenade: Some(g),
                trail: ((time / path_dt) as usize + 1).min(path.len()),
                ..base.clone()
            },
        );
    }
    // 7. Result: looking at the landing point from the thrower's side.
    chapters.push((Segment::Result, Segment::Result.title_fr().to_string(), t));
    let rc = outside_camera(
        sight,
        rec.end + back * 260.0 + Vec3::Y * 160.0,
        rec.end + Vec3::Y * 16.0,
        &[rec.end + Vec3::Y * 8.0],
    );
    let k = n(HOLD + 1.0);
    for _ in 0..k {
        push(
            &mut frames,
            &mut t,
            Frame {
                segment: Segment::Result,
                eye: rc,
                view: forward_to_angles(rec.end - rc),
                first_person: false,
                player: release,
                grenade: Some(rec.end),
                trail: path.len(),
                ..base.clone()
            },
        );
    }
    let steps = &rec.instructions.steps;
    let mut captions = Vec::new();
    for st in steps {
        let seg = match st.kind {
            crate::instructions::StepKind::Go => Segment::Route,
            crate::instructions::StepKind::Place => Segment::Placement,
            crate::instructions::StepKind::Aim => Segment::Aim,
            crate::instructions::StepKind::Throw => Segment::Throw,
        };
        captions.push((seg, st.fr.clone()));
    }
    VideoPlan {
        id: rec.id.clone(),
        map: rec.deps.map.clone(),
        fps,
        cut,
        frames,
        path: path.clone(),
        bounces: rec.bounces.clone(),
        overlay: overlay(rec),
        chapters,
        captions,
    }
}
