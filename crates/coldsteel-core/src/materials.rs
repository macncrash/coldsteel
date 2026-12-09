//! Vendor-neutral material catalog.
//!
//! Every preset is described by physical, standards-based properties (ASTM / AMS spec,
//! density, strength, tube sizes, rotary-draw bend radius) so any tube shop can quote it.
//! Vendor catalog IDs (`oshcut_ids`) are strictly optional metadata and are never required
//! by any ColdSteel code path.

use serde::{Deserialize, Serialize};

/// Optional OSH Cut catalog IDs (only used by the opt-in OSH Cut adapter).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct OshCutIds {
    pub primary_tube: u32,
    pub secondary_tube: u32,
    pub flange_sheet: u32,
    pub light_flange_sheet: u32,
    pub cover_sheet: u32,
}

/// A complete tube + sheet material preset for one frame build.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MaterialPreset {
    /// Stable key: `"4130"`, `"1020_dom"`, `"a513"`, `"6061_t6"`.
    pub key: String,
    pub label: String,
    /// Tube alloy / temper, e.g. `"4130 Chromoly, Condition N"`.
    pub tube_alloy: String,
    /// Governing tube specification, e.g. `"ASTM A519 / AMS 6360"`.
    pub tube_spec: String,
    /// Tube density, lb/in^3.
    pub density_lb_in3: f64,
    /// Minimum yield strength, ksi.
    pub yield_ksi: f64,
    /// Minimum ultimate tensile strength, ksi.
    pub tensile_ksi: f64,
    pub is_aluminum: bool,

    pub primary_od_in: f64,
    pub primary_wall_in: f64,
    /// Rotary-draw centerline bend radius for the primary tube, inches.
    pub primary_clr_in: f64,
    /// Minimum straight (clamp length) between bends for the primary tube, inches.
    pub primary_min_straight_in: f64,

    pub secondary_od_in: f64,
    pub secondary_wall_in: f64,
    pub secondary_clr_in: f64,
    pub secondary_min_straight_in: f64,

    /// Sheet alloy for flanges & covers, e.g. `"A36 HRPO"`.
    pub sheet_alloy: String,
    pub sheet_spec: String,
    /// Short key used in sheet group names (`"a36"`, `"6061"`).
    pub sheet_key: String,
    pub sheet_density_lb_in3: f64,
    pub sheet_yield_ksi: f64,
    /// Structural flange plate thickness, inches.
    pub flange_thickness_in: f64,
    /// Light-duty flange plate thickness, inches.
    pub light_flange_thickness_in: f64,
    /// Belly pan / cover sheet thickness, inches.
    pub cover_thickness_in: f64,

    /// Welding / fabrication note printed on RFQ sheets.
    pub fab_note: String,

    /// Optional vendor IDs. `None` is always valid.
    #[serde(default)]
    pub oshcut_ids: Option<OshCutIds>,
}

impl MaterialPreset {
    /// Sheet group key shared by `FlatPlateSpec::sheet_group`, e.g. `"0.188_a36"`.
    pub fn sheet_group(&self, thickness_in: f64) -> String {
        format!("{:.3}_{}", thickness_in, self.sheet_key)
    }

    /// Full sheet material callout, e.g. `"A36 HRPO (ASTM A36 / A1011)"`.
    pub fn sheet_material_spec(&self) -> String {
        format!("{} ({})", self.sheet_alloy, self.sheet_spec)
    }

    /// Full tube material callout.
    pub fn tube_material_spec(&self) -> String {
        format!("{} ({})", self.tube_alloy, self.tube_spec)
    }
}

/// Weight of a round tube: `pi/4 * (OD^2 - ID^2) * length * density`.
pub fn tube_weight_lb(od_in: f64, wall_in: f64, length_in: f64, density_lb_in3: f64) -> f64 {
    let id = (od_in - 2.0 * wall_in).max(0.0);
    std::f64::consts::FRAC_PI_4 * (od_in * od_in - id * id) * length_in * density_lb_in3
}

/// Weight of a flat plate: `area * thickness * density`.
pub fn plate_weight_lb(area_in2: f64, thickness_in: f64, density_lb_in3: f64) -> f64 {
    area_in2 * thickness_in * density_lb_in3
}

const STEEL_DENSITY: f64 = 0.2836;
const ALUMINUM_DENSITY: f64 = 0.0975;

fn steel_sheet(p: &mut MaterialPreset) {
    p.sheet_alloy = "A36 HRPO Steel".into();
    p.sheet_spec = "ASTM A36 / A1011 CS, hot-rolled pickled & oiled".into();
    p.sheet_key = "a36".into();
    p.sheet_density_lb_in3 = STEEL_DENSITY;
    p.sheet_yield_ksi = 36.0;
    p.flange_thickness_in = 0.188;
    p.light_flange_thickness_in = 0.120;
    p.cover_thickness_in = 0.120;
}

fn blank() -> MaterialPreset {
    MaterialPreset {
        key: String::new(),
        label: String::new(),
        tube_alloy: String::new(),
        tube_spec: String::new(),
        density_lb_in3: STEEL_DENSITY,
        yield_ksi: 0.0,
        tensile_ksi: 0.0,
        is_aluminum: false,
        primary_od_in: 1.25,
        primary_wall_in: 0.083,
        primary_clr_in: 3.75,
        primary_min_straight_in: 3.0,
        secondary_od_in: 1.0,
        secondary_wall_in: 0.083,
        secondary_clr_in: 3.0,
        secondary_min_straight_in: 2.25,
        sheet_alloy: String::new(),
        sheet_spec: String::new(),
        sheet_key: String::new(),
        sheet_density_lb_in3: STEEL_DENSITY,
        sheet_yield_ksi: 36.0,
        flange_thickness_in: 0.188,
        light_flange_thickness_in: 0.120,
        cover_thickness_in: 0.120,
        fab_note: String::new(),
        oshcut_ids: None,
    }
}

/// All built-in material presets, in display order.
pub fn all_materials() -> Vec<MaterialPreset> {
    let mut out = Vec::new();

    // ---- 4130 Chromoly, normalized ----
    let mut m = blank();
    m.key = "4130".into();
    m.label = "4130 Chromoly (1.25x0.083 primary / 1.0x0.083 secondary)".into();
    m.tube_alloy = "4130 Chromoly, Condition N (normalized), seamless/cold-drawn".into();
    m.tube_spec = "ASTM A519 Gr. 4130 / AMS 6360 / AMS-T-6736".into();
    m.yield_ksi = 75.0;
    m.tensile_ksi = 95.0;
    m.primary_wall_in = 0.083;
    m.primary_clr_in = 3.75;
    m.primary_min_straight_in = 3.0;
    m.secondary_wall_in = 0.083;
    m.secondary_clr_in = 3.0;
    m.secondary_min_straight_in = 2.25;
    steel_sheet(&mut m);
    m.fab_note = "GTAW (TIG) with ER70S-2 or ER80S-D2 filler. No preheat or post-weld stress relief \
                  required at wall <= 0.120 in; allow to air cool, do not quench."
        .into();
    m.oshcut_ids = Some(OshCutIds {
        primary_tube: 278,
        secondary_tube: 306,
        flange_sheet: 41,
        light_flange_sheet: 4,
        cover_sheet: 4,
    });
    out.push(m);

    // ---- 1020 DOM ----
    let mut m = blank();
    m.key = "1020_dom".into();
    m.label = "1020 DOM Steel (1.25x0.120 primary / 1.0x0.095 secondary)".into();
    m.tube_alloy = "1020 DOM (drawn-over-mandrel) carbon steel, stress-relieved".into();
    m.tube_spec = "ASTM A513 Type 5, Gr. 1020".into();
    m.yield_ksi = 70.0;
    m.tensile_ksi = 80.0;
    m.primary_wall_in = 0.120;
    m.primary_clr_in = 3.75;
    m.primary_min_straight_in = 3.0;
    m.secondary_wall_in = 0.095;
    m.secondary_clr_in = 3.0;
    m.secondary_min_straight_in = 2.25;
    steel_sheet(&mut m);
    m.fab_note = "GMAW (MIG) with ER70S-6 or GTAW with ER70S-2. No preheat required.".into();
    m.oshcut_ids = Some(OshCutIds {
        primary_tube: 304,
        secondary_tube: 228,
        flange_sheet: 41,
        light_flange_sheet: 41,
        cover_sheet: 4,
    });
    out.push(m);

    // ---- A513 mild steel (ERW) ----
    let mut m = blank();
    m.key = "a513".into();
    m.label = "A513 Mild Steel (1.25x0.083 primary / 1.0x0.083 secondary)".into();
    m.tube_alloy = "1010/1020 ERW mild steel, as-welded, flash-controlled".into();
    m.tube_spec = "ASTM A513 Type 1".into();
    m.yield_ksi = 32.0;
    m.tensile_ksi = 45.0;
    m.primary_wall_in = 0.083;
    m.primary_clr_in = 2.5;
    m.primary_min_straight_in = 3.375;
    m.secondary_wall_in = 0.083;
    m.secondary_clr_in = 2.0;
    m.secondary_min_straight_in = 2.0;
    steel_sheet(&mut m);
    m.fab_note = "GMAW (MIG) with ER70S-6. Orient the ERW seam on the bend neutral axis.".into();
    m.oshcut_ids = Some(OshCutIds {
        primary_tube: 264,
        secondary_tube: 263,
        flange_sheet: 41,
        light_flange_sheet: 4,
        cover_sheet: 4,
    });
    out.push(m);

    // ---- 6061-T6 aluminum ----
    let mut m = blank();
    m.key = "6061_t6".into();
    m.label = "6061-T6 Aluminum (1.25x0.125 primary / 1.0x0.125 secondary)".into();
    m.tube_alloy = "6061-T6 aluminum, drawn seamless".into();
    m.tube_spec = "ASTM B210 / AMS 4082".into();
    m.density_lb_in3 = ALUMINUM_DENSITY;
    m.yield_ksi = 35.0;
    m.tensile_ksi = 42.0;
    m.is_aluminum = true;
    m.primary_wall_in = 0.125;
    m.primary_clr_in = 4.5;
    m.primary_min_straight_in = 3.0;
    m.secondary_wall_in = 0.125;
    m.secondary_clr_in = 3.5;
    m.secondary_min_straight_in = 2.25;
    m.sheet_alloy = "6061-T6 Aluminum Sheet".into();
    m.sheet_spec = "ASTM B209 / AMS 4027".into();
    m.sheet_key = "6061".into();
    m.sheet_density_lb_in3 = ALUMINUM_DENSITY;
    m.sheet_yield_ksi = 35.0;
    m.flange_thickness_in = 0.250;
    m.light_flange_thickness_in = 0.190;
    m.cover_thickness_in = 0.125;
    m.fab_note = "GTAW (AC TIG) with ER4043 or ER5356 filler. The weld heat-affected zone drops to \
                  roughly T4 strength (~40% loss); size joints accordingly or re-solution-treat and \
                  age the weldment. Bend in T4/O temper or with a mandrel at the listed CLR."
        .into();
    m.oshcut_ids = None;
    out.push(m);

    out
}

/// Keys of every built-in material.
pub fn material_keys() -> Vec<String> {
    all_materials().into_iter().map(|m| m.key).collect()
}

/// Look up a preset by key.
pub fn get_material(key: &str) -> Option<MaterialPreset> {
    all_materials().into_iter().find(|m| m.key == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_four_presets_with_physical_specs() {
        let all = all_materials();
        assert_eq!(material_keys(), vec!["4130", "1020_dom", "a513", "6061_t6"]);
        for m in &all {
            assert!(m.density_lb_in3 > 0.05 && m.density_lb_in3 < 0.35);
            assert!(m.yield_ksi > 20.0);
            assert!(m.primary_clr_in >= 2.0 * m.primary_od_in);
            assert!(m.secondary_clr_in >= 2.0 * m.secondary_od_in);
            assert!(!m.tube_spec.is_empty() && !m.sheet_spec.is_empty());
        }
        let al = get_material("6061_t6").unwrap();
        assert!(al.oshcut_ids.is_none());
        assert_eq!(al.primary_clr_in, 4.5);
        assert_eq!(get_material("1020_dom").unwrap().primary_wall_in, 0.120);
    }

    #[test]
    fn tube_weight_formula() {
        // 1.25 x 0.083 steel is ~1.035 lb/ft.
        let w = tube_weight_lb(1.25, 0.083, 12.0, STEEL_DENSITY);
        assert!((w - 1.035).abs() < 0.01, "{w}");
    }
}
