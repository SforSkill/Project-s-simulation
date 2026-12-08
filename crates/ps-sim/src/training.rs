//! Training commands (`setpos`, `setang`, `setstance`): place a player at an
//! exact spot with an exact aim, to practise a lineup.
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
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum TrainingCmd {
    /// `setpos x y z`: feet.
    SetPos(Vec3),
    /// `setang pitch yaw [0]`: degrees, Y up, yaw 0 = −Z, positive pitch up.
    SetAng(ViewAngles),
    /// `setstance standing|crouched`.
    SetStance { crouched: bool },
    /// `getpos`: prints the current placement as a command block.
    GetPos,
}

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
            _ => Err(format!("commande inconnue « {cmd} »")),
        }
    }
}

impl Teleport {
    /// The placement after `cmd`, starting from `self` (the current one).
    /// `GetPos` changes nothing.
    pub fn with(self, cmd: TrainingCmd) -> Teleport {
        match cmd {
            TrainingCmd::SetPos(feet) => Teleport { feet, ..self },
            TrainingCmd::SetAng(view) => Teleport { view, ..self },
            TrainingCmd::SetStance { crouched } => Teleport { crouched, ..self },
            TrainingCmd::GetPos => self,
        }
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

impl Sim {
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
}
