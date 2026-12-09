//! Parametric frame configuration, user/AI overrides and partial patches.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::materials;

pub const WHEELBASE_LENGTH_RANGE: (f64, f64) = (54.0, 80.0);
pub const WHEELBASE_WIDTH_RANGE: (f64, f64) = (40.0, 64.0);
pub const COCKPIT_HALF_WIDTH_RANGE: (f64, f64) = (8.0, 14.0);
pub const BELTLINE_HEIGHT_RANGE: (f64, f64) = (9.0, 15.0);
pub const ROLL_CAGE_HEIGHT_RANGE: (f64, f64) = (32.0, 44.0);
pub const DASH_HEIGHT_RANGE: (f64, f64) = (15.0, 24.0);

pub const DEFAULT_COCKPIT_HALF_WIDTH: f64 = 10.0;
pub const DEFAULT_BELTLINE_HEIGHT: f64 = 11.5;
pub const DEFAULT_ROLL_CAGE_HEIGHT: f64 = 37.5;
pub const DEFAULT_DASH_HEIGHT: f64 = 18.5;

/// Minimum rise of the dash hoop crown above the beltline rail, inches.
pub const MIN_DASH_RISE: f64 = 4.0;
/// Minimum rise of the roll hoop crown above the beltline rail, inches.
pub const MIN_CAGE_RISE: f64 = 16.0;

/// Bolt sizes accepted on flanges.
pub const BOLT_SIZES: [&str; 4] = ["1/4", "5/16", "3/8", "1/2"];

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ConfigError {
    #[error("invalid frame config: {0}")]
    Invalid(String),
}

fn invalid<T>(msg: String) -> Result<T, ConfigError> {
    Err(ConfigError::Invalid(msg))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FrameConfig {
    pub name: String,
    /// Front-to-rear axle distance, inches (54.0 ..= 80.0, default 64.0).
    pub wheelbase_length: f64,
    /// Track width, wheel center-to-center, inches (40.0 ..= 64.0, default 50.0).
    pub wheelbase_width: f64,
    /// `"4130"`, `"1020_dom"`, `"a513"`, `"6061_t6"`.
    pub material: String,
    pub include_roll_cage: bool,
    pub include_sidepods: bool,
    pub include_belly_pan: bool,
    /// Custom user/AI mutations.
    pub overrides: DesignOverrides,
}

impl Default for FrameConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            wheelbase_length: 64.0,
            wheelbase_width: 50.0,
            material: "4130".into(),
            include_roll_cage: true,
            include_sidepods: true,
            include_belly_pan: false,
            overrides: DesignOverrides::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DesignOverrides {
    /// Cockpit rail half-width (centerline to rail centerline), default 10.0" (8.0..=14.0).
    pub cockpit_half_width: Option<f64>,
    /// Upper beltline rail centerline height, default 11.5" (9.0..=15.0).
    pub beltline_height: Option<f64>,
    /// Main roll hoop crown centerline height, default 37.5" (32.0..=44.0).
    pub roll_cage_height: Option<f64>,
    /// Dash hoop crown centerline height, default 18.5" (15.0..=24.0).
    pub dash_height: Option<f64>,
    /// Arbitrary user/AI added tubes.
    pub custom_tubes: Vec<CustomTube>,
    /// Stock tubes (or whole bent runs) suppressed by the user/AI.
    pub removed_tube_ids: Vec<String>,
    pub flange_overrides: Vec<FlangeOverride>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TubeTier {
    /// Primary structural tube (1.25" OD).
    #[serde(alias = "primary", alias = "PRIMARY")]
    Primary,
    /// Secondary bracing tube (1.0" OD).
    #[default]
    #[serde(alias = "secondary", alias = "SECONDARY")]
    Secondary,
}

impl TubeTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            TubeTier::Primary => "primary",
            TubeTier::Secondary => "secondary",
        }
    }
}

fn default_bolt() -> String {
    "5/16".into()
}

fn default_custom_weldment() -> String {
    "Custom Accessory".into()
}

/// A bolt-on flange welded to the end of a custom tube.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FlangeSpec {
    #[serde(default)]
    pub name: String,
    /// Bolt size: `"1/4"`, `"5/16"`, `"3/8"` or `"1/2"`.
    #[serde(default = "default_bolt")]
    pub bolt: String,
    /// Use the light flange sheet instead of the structural one.
    #[serde(default)]
    pub light: bool,
    /// Optional square plate size override, inches.
    #[serde(default)]
    pub size_in: Option<f64>,
}

impl Default for FlangeSpec {
    fn default() -> Self {
        Self { name: String::new(), bolt: default_bolt(), light: false, size_in: None }
    }
}

/// Override of a stock (or custom) flange, addressed by its joint id.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FlangeOverride {
    pub joint_id: String,
    pub name: Option<String>,
    pub bolt: Option<String>,
    pub light: Option<bool>,
    pub size_in: Option<f64>,
    /// Remove the flange plate entirely (the tube end stays).
    pub remove: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CustomTube {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// >= 2 points (inches); interior vertices become rotary-draw bends.
    pub points: Vec<[f64; 3]>,
    #[serde(default)]
    pub tier: TubeTier,
    /// e.g. "Main Chassis", "Removable Roll Cage", "Custom Accessory".
    #[serde(default = "default_custom_weldment")]
    pub weldment: String,
    #[serde(default)]
    pub flange_start: Option<FlangeSpec>,
    #[serde(default)]
    pub flange_end: Option<FlangeSpec>,
}

/// Partial update: every field is optional. Used by sliders, MCP tools and LLM chat.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ConfigPatch {
    pub name: Option<String>,
    pub wheelbase_length: Option<f64>,
    pub wheelbase_width: Option<f64>,
    pub material: Option<String>,
    pub include_roll_cage: Option<bool>,
    pub include_sidepods: Option<bool>,
    pub include_belly_pan: Option<bool>,
    pub cockpit_half_width: Option<f64>,
    pub beltline_height: Option<f64>,
    pub roll_cage_height: Option<f64>,
    pub dash_height: Option<f64>,
    /// Override names to reset to their defaults: `"cockpit_half_width"`, `"beltline_height"`,
    /// `"roll_cage_height"`, `"dash_height"`, `"custom_tubes"`, `"removed_tube_ids"`,
    /// `"flange_overrides"` or `"all"`.
    pub clear_overrides: Vec<String>,
    /// Replace the whole override block (applied before the granular fields below).
    pub overrides: Option<DesignOverrides>,
    /// Add custom tubes (a tube with an existing id replaces it).
    pub add_custom_tubes: Vec<CustomTube>,
    /// Remove tubes: custom tubes are deleted, stock tubes are suppressed.
    pub remove_tube_ids: Vec<String>,
    /// Un-suppress previously removed stock tubes.
    pub restore_tube_ids: Vec<String>,
    /// Add or replace flange overrides (keyed by `joint_id`).
    pub set_flange_overrides: Vec<FlangeOverride>,
    /// Drop flange overrides for these joint ids.
    pub clear_flange_override_joint_ids: Vec<String>,
}

fn check_range(name: &str, v: f64, (lo, hi): (f64, f64)) -> Result<(), ConfigError> {
    if !v.is_finite() || v < lo || v > hi {
        return invalid(format!("{name} must be {lo}..{hi} in (got {v})"));
    }
    Ok(())
}

fn check_flange(ctx: &str, bolt: &str, size: Option<f64>) -> Result<(), ConfigError> {
    if !BOLT_SIZES.contains(&bolt) {
        return invalid(format!("{ctx}: bolt must be one of {BOLT_SIZES:?} (got {bolt:?})"));
    }
    if let Some(s) = size
        && (!s.is_finite() || !(2.0..=8.0).contains(&s)) {
            return invalid(format!("{ctx}: flange size_in must be 2..8 in (got {s})"));
        }
    Ok(())
}

impl FrameConfig {
    pub fn cockpit_half_width(&self) -> f64 {
        self.overrides.cockpit_half_width.unwrap_or(DEFAULT_COCKPIT_HALF_WIDTH)
    }
    pub fn beltline_height(&self) -> f64 {
        self.overrides.beltline_height.unwrap_or(DEFAULT_BELTLINE_HEIGHT)
    }
    pub fn roll_cage_height(&self) -> f64 {
        self.overrides.roll_cage_height.unwrap_or(DEFAULT_ROLL_CAGE_HEIGHT)
    }
    pub fn dash_height(&self) -> f64 {
        self.overrides.dash_height.unwrap_or(DEFAULT_DASH_HEIGHT)
    }

    /// Validate every parameter range, the material key and all overrides.
    pub fn validate(&self) -> Result<(), ConfigError> {
        check_range("wheelbase_length", self.wheelbase_length, WHEELBASE_LENGTH_RANGE)?;
        check_range("wheelbase_width", self.wheelbase_width, WHEELBASE_WIDTH_RANGE)?;
        if materials::get_material(&self.material).is_none() {
            return invalid(format!(
                "material must be one of {:?} (got {:?})",
                materials::material_keys(),
                self.material
            ));
        }
        let o = &self.overrides;
        if let Some(v) = o.cockpit_half_width {
            check_range("cockpit_half_width", v, COCKPIT_HALF_WIDTH_RANGE)?;
        }
        if let Some(v) = o.beltline_height {
            check_range("beltline_height", v, BELTLINE_HEIGHT_RANGE)?;
        }
        if let Some(v) = o.roll_cage_height {
            check_range("roll_cage_height", v, ROLL_CAGE_HEIGHT_RANGE)?;
        }
        if let Some(v) = o.dash_height {
            check_range("dash_height", v, DASH_HEIGHT_RANGE)?;
        }
        if self.dash_height() < self.beltline_height() + MIN_DASH_RISE {
            return invalid(format!(
                "dash_height ({}) must be at least {MIN_DASH_RISE} in above beltline_height ({})",
                self.dash_height(),
                self.beltline_height()
            ));
        }
        if self.include_roll_cage && self.roll_cage_height() < self.beltline_height() + MIN_CAGE_RISE {
            return invalid(format!(
                "roll_cage_height ({}) must be at least {MIN_CAGE_RISE} in above beltline_height ({})",
                self.roll_cage_height(),
                self.beltline_height()
            ));
        }

        let mut seen: Vec<&str> = Vec::new();
        for ct in &o.custom_tubes {
            let id = ct.id.as_str();
            if id.is_empty()
                || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return invalid(format!(
                    "custom tube id {id:?} must be non-empty and use only letters, digits, '_' or '-'"
                ));
            }
            if seen.contains(&id) {
                return invalid(format!("duplicate custom tube id {id:?}"));
            }
            seen.push(id);
            if ct.points.len() < 2 {
                return invalid(format!("custom tube {id:?} needs at least 2 points"));
            }
            if ct.points.len() > 12 {
                return invalid(format!("custom tube {id:?} has too many points (max 12)"));
            }
            for p in &ct.points {
                if p.iter().any(|c| !c.is_finite() || c.abs() > 250.0) {
                    return invalid(format!("custom tube {id:?} has a non-finite or out-of-range point"));
                }
            }
            for w in ct.points.windows(2) {
                let d = ((w[1][0] - w[0][0]).powi(2)
                    + (w[1][1] - w[0][1]).powi(2)
                    + (w[1][2] - w[0][2]).powi(2))
                .sqrt();
                if d < 0.25 {
                    return invalid(format!(
                        "custom tube {id:?} has a zero-length segment (consecutive points {d:.3} in apart)"
                    ));
                }
            }
            if ct.weldment.trim().is_empty() {
                return invalid(format!("custom tube {id:?} needs a weldment name"));
            }
            for (tag, f) in [("flange_start", &ct.flange_start), ("flange_end", &ct.flange_end)] {
                if let Some(f) = f {
                    check_flange(&format!("custom tube {id:?} {tag}"), &f.bolt, f.size_in)?;
                }
            }
        }
        for fo in &o.flange_overrides {
            if fo.joint_id.is_empty() {
                return invalid("flange override needs a joint_id".into());
            }
            if let Some(b) = &fo.bolt {
                check_flange(&format!("flange override {:?}", fo.joint_id), b, fo.size_in)?;
            } else {
                check_flange(&format!("flange override {:?}", fo.joint_id), "5/16", fo.size_in)?;
            }
        }
        Ok(())
    }

    /// Merge a partial patch into this config. Does not validate; call [`Self::validate`]
    /// (or `build_frame`) afterwards.
    pub fn apply_patch(&mut self, patch: &ConfigPatch) {
        if let Some(v) = &patch.name {
            self.name = v.clone();
        }
        if let Some(v) = patch.wheelbase_length {
            self.wheelbase_length = v;
        }
        if let Some(v) = patch.wheelbase_width {
            self.wheelbase_width = v;
        }
        if let Some(v) = &patch.material {
            self.material = v.clone();
        }
        if let Some(v) = patch.include_roll_cage {
            self.include_roll_cage = v;
        }
        if let Some(v) = patch.include_sidepods {
            self.include_sidepods = v;
        }
        if let Some(v) = patch.include_belly_pan {
            self.include_belly_pan = v;
        }
        if let Some(o) = &patch.overrides {
            self.overrides = o.clone();
        }
        let o = &mut self.overrides;
        for key in &patch.clear_overrides {
            match key.as_str() {
                "cockpit_half_width" => o.cockpit_half_width = None,
                "beltline_height" => o.beltline_height = None,
                "roll_cage_height" => o.roll_cage_height = None,
                "dash_height" => o.dash_height = None,
                "custom_tubes" => o.custom_tubes.clear(),
                "removed_tube_ids" => o.removed_tube_ids.clear(),
                "flange_overrides" => o.flange_overrides.clear(),
                "all" => *o = DesignOverrides::default(),
                _ => {}
            }
        }
        if let Some(v) = patch.cockpit_half_width {
            o.cockpit_half_width = Some(v);
        }
        if let Some(v) = patch.beltline_height {
            o.beltline_height = Some(v);
        }
        if let Some(v) = patch.roll_cage_height {
            o.roll_cage_height = Some(v);
        }
        if let Some(v) = patch.dash_height {
            o.dash_height = Some(v);
        }
        for ct in &patch.add_custom_tubes {
            if let Some(existing) = o.custom_tubes.iter_mut().find(|t| t.id == ct.id) {
                *existing = ct.clone();
            } else {
                o.custom_tubes.push(ct.clone());
            }
            // Adding a tube under a suppressed id lifts the suppression.
            o.removed_tube_ids.retain(|r| r != &ct.id);
        }
        for id in &patch.remove_tube_ids {
            let before = o.custom_tubes.len();
            o.custom_tubes.retain(|t| &t.id != id);
            if o.custom_tubes.len() == before && !o.removed_tube_ids.contains(id) {
                o.removed_tube_ids.push(id.clone());
            }
        }
        for id in &patch.restore_tube_ids {
            o.removed_tube_ids.retain(|r| r != id);
        }
        for fo in &patch.set_flange_overrides {
            if let Some(existing) = o.flange_overrides.iter_mut().find(|f| f.joint_id == fo.joint_id) {
                *existing = fo.clone();
            } else {
                o.flange_overrides.push(fo.clone());
            }
        }
        for jid in &patch.clear_flange_override_joint_ids {
            o.flange_overrides.retain(|f| &f.joint_id != jid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_sloth_kart_baseline() {
        let c = FrameConfig::default();
        assert_eq!(c.wheelbase_length, 64.0);
        assert_eq!(c.wheelbase_width, 50.0);
        assert_eq!(c.material, "4130");
        assert!(c.include_roll_cage && c.include_sidepods && !c.include_belly_pan);
        c.validate().unwrap();
    }

    #[test]
    fn validate_rejects_out_of_range() {
        let c = FrameConfig { wheelbase_length: 90.0, ..Default::default() };
        assert!(c.validate().is_err());
        let c = FrameConfig { material: "unobtanium".into(), ..Default::default() };
        assert!(c.validate().is_err());
        let mut c = FrameConfig::default();
        c.overrides.cockpit_half_width = Some(20.0);
        assert!(c.validate().is_err());
        let mut c = FrameConfig::default();
        c.overrides.beltline_height = Some(15.0);
        c.overrides.dash_height = Some(15.0);
        assert!(c.validate().is_err());
        let mut c = FrameConfig::default();
        c.overrides.custom_tubes.push(CustomTube {
            id: "x".into(),
            name: String::new(),
            points: vec![[0.0, 0.0, 0.0]],
            tier: TubeTier::Secondary,
            weldment: "Custom Accessory".into(),
            flange_start: None,
            flange_end: None,
        });
        assert!(c.validate().is_err());
    }

    #[test]
    fn patch_from_partial_json_updates_everything() {
        let mut c = FrameConfig::default();
        let patch: ConfigPatch = serde_json::from_str(
            r#"{
                "wheelbase_length": 70, "material": "1020_dom", "include_belly_pan": true,
                "roll_cage_height": 40.0,
                "add_custom_tubes": [{"id": "bar1", "points": [[20,-10,11.5],[20,10,11.5]], "tier": "primary"}],
                "remove_tube_ids": ["fw_diag"]
            }"#,
        )
        .unwrap();
        c.apply_patch(&patch);
        assert_eq!(c.wheelbase_length, 70.0);
        assert_eq!(c.material, "1020_dom");
        assert!(c.include_belly_pan);
        assert_eq!(c.overrides.roll_cage_height, Some(40.0));
        assert_eq!(c.overrides.custom_tubes.len(), 1);
        assert_eq!(c.overrides.custom_tubes[0].tier, TubeTier::Primary);
        assert_eq!(c.overrides.custom_tubes[0].weldment, "Custom Accessory");
        assert_eq!(c.overrides.removed_tube_ids, vec!["fw_diag"]);
        c.validate().unwrap();

        // Removing a custom tube deletes it; restoring a stock tube un-suppresses it.
        let p2 = ConfigPatch {
            remove_tube_ids: vec!["bar1".into()],
            restore_tube_ids: vec!["fw_diag".into()],
            clear_overrides: vec!["roll_cage_height".into()],
            ..Default::default()
        };
        c.apply_patch(&p2);
        assert!(c.overrides.custom_tubes.is_empty());
        assert!(c.overrides.removed_tube_ids.is_empty());
        assert_eq!(c.overrides.roll_cage_height, None);
    }

    #[test]
    fn config_round_trips_and_accepts_partial_json() {
        let c = FrameConfig::default();
        let s = serde_json::to_string(&c).unwrap();
        let back: FrameConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(c, back);
        let partial: FrameConfig = serde_json::from_str(r#"{"wheelbase_length": 58.0}"#).unwrap();
        assert_eq!(partial.wheelbase_width, 50.0);
    }
}
