//! Training commands: place a player at an exact spot with an exact aim, read
//! the exact state back, give equipment, reset, to practise a lineup.
//!
//! Positions: `setpos`/`getpos` use the feet (bottom centre of the player's
//! collision box, `MoveState::origin`). The collider is the box
//! `feet + hull_for(…)`; the camera is at the eye, `feet + eye_height` (which
//! follows the crouch). `getpos_exact` prints all three.
//!
//! Authoritative and deterministic: the server applies them through
//! `ps_sim_net::record::SimInput::Teleport`, so a replay reproduces them. The
//! simulation refuses them outside the `training` rules mode, for bots and
//! training targets, for dead players, and for any position where the player's
//! hull does not fit. Who may send them (rights, rate) is the server's job.

use ps_movement::MoveState;
use ps_movement::controller::hull_for;
use ps_rules::Mode;
use ps_sim_core::cmd::{Buttons, UserCmd};
use ps_sim_core::{PlayerId, Vec3, ViewAngles};
use serde::{Deserialize, Serialize};

use crate::player::Controller;
use crate::sim::Sim;
use ps_hitreg::PoseRecord;

/// Where to put the player: feet (bottom centre of the hull), aim and stance.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Teleport {
    pub feet: Vec3,
    pub view: ViewAngles,
    pub crouched: bool,
}

/// Equipment of a player in a training scenario: health, armour and the
/// weapons in hand (catalogue names of `configs/weapons.toml`). Every weapon
/// is given full; the first one listed is drawn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Loadout {
    pub health: i32,
    pub armor: u8,
    pub helmet: bool,
    pub weapons: Vec<String>,
}

/// One console command of a training session. `setang` takes a roll for
/// compatibility with common console habits; it must be 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TrainingCmd {
    /// `setpos x y z`: feet.
    SetPos(Vec3),
    /// `setang pitch yaw [0]`: degrees, Y up, yaw 0 = −Z, positive pitch up.
    SetAng(ViewAngles),
    /// `setstance standing|crouched`.
    SetStance { crouched: bool },
    /// `getpos`: prints the current placement as a command block.
    GetPos,
    /// `getpos_exact`: the block, plus feet, collider and camera with the
    /// exact bits of every number.
    GetPosExact,
    /// `getang`: `setang pitch yaw 0` of the current aim.
    GetAng,
    /// `lookat x y z`: aims the camera (the eye, at the current stance) at a
    /// world point.
    LookAt(Vec3),
    /// `getlookat`: the world point under the crosshair (first surface that
    /// stops a bullet), as a `lookat` command.
    GetLookAt,
    /// `getstate`: position, aim, velocity, stance, ground, health,
    /// equipment.
    GetState,
    /// `setvelocity x y z`: units per second.
    SetVelocity(Vec3),
    /// `give <id>`: a weapon or grenade of the catalogue, full, for free.
    Give(String),
    /// `reset_round`: grenades, smokes, fires and dropped items removed,
    /// players healed and refilled.
    ResetRound,
    /// `reset_position`: back to the last placement (`setpos`, `lookat`,
    /// `lineup_load`). Kept by the server, per connection.
    ResetPosition,
}

/// What a training command changes besides the placement. Recorded in
/// replays (`ps_sim_net::record::SimInput::Training`); append new variants
/// at the end, older ones keep their wire tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TrainingOp {
    SetVelocity(Vec3),
    Give(String),
    ResetRound,
}

/// Names of the training commands, for the console's completion and help.
pub const TRAINING_COMMANDS: [&str; 13] = [
    "setpos",
    "getpos",
    "getpos_exact",
    "setang",
    "getang",
    "lookat",
    "getlookat",
    "getstate",
    "setstance",
    "setvelocity",
    "give",
    "reset_round",
    "reset_position",
];

fn numbers<const N: usize>(args: &[&str], usage: &str) -> Result<[f32; N], String> {
    if args.len() != N {
        return Err(format!("usage : {usage}"));
    }
    let mut out = [0.0; N];
    for (o, a) in out.iter_mut().zip(args) {
        *o = a
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("nombre invalide « {a} » ; usage : {usage}"))?;
    }
    Ok(out)
}

impl TrainingCmd {
    /// Parses one console line. Unknown commands and malformed numbers are
    /// errors (the console shows the usage).
    pub fn parse(line: &str) -> Result<TrainingCmd, String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (cmd, args) = words.split_first().ok_or("commande vide")?;
        match *cmd {
            "setpos" => {
                let [x, y, z] = numbers(args, "setpos x y z")?;
                Ok(TrainingCmd::SetPos(Vec3::new(x, y, z)))
            }
            "setang" => {
                let usage = "setang pitch yaw [0]";
                let (pitch, yaw) = match args.len() {
                    2 => {
                        let [p, y] = numbers(args, usage)?;
                        (p, y)
                    }
                    _ => {
                        let [p, y, roll] = numbers(args, usage)?;
                        if roll != 0.0 {
                            return Err("roulis non pris en charge : mettre 0".into());
                        }
                        (p, y)
                    }
                };
                Ok(TrainingCmd::SetAng(ViewAngles { pitch, yaw }))
            }
            "setstance" => match args {
                ["standing"] => Ok(TrainingCmd::SetStance { crouched: false }),
                ["crouched"] => Ok(TrainingCmd::SetStance { crouched: true }),
                _ => Err("usage : setstance standing|crouched".into()),
            },
            "getpos" if args.is_empty() => Ok(TrainingCmd::GetPos),
            "getpos_exact" if args.is_empty() => Ok(TrainingCmd::GetPosExact),
            "getang" if args.is_empty() => Ok(TrainingCmd::GetAng),
            "getlookat" if args.is_empty() => Ok(TrainingCmd::GetLookAt),
            "getstate" if args.is_empty() => Ok(TrainingCmd::GetState),
            "reset_round" if args.is_empty() => Ok(TrainingCmd::ResetRound),
            "reset_position" if args.is_empty() => Ok(TrainingCmd::ResetPosition),
            "lookat" => {
                let [x, y, z] = numbers(args, "lookat x y z")?;
                Ok(TrainingCmd::LookAt(Vec3::new(x, y, z)))
            }
            "setvelocity" => {
                let [x, y, z] = numbers(args, "setvelocity x y z")?;
                Ok(TrainingCmd::SetVelocity(Vec3::new(x, y, z)))
            }
            "give" => match args {
                [id] if id.len() <= 32
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') =>
                {
                    Ok(TrainingCmd::Give(id.to_string()))
                }
                _ => Err("usage : give <identifiant du catalogue>".into()),
            },
            "getpos" | "getpos_exact" | "getang" | "getlookat" | "getstate" | "reset_round"
            | "reset_position" => Err(format!("« {cmd} » ne prend pas d'argument")),
            _ => Err(format!("commande inconnue « {cmd} »")),
        }
    }
}

impl Teleport {
    /// The placement after `cmd`, starting from `self` (the current one).
    /// `GetPos` changes nothing.
    /// Commands that only read the state, or act elsewhere, change nothing.
    /// `LookAt` needs the eye height: see [`Teleport::look_at`].
    pub fn with(self, cmd: TrainingCmd) -> Teleport {
        match cmd {
            TrainingCmd::SetPos(feet) => Teleport { feet, ..self },
            TrainingCmd::SetAng(view) => Teleport { view, ..self },
            TrainingCmd::SetStance { crouched } => Teleport { crouched, ..self },
            _ => self,
        }
    }

    /// Camera position of this placement: the eye of a player at rest
    /// (standing or fully crouched).
    pub fn eye(&self, mv: &ps_movement::MovementConfig) -> Vec3 {
        self.feet
            + Vec3::Y
                * if self.crouched {
                    mv.duck_eye_height
                } else {
                    mv.eye_height
                }
    }

    /// The aim that puts the crosshair on `point` from this placement's eye
    /// (engine convention, as `ps_sim_core::math::forward_to_angles`).
    pub fn look_at(
        self,
        point: Vec3,
        mv: &ps_movement::MovementConfig,
    ) -> Result<Teleport, String> {
        if !point.is_finite() {
            return Err("valeurs non finies".into());
        }
        let d = point - self.eye(mv);
        if d.length_squared() < 1e-6 {
            return Err("point confondu avec la caméra".into());
        }
        Ok(Teleport {
            view: ps_sim_core::math::forward_to_angles(d),
            ..self
        })
    }

    /// Console block reproducing this placement. Numbers are written with
    /// the shortest text that parses back to the same `f32`: no rounding, the
    /// lineup is reproduced bit for bit.
    pub fn console(&self) -> String {
        let stance = if self.crouched {
            "crouched"
        } else {
            "standing"
        };
        format!(
            "setpos {} {} {}\nsetang {} {} 0\nsetstance {stance}\n",
            self.feet.x, self.feet.y, self.feet.z, self.view.pitch, self.view.yaw
        )
    }

    /// Parses a block written by [`Self::console`] (or typed by hand), each
    /// line applied in order from `start`.
    pub fn parse_block(start: Teleport, text: &str) -> Result<Teleport, String> {
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .try_fold(start, |t, l| Ok(t.with(TrainingCmd::parse(l)?)))
    }
}

impl Sim {
    /// The current placement of a living player (`getpos`, and the state the
    /// server sends back to the client after a training command).
    pub fn training_placement(&self, id: PlayerId) -> Option<Teleport> {
        let p = self.player(id).filter(|p| p.alive)?;
        Some(Teleport {
            feet: p.mv.origin,
            view: p.view,
            crouched: p.mv.ducked,
        })
    }

    /// Places a human player (training mode only). The view is normalized
    /// (pitch clamped to ±89°, yaw wrapped); the velocity is zeroed.
    pub fn training_teleport(&mut self, id: PlayerId, t: Teleport) -> Result<(), String> {
        if self.mode() != Mode::Training {
            return Err("commande réservée aux sessions d'entraînement".into());
        }
        if !t.feet.is_finite() || !t.view.pitch.is_finite() || !t.view.yaw.is_finite() {
            return Err("valeurs non finies".into());
        }
        if !self.level.def.bounds().contains(t.feet) {
            return Err("position hors de la carte".into());
        }
        let p = self.player(id).ok_or("joueur inconnu")?;
        if p.controller != Controller::Human {
            return Err("seul un joueur humain peut être déplacé".into());
        }
        if !p.alive {
            return Err("joueur mort".into());
        }
        let (mins, maxs) = hull_for(&self.data.movement, t.crouched);
        if self.level.world.box_in_solid(t.feet, mins, maxs) {
            return Err("position dans un mur".into());
        }
        let view = t.view.normalized();
        let p = self.player_mut(id).ok_or("joueur inconnu")?;
        let mut mv = MoveState::new(t.feet);
        mv.ducked = t.crouched;
        mv.duck_amount = if t.crouched { 1.0 } else { 0.0 };
        p.mv = mv;
        p.view = view;
        // A lost command after the teleport holds the new aim and stance.
        p.last_cmd = UserCmd {
            buttons_start: Buttons(if t.crouched { Buttons::DUCK } else { 0 }),
            view_start: view,
            view_end: view,
            ..Default::default()
        };
        // Lag compensation must not interpolate across the jump.
        let pose = self.pose_of(id);
        let time = self.tick as f64;
        self.history[id.0 as usize].push(PoseRecord {
            time,
            pose,
            alive: true,
            teleported: true,
        });
        Ok(())
    }
}

/// `f32` bits in hexadecimal, so that a value can be checked bit for bit.
fn bits(v: f32) -> String {
    format!("{v} (0x{:08x})", v.to_bits())
}

impl Sim {
    /// Answer of a reading command (`getpos`, `getpos_exact`, `getang`,
    /// `getlookat`, `getstate`), `None` for the others.
    pub fn training_report(&self, id: PlayerId, cmd: &TrainingCmd) -> Option<String> {
        let p = self.player(id).filter(|p| p.alive)?;
        let t = self.training_placement(id)?;
        let mv = &self.data.movement;
        let eye = p.mv.eye(mv);
        Some(match cmd {
            TrainingCmd::GetPos => t.console(),
            TrainingCmd::GetAng => format!("setang {} {} 0\n", t.view.pitch, t.view.yaw),
            TrainingCmd::GetPosExact => {
                let (mins, maxs) = hull_for(mv, p.mv.ducked);
                let f = p.mv.origin;
                format!(
                    "{}// pieds   x={} y={} z={}\n// collision {} {} {} .. {} {} {}\n// caméra  x={} y={} z={}\n// visée   pitch={} yaw={}\n",
                    t.console(),
                    bits(f.x),
                    bits(f.y),
                    bits(f.z),
                    f.x + mins.x,
                    f.y + mins.y,
                    f.z + mins.z,
                    f.x + maxs.x,
                    f.y + maxs.y,
                    f.z + maxs.z,
                    bits(eye.x),
                    bits(eye.y),
                    bits(eye.z),
                    bits(t.view.pitch),
                    bits(t.view.yaw),
                )
            }
            TrainingCmd::GetLookAt => {
                let tr = self.level.world.trace_ray(
                    eye,
                    eye + p.view.forward() * 16_384.0,
                    ps_physics::world::TraceMask::Bullets,
                );
                if tr.fraction >= 1.0 {
                    "// rien sous le viseur (ciel)\n".into()
                } else {
                    format!("lookat {} {} {}\n", tr.end.x, tr.end.y, tr.end.z)
                }
            }
            TrainingCmd::GetState => {
                let cat = &self.data.catalog;
                let names = |ids: &mut dyn Iterator<Item = ps_weapons::WeaponId>| {
                    ids.map(|w| cat.get(w).id.clone())
                        .collect::<Vec<_>>()
                        .join(",")
                };
                let mut weapons = Vec::new();
                if let Some((w, _)) = p.inv.primary {
                    weapons.push(w);
                }
                if let Some((w, _)) = p.inv.secondary {
                    weapons.push(w);
                }
                let v = p.mv.velocity;
                format!(
                    "{}setvelocity {} {} {}\n// sol={} accroupi={:.3} vie={} armure={} arme={} armes=[{}] grenades=[{}] tick={}\n",
                    t.console(),
                    v.x,
                    v.y,
                    v.z,
                    p.mv.on_ground,
                    p.mv.duck_amount,
                    p.health,
                    p.armor,
                    p.active_weapon()
                        .map_or("-".into(), |w| cat.get(w).id.clone()),
                    names(&mut weapons.into_iter()),
                    names(&mut p.inv.grenades.iter().copied()),
                    self.tick,
                )
            }
            _ => return None,
        })
    }

    /// Applies a recorded training operation (training mode only, living
    /// human player).
    pub fn training_op(&mut self, id: PlayerId, op: &TrainingOp) -> Result<(), String> {
        use ps_weapons::{GunState, Slot, WeaponKind};
        if self.mode() != Mode::Training {
            return Err("commande réservée aux sessions d'entraînement".into());
        }
        match op {
            TrainingOp::ResetRound => {
                self.grenades.clear();
                self.smokes.clear();
                self.fires.clear();
                self.drops.clear();
                let cat = self.data.catalog.clone();
                for p in self.players.iter_mut().flatten() {
                    if p.controller != Controller::Human || !p.alive {
                        continue;
                    }
                    p.health = 100;
                    p.flash = (0.0, 0.0, 0.0);
                    if let Some((w, g)) = p.inv.primary.as_mut() {
                        *g = GunState::full(cat.get(*w));
                    }
                    if let Some((w, g)) = p.inv.secondary.as_mut() {
                        *g = GunState::full(cat.get(*w));
                    }
                }
                Ok(())
            }
            TrainingOp::SetVelocity(v) => {
                let max = self.data.movement.max_velocity;
                if !v.is_finite() || v.length() > max {
                    return Err(format!("vitesse hors limites (au plus {max})"));
                }
                let p = self.player_mut(id).ok_or("joueur inconnu")?;
                if p.controller != Controller::Human || !p.alive {
                    return Err("joueur absent ou mort".into());
                }
                p.mv.velocity = *v;
                if v.y > 0.0 {
                    p.mv.on_ground = false;
                }
                Ok(())
            }
            TrainingOp::Give(name) => {
                let data = self.data.clone();
                let cat = &data.catalog;
                let w = cat
                    .by_name(name)
                    .ok_or_else(|| format!("arme inconnue : {name}"))?;
                let def = cat.get(w);
                let max_g = cat.equipment.max_grenades as usize;
                let p = self.player_mut(id).ok_or("joueur inconnu")?;
                if p.controller != Controller::Human || !p.alive {
                    return Err("joueur absent ou mort".into());
                }
                match def.kind {
                    WeaponKind::Grenade => {
                        if p.inv.grenades.len() >= max_g
                            || p.inv.count_grenade(w) >= def.max_carry as usize
                        {
                            return Err("limite de grenades".into());
                        }
                        p.inv.grenades.push(w);
                    }
                    WeaponKind::Knife | WeaponKind::Bomb => {
                        return Err("objet non disponible".into());
                    }
                    _ => {
                        let entry = Some((w, GunState::full(def)));
                        if def.slot == Slot::Primary {
                            p.inv.primary = entry;
                        } else {
                            p.inv.secondary = entry;
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// Equips a living player for a scenario (training mode only): health
    /// (1–100), armour (0–100), helmet, weapons. The previous weapons are
    /// removed (knife and bomb kept); nothing is paid.
    pub fn training_loadout(&mut self, id: PlayerId, l: &Loadout) -> Result<(), String> {
        use ps_weapons::{GunState, HandState, Slot, WeaponKind};
        if self.mode() != Mode::Training {
            return Err("commande réservée aux sessions d'entraînement".into());
        }
        if !(1..=100).contains(&l.health) || l.armor > 100 || l.weapons.len() > 8 {
            return Err("équipement hors limites".into());
        }
        let data = self.data.clone();
        let cat = &data.catalog;
        let mut ids = Vec::new();
        for name in &l.weapons {
            let w = cat
                .by_name(name)
                .ok_or_else(|| format!("arme inconnue : {name}"))?;
            ids.push(w);
        }
        let now = self.now();
        let p = self.player_mut(id).ok_or("joueur inconnu")?;
        if p.controller == Controller::Dummy || !p.alive {
            return Err("joueur absent ou mort".into());
        }
        p.health = l.health;
        p.armor = l.armor;
        p.helmet = l.helmet && l.armor > 0;
        p.inv.primary = None;
        p.inv.secondary = None;
        p.inv.grenades.clear();
        let mut first = None;
        for w in ids {
            let def = cat.get(w);
            match def.kind {
                WeaponKind::Grenade => p.inv.grenades.push(w),
                WeaponKind::Knife | WeaponKind::Bomb => {}
                _ if def.slot == Slot::Primary => p.inv.primary = Some((w, GunState::full(def))),
                _ => p.inv.secondary = Some((w, GunState::full(def))),
            }
            if first.is_none() && !matches!(def.kind, WeaponKind::Knife | WeaponKind::Bomb) {
                first = Some(w);
            }
        }
        if let Some(w) = first {
            let def = cat.get(w);
            p.last_slot = p.active;
            p.active = if def.kind == WeaponKind::Grenade {
                Slot::Grenade
            } else {
                def.slot
            };
            p.grenade_index = 0;
            p.hand = HandState::deploy(def, now, None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_block_round_trips_exactly() {
        let t = Teleport {
            feet: Vec3::new(-1712.0, 0.03125, -551.703_74),
            view: ViewAngles {
                pitch: 55.625,
                yaw: -15.850_809,
            },
            crouched: true,
        };
        let start = Teleport {
            feet: Vec3::ZERO,
            view: ViewAngles::default(),
            crouched: false,
        };
        assert_eq!(Teleport::parse_block(start, &t.console()), Ok(t));
        for x in [0.1f32, 1.0 / 3.0, 1e-7, 12345.679, -0.0] {
            let p = Teleport {
                feet: Vec3::splat(x),
                ..t
            };
            assert_eq!(Teleport::parse_block(start, &p.console()), Ok(p), "{x}");
        }
    }

    #[test]
    fn commands_parse_and_errors_are_explained() {
        assert_eq!(
            TrainingCmd::parse("setpos 1 2.5 -3"),
            Ok(TrainingCmd::SetPos(Vec3::new(1.0, 2.5, -3.0)))
        );
        assert_eq!(
            TrainingCmd::parse("  setang 10 20  "),
            Ok(TrainingCmd::SetAng(ViewAngles {
                pitch: 10.0,
                yaw: 20.0
            }))
        );
        assert_eq!(TrainingCmd::parse("getpos"), Ok(TrainingCmd::GetPos));
        assert!(
            TrainingCmd::parse("setang 10 20 5")
                .unwrap_err()
                .contains("roulis")
        );
        assert!(
            TrainingCmd::parse("setpos 1 2")
                .unwrap_err()
                .contains("usage")
        );
        assert!(
            TrainingCmd::parse("setpos 1 2 NaN")
                .unwrap_err()
                .contains("invalide")
        );
        assert!(
            TrainingCmd::parse("setpos 1 2 inf")
                .unwrap_err()
                .contains("invalide")
        );
        assert!(
            TrainingCmd::parse("setstance prone")
                .unwrap_err()
                .contains("usage")
        );
        assert!(
            TrainingCmd::parse("noclip")
                .unwrap_err()
                .contains("inconnue")
        );
        assert!(TrainingCmd::parse("").is_err());
    }

    #[test]
    fn phase4_commands_parse() {
        use TrainingCmd as C;
        assert_eq!(C::parse("getpos_exact"), Ok(C::GetPosExact));
        assert_eq!(C::parse("getang"), Ok(C::GetAng));
        assert_eq!(C::parse("getlookat"), Ok(C::GetLookAt));
        assert_eq!(C::parse("getstate"), Ok(C::GetState));
        assert_eq!(C::parse("reset_round"), Ok(C::ResetRound));
        assert_eq!(C::parse("reset_position"), Ok(C::ResetPosition));
        assert_eq!(
            C::parse("lookat 1 -2.5 3e2"),
            Ok(C::LookAt(Vec3::new(1.0, -2.5, 300.0)))
        );
        assert_eq!(
            C::parse("setvelocity 0 250 -10"),
            Ok(C::SetVelocity(Vec3::new(0.0, 250.0, -10.0)))
        );
        assert_eq!(C::parse("give smoke"), Ok(C::Give("smoke".into())));
        // Only catalogue-like identifiers, nothing else smuggled in.
        assert!(C::parse("give smoke; quit").is_err());
        assert!(C::parse("give").is_err());
        assert!(C::parse("give a b").is_err());
        assert!(C::parse(&format!("give {}", "x".repeat(33))).is_err());
        assert!(C::parse("getstate now").unwrap_err().contains("argument"));
        assert!(C::parse("lookat 1 2").unwrap_err().contains("usage"));
        assert!(C::parse("setvelocity 1 2 NaN").is_err());
        // Every listed command name is known to the parser.
        for name in TRAINING_COMMANDS {
            assert!(
                !C::parse(name).err().is_some_and(|e| e.contains("inconnue")),
                "{name}"
            );
        }
    }
}
