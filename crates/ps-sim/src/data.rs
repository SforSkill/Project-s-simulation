//! Game data loaded from the data directory (`configs/`, `maps/`).

use ps_movement::MovementConfig;
use ps_physics::map::MapDef;
use ps_physics::material::MaterialTable;
use ps_rules::{RulesConfig, RulesFile};
use ps_weapons::Catalog;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct GameData {
    pub catalog: Catalog,
    pub materials: MaterialTable,
    pub movement: MovementConfig,
    pub rules: RulesFile,
    pub maps: BTreeMap<String, MapDef>,
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Texts of the data files, for a host without a file system (browser, WASM):
/// the same content as `configs/*.toml` and `maps/*.ron`.
#[derive(Debug, Clone, Copy)]
pub struct DataSources<'a> {
    pub weapons: &'a str,
    pub materials: &'a str,
    pub movement: &'a str,
    pub rules: &'a str,
    /// `(label for errors, RON text)` for every map.
    pub maps: &'a [(&'a str, &'a str)],
}

impl GameData {
    /// Loads and validates everything under `dir` (which contains `configs/` and `maps/`).
    pub fn load(dir: &Path) -> Result<GameData, String> {
        let cfg = dir.join("configs");
        let weapons = read(&cfg.join("weapons.toml"))?;
        let materials = read(&cfg.join("materials.toml"))?;
        let movement = read(&cfg.join("movement.toml"))?;
        let rules = read(&cfg.join("rules.toml"))?;
        let mdir = dir.join("maps");
        let mut entries: Vec<_> = std::fs::read_dir(&mdir)
            .map_err(|e| format!("{}: {e}", mdir.display()))?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("ron"))
            .collect();
        entries.sort();
        let mut texts = Vec::with_capacity(entries.len());
        for p in &entries {
            texts.push((p.display().to_string(), read(p)?));
        }
        if texts.is_empty() {
            return Err(format!("no map found in {}", mdir.display()));
        }
        let maps: Vec<(&str, &str)> = texts
            .iter()
            .map(|(l, t)| (l.as_str(), t.as_str()))
            .collect();
        Self::from_sources(&DataSources {
            weapons: &weapons,
            materials: &materials,
            movement: &movement,
            rules: &rules,
            maps: &maps,
        })
    }

    /// Parses and validates the data files' texts (same checks as [`Self::load`]).
    pub fn from_sources(src: &DataSources) -> Result<GameData, String> {
        let catalog = Catalog::from_toml(src.weapons).map_err(|e| format!("weapons.toml: {e}"))?;
        let materials: MaterialTable =
            toml::from_str(src.materials).map_err(|e| format!("materials.toml: {e}"))?;
        materials.validate()?;
        if materials.materials.first().map(|m| m.name.as_str()) != Some("clip") {
            return Err("materials.toml: the first material must be \"clip\"".into());
        }
        let movement: MovementConfig =
            toml::from_str(src.movement).map_err(|e| format!("movement.toml: {e}"))?;
        movement.validate()?;
        let rules = RulesFile::from_toml(src.rules).map_err(|e| format!("rules.toml: {e}"))?;
        let mut maps = BTreeMap::new();
        for (label, text) in src.maps {
            let map: MapDef = ron::from_str(text).map_err(|e| format!("{label}: {e}"))?;
            maps.insert(map.name.clone(), map);
        }
        if maps.is_empty() {
            return Err("no map given".into());
        }
        Ok(GameData {
            catalog,
            materials,
            movement,
            rules,
            maps,
        })
    }

    pub fn rules_profile(&self, name: &str) -> Result<RulesConfig, String> {
        self.rules.profiles.get(name).cloned().ok_or_else(|| {
            format!(
                "unknown rules profile '{name}' (available: {})",
                self.rules
                    .profiles
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }

    /// Stable fingerprint of the gameplay data, exchanged at connection time so a
    /// client with different configs/maps is refused (prediction would diverge).
    pub fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |s: &str| {
            for b in s.bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        feed(&format!("{:?}", self.catalog));
        feed(&format!("{:?}", self.materials));
        feed(&format!("{:?}", self.movement));
        for m in self.maps.values() {
            feed(&format!("{m:?}"));
        }
        h
    }
}
