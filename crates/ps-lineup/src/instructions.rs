//! Written instructions of a lineup, in French and English.
//!
//! Every sentence is built from data the engine computed: the walls the hull
//! touches, the landmark found in the geometry, the stance, the buttons and
//! the motion. Nothing describes a landmark that does not exist: without a
//! landmark the text says so and points to `setang`.

use serde::{Deserialize, Serialize};

use crate::anchors::{Feature, LandmarkKind, PositionAnchor, PositionAnchorKind, RelDir};
use crate::search::CrosshairRef;
use crate::throw::{Motion, Stance, ThrowMode, ThrowSpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// Walk to the area (callout).
    Go,
    /// Place the feet.
    Place,
    /// Put the crosshair on the landmark.
    Aim,
    /// Stance, buttons, motion.
    Throw,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstructionStep {
    pub kind: StepKind,
    pub fr: String,
    pub en: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Instructions {
    pub steps: Vec<InstructionStep>,
}

impl Instructions {
    pub fn fr(&self) -> Vec<&str> {
        self.steps.iter().map(|s| s.fr.as_str()).collect()
    }

    pub fn en(&self) -> Vec<&str> {
        self.steps.iter().map(|s| s.en.as_str()).collect()
    }
}

/// French and English names of the content materials (unknown: raw name).
pub fn material_names(m: &str) -> (&str, &str) {
    match m {
        "concrete" => ("béton", "concrete"),
        "concrete_dark" => ("béton sombre", "dark concrete"),
        "brick" => ("brique", "brick"),
        "plaster" => ("plâtre", "plaster"),
        "wood" => ("bois", "wood"),
        "crate" => ("caisse", "crate"),
        "metal_thin" => ("tôle", "sheet metal"),
        "metal_thick" => ("métal épais", "thick metal"),
        "sand" => ("sable", "sand"),
        "grass" => ("herbe", "grass"),
        "tile" => ("carrelage", "tiles"),
        "target_orange" => ("cible orange", "orange target"),
        other => (other, other),
    }
}

fn side(d: RelDir) -> (&'static str, &'static str) {
    match d {
        RelDir::Front => ("devant toi", "in front of you"),
        RelDir::Back => ("derrière toi", "behind you"),
        RelDir::Left => ("à ta gauche", "on your left"),
        RelDir::Right => ("à ta droite", "on your right"),
    }
}

fn placement(anchor: &PositionAnchor, spec: &ThrowSpec) -> Vec<InstructionStep> {
    if anchor.kind == PositionAnchorKind::Free {
        let f = spec.feet;
        return vec![InstructionStep {
            kind: StepKind::Place,
            fr: format!(
                "Aucun repère physique ici : place-toi aux coordonnées {:.0} {:.0} {:.0} (setpos).",
                f.x, f.y, f.z
            ),
            en: format!(
                "No physical reference here: stand at {:.0} {:.0} {:.0} (setpos).",
                f.x, f.y, f.z
            ),
        }];
    }
    let mut contacts: Vec<(RelDir, Feature)> = anchor
        .contacts
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            (
                crate::anchors::rel_dir(c, spec.view),
                anchor.features.get(i).copied().unwrap_or_default(),
            )
        })
        .collect();
    // A player backs into a wall first, then moves sideways.
    contacts.sort_by_key(|(d, _)| match d {
        RelDir::Back | RelDir::Front => 0,
        _ => 1,
    });
    let mut out = Vec::new();
    for (d, f) in contacts {
        let (sf, se) = side(d);
        let (fr, en) = match d {
            RelDir::Back => (
                format!("Recule jusqu'à toucher {} derrière toi.", f.fr()),
                format!("Back up until you touch {} behind you.", f.en()),
            ),
            RelDir::Front => (
                format!("Avance jusqu'à toucher {} devant toi.", f.fr()),
                format!("Walk forward until you touch {} in front of you.", f.en()),
            ),
            _ => (
                format!("Décale-toi jusqu'à toucher {} {sf}.", f.fr()),
                format!("Strafe until you touch {} {se}.", f.en()),
            ),
        };
        out.push(InstructionStep {
            kind: StepKind::Place,
            fr,
            en,
        });
    }
    if let Some(s) = anchor.slide {
        let (sf, se) = side(crate::anchors::rel_dir(s, spec.view));
        out.push(InstructionStep {
            kind: StepKind::Place,
            fr: format!(
                "Glisse {sf} le long de la paroi, sans perdre le contact, jusqu'à son extrémité."
            ),
            en: format!("Slide {se} along it, keeping contact, to its very end."),
        });
    }
    if anchor.kind == PositionAnchorKind::Niche {
        out.push(InstructionStep {
            kind: StepKind::Place,
            fr: "Tu es au fond du renfoncement.".into(),
            en: "You are at the back of the recess.".into(),
        });
    }
    out
}

fn corner_words(c: Option<&str>) -> (&'static str, &'static str) {
    match c {
        Some("top_left") => ("le coin supérieur gauche", "the top left corner"),
        Some("top_right") => ("le coin supérieur droit", "the top right corner"),
        Some("bottom_left") => ("le coin inférieur gauche", "the bottom left corner"),
        Some("bottom_right") => ("le coin inférieur droit", "the bottom right corner"),
        _ => ("le coin", "the corner"),
    }
}

fn aim(x: Option<&CrosshairRef>, spec: &ThrowSpec) -> InstructionStep {
    let Some(x) = x else {
        return InstructionStep {
            kind: StepKind::Aim,
            fr: format!(
                "Aucun repère de visée fiable : oriente-toi avec setang {} {} 0.",
                spec.view.pitch, spec.view.yaw
            ),
            en: format!(
                "No reliable aim landmark: set your view with setang {} {} 0.",
                spec.view.pitch, spec.view.yaw
            ),
        };
    };
    let a = &x.anchor;
    let (mf, me) = material_names(&a.material);
    let (cf, ce) = corner_words(a.corner.as_deref());
    let (mut fr, mut en) = match a.kind {
        LandmarkKind::ConvexCorner => (
            format!("Place ton viseur sur {cf} du bloc en {mf}."),
            format!("Put your crosshair on {ce} of the {me} block."),
        ),
        LandmarkKind::ConcaveCorner => (
            format!("Place ton viseur sur l'angle en {mf}, {cf}, là où il rejoint l'autre paroi."),
            format!(
                "Put your crosshair on the {me} edge's end ({ce}) where it meets the other surface."
            ),
        ),
        LandmarkKind::MaterialSeam => {
            let (of, oe) = material_names(a.other_material.as_deref().unwrap_or(""));
            (
                format!("Place ton viseur au bout de la jonction entre le {mf} et le {of}."),
                format!("Put your crosshair at the end of the line where {me} meets {oe}."),
            )
        }
    };
    if x.offset_deg >= 0.05 {
        let h = if x.offset_yaw > 0.0 {
            ("à gauche", "left")
        } else {
            ("à droite", "right")
        };
        let v = if x.offset_pitch > 0.0 {
            ("en haut", "up")
        } else {
            ("en bas", "down")
        };
        fr.push_str(&format!(
            " Puis décale-toi de {:.1}° {} et {:.1}° {} (environ {:.0} pixels en 1080p).",
            x.offset_yaw.abs(),
            h.0,
            x.offset_pitch.abs(),
            v.0,
            x.offset_deg * 1080.0 / crate::anchors::vertical_fov_deg(crate::anchors::GAME_FOV_43)
        ));
        en.push_str(&format!(
            " Then move {:.1}° {} and {:.1}° {}.",
            x.offset_yaw.abs(),
            h.1,
            x.offset_pitch.abs(),
            v.1
        ));
    }
    InstructionStep {
        kind: StepKind::Aim,
        fr,
        en,
    }
}

fn throw(spec: &ThrowSpec, tick_ms: f32) -> InstructionStep {
    let (sf, se) = match spec.stance {
        Stance::Standing => ("Debout", "Standing"),
        Stance::Crouched => ("Accroupi", "Crouched"),
    };
    let (bf, be) = match spec.mode {
        ThrowMode::Full => ("clic gauche (lancer plein)", "left click (full throw)"),
        ThrowMode::Mid => (
            "clic gauche + clic droit (mi-force)",
            "both buttons (medium)",
        ),
        ThrowMode::Lob => ("clic droit (lancer lobé)", "right click (lob)"),
    };
    let keys = |k: crate::throw::MoveKeys| -> (String, String) {
        let mut f = Vec::new();
        let mut e = Vec::new();
        match k.forward.signum() {
            1 => {
                f.push("avance");
                e.push("forward");
            }
            -1 => {
                f.push("recule");
                e.push("backward");
            }
            _ => {}
        }
        match k.right.signum() {
            1 => {
                f.push("vers la droite");
                e.push("right");
            }
            -1 => {
                f.push("vers la gauche");
                e.push("left");
            }
            _ => {}
        }
        (f.join(" "), e.join(" "))
    };
    let ms = |t: u32| t as f32 * tick_ms;
    let (mf, me) = match spec.motion {
        Motion::Still => (
            format!("{sf}, immobile : maintiens et relâche {bf}."),
            format!("{se}, standing still: hold and release {be}."),
        ),
        Motion::Jump { release_tick } => (
            format!(
                "{sf} : saute et relâche {bf} {:.0} ms après le saut ({release_tick} ticks).",
                ms(release_tick)
            ),
            format!(
                "{se}: jump and release {be} {:.0} ms after the jump ({release_tick} ticks).",
                ms(release_tick)
            ),
        ),
        Motion::Run {
            keys: k,
            walk,
            ticks,
        } => {
            let (kf, ke) = keys(k);
            let (wf, we) = if walk {
                (" en marchant (Maj)", " walking (Shift)")
            } else {
                ("", "")
            };
            (
                format!(
                    "{sf} : {kf}{wf} pendant {:.0} ms puis relâche {bf} sans t'arrêter.",
                    ms(ticks)
                ),
                format!(
                    "{se}: move {ke}{we} for {:.0} ms then release {be} without stopping.",
                    ms(ticks)
                ),
            )
        }
        Motion::RunJump {
            keys: k,
            run_ticks,
            release_tick,
        } => {
            let (kf, ke) = keys(k);
            (
                format!(
                    "{sf} : {kf} pendant {:.0} ms, saute sans relâcher, puis relâche {bf} {:.0} ms après le saut.",
                    ms(run_ticks),
                    ms(release_tick)
                ),
                format!(
                    "{se}: move {ke} for {:.0} ms, jump while moving, release {be} {:.0} ms after the jump.",
                    ms(run_ticks),
                    ms(release_tick)
                ),
            )
        }
        Motion::Release { .. } => (
            format!(
                "{sf} : lancer importé (vitesse enregistrée), {bf}. Non reproductible tel quel."
            ),
            format!("{se}: imported throw (recorded velocity), {be}. Not reproducible as such."),
        ),
    };
    InstructionStep {
        kind: StepKind::Throw,
        fr: mf,
        en: me,
    }
}

/// The full instructions: go to the callout, place, aim, throw.
pub fn instructions(
    anchor: &PositionAnchor,
    crosshair: Option<&CrosshairRef>,
    spec: &ThrowSpec,
    callout: Option<&str>,
    tick_ms: f32,
) -> Instructions {
    let mut steps = Vec::new();
    if let Some(c) = callout {
        steps.push(InstructionStep {
            kind: StepKind::Go,
            fr: format!("Va vers {c}."),
            en: format!("Go to {c}."),
        });
    }
    steps.extend(placement(anchor, spec));
    steps.push(aim(crosshair, spec));
    steps.push(throw(spec, tick_ms));
    Instructions { steps }
}
