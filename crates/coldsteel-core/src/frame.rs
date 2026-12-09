//! Parametric CNC-bent tube go-kart frame model.
//!
//! This is a faithful Rust port of Sloth-Kart's `generate_frame.py` (sections 1-9), extended
//! with design overrides (cockpit width, beltline / dash / roll-cage heights, custom tubes,
//! suppressed tubes and flange overrides) and with exact 2D flat patterns for every welded
//! flange and the optional belly pan.
//!
//! Coordinates: inches, Z-up. +X forward (X = 0 rear axle), +Y driver's left, Z = 0 is the
//! bottom outer surface of the lower main rails.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::config::{CustomTube, FlangeSpec, FrameConfig, TubeTier};
use crate::geometry::{vadd, vcross, vdot, vnorm, vscale, vsub, vunit, Vec3};
use crate::materials::{self, MaterialPreset};
use crate::plate::{FlatPlateSpec, PlateHole};

pub const WELDMENT_MAIN: &str = "Main Chassis";
pub const WELDMENT_CAGE: &str = "Removable Roll Cage";
/// Copes within this many degrees of perpendicular get self-fixturing tab-and-slot features.
pub const AUTO_TAB_MAX_DEG: f64 = 28.5;
/// Corner chamfer of laser-cut flange plates, inches.
pub const FLANGE_CHAMFER_IN: f64 = 0.25;
/// Diametral clearance of the tube locating bore / slot, inches.
pub const TUBE_BORE_CLEARANCE_IN: f64 = 0.015;
/// Belly pan mounting hole (1/4" fastener clearance), inches.
pub const COVER_HOLE_DIA_IN: f64 = 0.281;
/// Endpoint-to-centerline snap distance used to auto-cope custom tubes onto existing tubes.
pub const CUSTOM_SNAP_IN: f64 = 0.3;

/// Round to 3 decimals (0.001 in), matching the reference generator.
pub fn r3(v: f64) -> f64 {
    let r = (v * 1000.0).round() / 1000.0;
    if r == 0.0 { 0.0 } else { r }
}

pub fn pt(x: f64, y: f64, z: f64) -> Vec3 {
    [r3(x), r3(y), r3(z)]
}

/// True included angle between a *directed* branch axis and a *directed* host axis, degrees
/// in `0 ..= 180` (`acos` of the normalized dot product; never folded through an absolute
/// value). For a cope, `branch_away` points from the cope joint along the branch into the
/// tube body and `host` runs from the host tube's start joint to its end joint, so an acute
/// joint (branch leaning toward the host's end) and its obtuse mirror (leaning toward the
/// host's start) report different angles: 45 vs 135, not 45 twice. Degenerate vectors
/// report 90 (square).
pub fn included_angle_deg(branch_away: Vec3, host: Vec3) -> f64 {
    let nb = vnorm(branch_away);
    let nh = vnorm(host);
    if nb < 1e-9 || nh < 1e-9 {
        return 90.0;
    }
    (vdot(branch_away, host) / (nb * nh)).clamp(-1.0, 1.0).acos().to_degrees()
}

/// Degrees from perpendicular (0 = 90 deg T-joint, 60 = 30 deg acute cope). Unsigned
/// (`|90 - included angle|`): this is the AWS D1.1 perpendicularity measure only. Fishmouth
/// templates use [`included_angle_deg`], which keeps acute and obtuse joints apart.
pub fn angle_from_square_deg(branch: Vec3, host: Vec3) -> f64 {
    let nb = vnorm(branch);
    let nh = vnorm(host);
    if nb < 1e-9 || nh < 1e-9 {
        return 0.0;
    }
    let cos_a = (vdot(branch, host).abs() / (nb * nh)).clamp(0.0, 1.0);
    cos_a.asin().to_degrees()
}

/// Nominal bolt diameter in inches for a bolt size string.
pub fn bolt_nominal_dia_in(bolt: &str) -> Option<f64> {
    match bolt {
        "1/4" => Some(0.25),
        "5/16" => Some(0.3125),
        "3/8" => Some(0.375),
        "1/2" => Some(0.5),
        _ => None,
    }
}

/// Standard clearance hole diameter in inches (`5/16` -> 0.344, `3/8` -> 0.406).
pub fn bolt_clearance_dia_in(bolt: &str) -> Option<f64> {
    match bolt {
        "1/4" => Some(0.281),
        "5/16" => Some(0.344),
        "3/8" => Some(0.406),
        "1/2" => Some(0.531),
        _ => None,
    }
}

/// Bolt hole edge distance (hole center to plate edge), inches.
pub fn bolt_edge_distance_in(bolt: &str) -> f64 {
    (1.5 * bolt_nominal_dia_in(bolt).unwrap_or(0.3125)).max(0.5)
}

/// Default square flange size for a tube OD and bolt size, inches.
pub fn default_flange_size_in(tube_od_in: f64, bolt: &str) -> f64 {
    r3(tube_od_in + 2.0 + 4.0 * (bolt_edge_distance_in(bolt) - 0.5))
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JointMode {
    /// Tube end / node.
    #[default]
    Node,
    /// Interior vertex of a continuous CNC-bent run.
    Bend,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CopeDef {
    /// Tube this joint's tube end is coped (fish-mouthed) onto.
    pub host_tube_id: String,
    /// Cope point on the host centerline.
    pub point: Vec3,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FlangeDef {
    pub name: String,
    /// `"5/16"`, `"3/8"`, ...
    pub bolt: String,
    pub thickness_in: f64,
    pub material_spec: String,
    pub sheet_group: String,
    pub light: bool,
    /// Explicit square size override; `None` = derived from tube OD and bolt size.
    pub size_in: Option<f64>,
    /// Tube whose axis defines the flange plane (bolt-on flange pairs between weldments).
    pub plane: Option<String>,
    pub oshcut_sheet_id: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct JointDef {
    pub id: String,
    pub position: Vec3,
    pub mode: JointMode,
    pub bend_radius: Option<f64>,
    pub cope: Option<CopeDef>,
    pub flange: Option<FlangeDef>,
    /// Self-fixturing tab-and-slot enabled.
    pub tabs: bool,
    /// For cope joints: branch angle from perpendicular to the host, degrees (unsigned,
    /// `|90 - cope_included_angle_deg|`; AWS D1.1 perpendicularity check).
    pub cope_angle_from_square_deg: Option<f64>,
    /// For cope joints: true included angle (0..180 deg) between the branch axis pointing
    /// away from this joint and the host axis running start joint -> end joint. Below 90
    /// the branch leans toward the host's end joint, above 90 toward its start joint.
    #[serde(default)]
    pub cope_included_angle_deg: Option<f64>,
    #[serde(skip)]
    auto_tabs: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TubeDef {
    pub id: String,
    pub name: String,
    /// Start joint id.
    pub start: String,
    /// End joint id.
    pub end: String,
    pub tier: TubeTier,
    pub od_in: f64,
    pub wall_in: f64,
    pub clr_in: f64,
    pub oshcut_profile_id: Option<u32>,
    pub weldment: String,
    /// `"primary"`, `"secondary"`, `"roll_cage"`, `"sidepod"`, `"mount"`.
    pub category: String,
    /// Id of the continuous bent run this segment belongs to, if any.
    pub run_group: Option<String>,
    /// Node-to-node centerline length, inches.
    pub length_in: f64,
    pub is_custom: bool,
}

/// One physical tube part: a continuous multi-segment CNC-bent run (or, via
/// [`FrameDesign::fab_runs`], a straight standalone tube expressed as a 2-point run).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BentRunDef {
    pub id: String,
    pub name: String,
    /// Ordered 3D vertices; interior vertices are bend intersection points.
    pub points: Vec<Vec3>,
    pub joint_ids: Vec<String>,
    pub tube_ids: Vec<String>,
    pub tier: TubeTier,
    pub od_in: f64,
    pub wall_in: f64,
    pub clr_in: f64,
    pub min_straight_in: f64,
    pub oshcut_profile_id: Option<u32>,
    pub weldment: String,
    pub category: String,
    pub is_custom: bool,
}

impl BentRunDef {
    pub fn bend_count(&self) -> usize {
        self.points.len().saturating_sub(2)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CoverDef {
    pub id: String,
    pub name: String,
    pub weldment: String,
    /// Perimeter tubes the cover is fastened to.
    pub tube_ids: Vec<String>,
    pub thickness_in: f64,
    pub material_spec: String,
    pub sheet_group: String,
    pub oshcut_sheet_id: Option<u32>,
    /// `"negative"` = mounted on the underside (-Z).
    pub side: String,
    pub joint_margin_in: f64,
    /// Outer polygon in world XY inches (counter-clockwise).
    pub polygon_in: Vec<[f64; 2]>,
    /// World Z of the plate's top face.
    pub z_top_in: f64,
    /// Mounting holes in world XY inches.
    pub holes: Vec<PlateHole>,
}

/// One physical flange plate placed in 3D (a flange joint between two weldments yields two).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FlangeInstance {
    pub id: String,
    pub joint_id: String,
    pub tube_id: String,
    pub name: String,
    pub weldment: String,
    /// Id of the shared [`FlatPlateSpec`] this instance is cut from.
    pub plate_id: String,
    /// Joint position (mating face of the plate).
    pub center: Vec3,
    /// Flange plane normal (unit).
    pub normal: Vec3,
    /// In-plane local X axis (unit).
    pub u: Vec3,
    /// In-plane local Y axis (unit).
    pub v: Vec3,
    /// Plate occupies `center + normal * [offset_lo, offset_hi]`.
    pub offset_lo: f64,
    pub offset_hi: f64,
    pub thickness_in: f64,
    pub size_in: f64,
    pub bolt: String,
    pub bolt_hole_dia_in: f64,
    /// Bolt holes sit at `(+-bolt_offset_in, +-bolt_offset_in)` in the local frame.
    pub bolt_offset_in: f64,
    pub tube_od_in: f64,
    /// Angle between the attached tube axis and the plate normal, degrees.
    pub tilt_deg: f64,
    /// Direction of the elliptical tube slot's major axis in the local frame, degrees.
    pub slot_angle_deg: f64,
    pub material_spec: String,
    pub sheet_group: String,
    /// Outer outline in the local frame (same polygon as the flat pattern).
    pub outline_in: Vec<[f64; 2]>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrameDesign {
    pub config: FrameConfig,
    pub material: MaterialPreset,
    pub name: String,
    pub joints: BTreeMap<String, JointDef>,
    pub tubes: BTreeMap<String, TubeDef>,
    /// Tube ids in construction order.
    pub tube_order: Vec<String>,
    pub bent_runs: Vec<BentRunDef>,
    pub covers: BTreeMap<String, CoverDef>,
    /// Tube segment ids actually suppressed by `overrides.removed_tube_ids`.
    pub removed_tube_ids: Vec<String>,
    /// Non-fatal notes raised while applying overrides (surfaced by DFM as warnings).
    pub warnings: Vec<String>,
    pub key_dimensions_in: BTreeMap<String, f64>,
}

// ---------------------------------------------------------------------------------------
// Builder
// ---------------------------------------------------------------------------------------

struct Builder<'a> {
    mat: &'a MaterialPreset,
    joints: BTreeMap<String, JointDef>,
    tubes: BTreeMap<String, TubeDef>,
    tube_order: Vec<String>,
    bent_runs: Vec<BentRunDef>,
    custom: bool,
    err: Option<String>,
}

impl<'a> Builder<'a> {
    fn new(mat: &'a MaterialPreset) -> Self {
        Self {
            mat,
            joints: BTreeMap::new(),
            tubes: BTreeMap::new(),
            tube_order: Vec::new(),
            bent_runs: Vec::new(),
            custom: false,
            err: None,
        }
    }

    fn fail(&mut self, msg: String) {
        if self.err.is_none() {
            self.err = Some(msg);
        }
    }

    fn tier_od(&self, tier: TubeTier) -> (f64, f64, f64, f64, Option<u32>) {
        let m = self.mat;
        match tier {
            TubeTier::Primary => (
                m.primary_od_in,
                m.primary_wall_in,
                m.primary_clr_in,
                m.primary_min_straight_in,
                m.oshcut_ids.as_ref().map(|o| o.primary_tube),
            ),
            TubeTier::Secondary => (
                m.secondary_od_in,
                m.secondary_wall_in,
                m.secondary_clr_in,
                m.secondary_min_straight_in,
                m.oshcut_ids.as_ref().map(|o| o.secondary_tube),
            ),
        }
    }

    fn flange(&self, name: &str, bolt: &str, light: bool, size_in: Option<f64>, plane: Option<&str>) -> FlangeDef {
        make_flange(self.mat, name, bolt, light, size_in, plane.map(str::to_string))
    }

    fn insert_joint(&mut self, j: JointDef) -> String {
        let id = j.id.clone();
        if self.joints.contains_key(&id) {
            self.fail(format!("Duplicate joint id: {id}"));
        } else {
            self.joints.insert(id.clone(), j);
        }
        id
    }

    fn joint(&mut self, id: &str, pos: Vec3, flange: Option<FlangeDef>, tabs: bool) -> String {
        self.insert_joint(JointDef {
            id: id.to_string(),
            position: pos,
            mode: JointMode::Node,
            bend_radius: None,
            cope: None,
            flange,
            tabs,
            cope_angle_from_square_deg: None,
            cope_included_angle_deg: None,
            auto_tabs: false,
        })
    }

    fn bend_joint(&mut self, id: &str, pos: Vec3, radius: f64) -> String {
        self.insert_joint(JointDef {
            id: id.to_string(),
            position: pos,
            mode: JointMode::Bend,
            bend_radius: Some(radius),
            cope: None,
            flange: None,
            tabs: false,
            cope_angle_from_square_deg: None,
            cope_included_angle_deg: None,
            auto_tabs: false,
        })
    }

    /// Cope joint with auto tab-and-slot resolution (tabs if within 28.5 deg of square).
    fn cope(&mut self, id: &str, host_tube: &str, point: Vec3) -> String {
        self.insert_joint(JointDef {
            id: id.to_string(),
            position: point,
            mode: JointMode::Node,
            bend_radius: None,
            cope: Some(CopeDef { host_tube_id: host_tube.to_string(), point }),
            flange: None,
            tabs: false,
            cope_angle_from_square_deg: None,
            cope_included_angle_deg: None,
            auto_tabs: true,
        })
    }

    fn category(&self, id: &str, tier: TubeTier, weldment: &str) -> String {
        if weldment == WELDMENT_CAGE {
            "roll_cage".into()
        } else if !self.custom && id.starts_with("pod_") {
            "sidepod".into()
        } else if !self.custom && id.contains("_stub") {
            "mount".into()
        } else {
            tier.as_str().into()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tube_in_run(
        &mut self,
        id: &str,
        start: &str,
        end: &str,
        tier: TubeTier,
        name: &str,
        weldment: &str,
        run_group: Option<&str>,
    ) -> String {
        if self.tubes.contains_key(id) {
            self.fail(format!("Duplicate tube id: {id}"));
            return id.to_string();
        }
        let (od, wall, clr, _, profile) = self.tier_od(tier);
        let category = self.category(run_group.unwrap_or(id), tier, weldment);
        self.tubes.insert(
            id.to_string(),
            TubeDef {
                id: id.to_string(),
                name: if name.is_empty() { id.to_string() } else { name.to_string() },
                start: start.to_string(),
                end: end.to_string(),
                tier,
                od_in: od,
                wall_in: wall,
                clr_in: clr,
                oshcut_profile_id: profile,
                weldment: weldment.to_string(),
                category,
                run_group: run_group.map(str::to_string),
                length_in: 0.0,
                is_custom: self.custom,
            },
        );
        self.tube_order.push(id.to_string());
        id.to_string()
    }

    fn tube(&mut self, id: &str, start: &str, end: &str, tier: TubeTier, name: &str, weldment: &str) -> String {
        self.tube_in_run(id, start, end, tier, name, weldment, None)
    }

    /// Create a multi-segment continuous CNC-bent tube from ordered 3D vertices.
    #[allow(clippy::too_many_arguments)]
    fn bent_run(
        &mut self,
        prefix: &str,
        points: &[Vec3],
        tier: TubeTier,
        start_joint: Option<&str>,
        end_joint: Option<&str>,
        weldment: &str,
        label: &str,
    ) -> Vec<String> {
        let n = points.len();
        if n < 2 {
            self.fail(format!("bent run {prefix} needs at least 2 points"));
            return Vec::new();
        }
        let (od, wall, clr, min_straight, profile) = self.tier_od(tier);
        let mut jids: Vec<String> = Vec::with_capacity(n);
        for (idx, p) in points.iter().enumerate() {
            let given = if idx == 0 {
                start_joint
            } else if idx == n - 1 {
                end_joint
            } else {
                None
            };
            if let Some(jid) = given {
                jids.push(jid.to_string());
            } else {
                let jid = format!("{prefix}_j{idx}");
                if idx > 0 && idx < n - 1 {
                    self.bend_joint(&jid, *p, clr);
                } else {
                    self.joint(&jid, *p, None, false);
                }
                jids.push(jid);
            }
        }
        let mut tids = Vec::with_capacity(n - 1);
        for i in 0..n - 1 {
            let tid = format!("{prefix}_s{i}");
            let seg_name = if label.is_empty() { tid.clone() } else { format!("{label} seg {}", i + 1) };
            self.tube_in_run(&tid, &jids[i], &jids[i + 1], tier, &seg_name, weldment, Some(prefix));
            tids.push(tid);
        }
        let category = self.category(prefix, tier, weldment);
        self.bent_runs.push(BentRunDef {
            id: prefix.to_string(),
            name: if label.is_empty() { prefix.to_string() } else { label.to_string() },
            points: points.to_vec(),
            joint_ids: jids,
            tube_ids: tids.clone(),
            tier,
            od_in: od,
            wall_in: wall,
            clr_in: clr,
            min_straight_in: min_straight,
            oshcut_profile_id: profile,
            weldment: weldment.to_string(),
            category,
            is_custom: self.custom,
        });
        tids
    }

    /// Find the existing tube whose centerline passes within `CUSTOM_SNAP_IN` of `p`.
    fn snap_host(&self, p: Vec3, exclude_prefix: &str) -> Option<String> {
        let mut best: Option<(f64, String)> = None;
        for tid in &self.tube_order {
            let t = &self.tubes[tid];
            if tid == exclude_prefix || t.run_group.as_deref() == Some(exclude_prefix) {
                continue;
            }
            let (Some(a), Some(b)) = (self.joints.get(&t.start), self.joints.get(&t.end)) else { continue };
            let d = point_segment_distance(p, a.position, b.position);
            if d <= CUSTOM_SNAP_IN && best.as_ref().is_none_or(|(bd, _)| d < *bd - 1e-9) {
                best = Some((d, tid.clone()));
            }
        }
        best.map(|(_, id)| id)
    }
}

fn make_flange(
    mat: &MaterialPreset,
    name: &str,
    bolt: &str,
    light: bool,
    size_in: Option<f64>,
    plane: Option<String>,
) -> FlangeDef {
    let thickness = if light { mat.light_flange_thickness_in } else { mat.flange_thickness_in };
    FlangeDef {
        name: name.to_string(),
        bolt: bolt.to_string(),
        thickness_in: thickness,
        material_spec: mat.sheet_material_spec(),
        sheet_group: mat.sheet_group(thickness),
        light,
        size_in,
        plane,
        oshcut_sheet_id: mat
            .oshcut_ids
            .as_ref()
            .map(|o| if light { o.light_flange_sheet } else { o.flange_sheet }),
    }
}

/// Distance from point `p` to segment `a-b`.
pub fn point_segment_distance(p: Vec3, a: Vec3, b: Vec3) -> f64 {
    let ab = vsub(b, a);
    let l2 = vdot(ab, ab);
    if l2 < 1e-12 {
        return vnorm(vsub(p, a));
    }
    let t = (vdot(vsub(p, a), ab) / l2).clamp(0.0, 1.0);
    vnorm(vsub(p, vadd(a, vscale(ab, t))))
}

fn polygon_signed_area(poly: &[[f64; 2]]) -> f64 {
    let n = poly.len();
    let mut a = 0.0;
    for i in 0..n {
        let p = poly[i];
        let q = poly[(i + 1) % n];
        a += p[0] * q[1] - q[0] * p[1];
    }
    a * 0.5
}

/// Net area of a flat plate (outer polygon minus holes and inner cutouts), in^2.
pub fn plate_net_area_in2(plate: &FlatPlateSpec) -> f64 {
    let mut a = polygon_signed_area(&plate.outer_polygon_in).abs();
    for h in &plate.holes {
        a -= std::f64::consts::FRAC_PI_4 * h.diameter_in * h.diameter_in;
    }
    for inner in &plate.inner_polygons_in {
        a -= polygon_signed_area(inner).abs();
    }
    a.max(0.0)
}

/// Offset a counter-clockwise polygon outward by `d` with mitered corners.
fn offset_polygon_ccw(poly: &[[f64; 2]], d: f64) -> Vec<[f64; 2]> {
    let n = poly.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = poly[(i + n - 1) % n];
        let cur = poly[i];
        let next = poly[(i + 1) % n];
        let e1 = unit2([cur[0] - prev[0], cur[1] - prev[1]]);
        let e2 = unit2([next[0] - cur[0], next[1] - cur[1]]);
        let n1 = [e1[1], -e1[0]];
        let n2 = [e2[1], -e2[0]];
        let k = d / (1.0 + n1[0] * n2[0] + n1[1] * n2[1]).max(0.2);
        out.push([r3(cur[0] + (n1[0] + n2[0]) * k), r3(cur[1] + (n1[1] + n2[1]) * k)]);
    }
    out
}

fn unit2(v: [f64; 2]) -> [f64; 2] {
    let l = (v[0] * v[0] + v[1] * v[1]).sqrt();
    if l < 1e-12 { [0.0, 0.0] } else { [v[0] / l, v[1] / l] }
}

/// Chamfered-square flange outline centered on the origin (counter-clockwise).
pub fn flange_outline(size_in: f64) -> Vec<[f64; 2]> {
    let h = size_in / 2.0;
    let c = FLANGE_CHAMFER_IN.min(h * 0.3);
    vec![
        [-h + c, -h],
        [h - c, -h],
        [h, -h + c],
        [h, h - c],
        [h - c, h],
        [-h + c, h],
        [-h, h - c],
        [-h, -h + c],
    ]
}

/// Fold a slot direction into the fundamental domain of the square plate's symmetry (0..=45).
fn canonical_slot_angle(deg: f64) -> f64 {
    let mut a = deg.rem_euclid(90.0);
    if a > 45.0 {
        a = 90.0 - a;
    }
    a
}

/// Elliptical tube slot (clockwise polygon) for a tube crossing the plate at `tilt_deg`.
fn slot_polygon(tube_od_in: f64, tilt_deg: f64, angle_deg: f64) -> Vec<[f64; 2]> {
    let b = (tube_od_in + TUBE_BORE_CLEARANCE_IN) / 2.0;
    let a = b / tilt_deg.to_radians().cos().max(0.2);
    let (s, c) = angle_deg.to_radians().sin_cos();
    let n = 36;
    (0..n)
        .map(|i| {
            // Clockwise traversal.
            let t = -(i as f64) * std::f64::consts::TAU / n as f64;
            let (x, y) = (a * t.cos(), b * t.sin());
            [r3(x * c - y * s), r3(x * s + y * c)]
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// build_frame
// ---------------------------------------------------------------------------------------

const SIDES: [(&str, f64); 2] = [("L", 1.0), ("R", -1.0)];

/// Build the parametric go-kart frame design.
pub fn build_frame(cfg: &FrameConfig) -> anyhow::Result<FrameDesign> {
    cfg.validate()?;
    let mat = materials::get_material(&cfg.material)
        .ok_or_else(|| anyhow!("unknown material {:?}", cfg.material))?;
    const P: TubeTier = TubeTier::Primary;
    const S: TubeTier = TubeTier::Secondary;
    const MAIN: &str = WELDMENT_MAIN;
    const CAGE: &str = WELDMENT_CAGE;

    let wb = cfg.wheelbase_length;
    let tw = cfg.wheelbase_width;

    // ---- Derived parametric stations (inches) ----
    let x_tail = -10.5; // Rear tail bulkhead (motor bay rear)
    let x_rear_axle = 0.0; // Rear independent suspension axle plane
    let x_firewall = 9.0; // Rear cockpit firewall bulkhead (motor bay front)
    let x_cockpit_f = wb - 22.0; // Dash / front cockpit bulkhead (scales with wheelbase)
    let x_front_aft = wb - 10.0; // Rear of front suspension bulkhead
    let x_front_axle = wb; // Front independent suspension axle plane
    let x_nose = wb + 6.0; // Front nose bulkhead

    // Sidepod battery-box / closed-wheel nerf zone (strictly clear of big dirt tires)
    let mut x_pod_rear = x_firewall + 4.5;
    let mut x_pod_front = (x_cockpit_f - 2.0).min(wb - 16.0);
    if x_pod_front - x_pod_rear < 16.0 {
        x_pod_rear = x_firewall + 3.0;
        x_pod_front = x_cockpit_f - 1.5;
    }

    // Y half-widths (centerline = 0; +Y left, -Y right)
    let y_cockpit = cfg.cockpit_half_width();
    // The nose always tapers inward by at least 1" so both taper bends stay real bends.
    let y_front = r3((tw * 0.16).clamp(7.0, 9.0)).min(y_cockpit - 1.0);
    let y_pod = r3((y_cockpit + 4.5).max((tw / 2.0 - 7.0).min(y_cockpit + 9.5)));
    let y_seat = 6.0; // Twin longitudinal seat sub-rails

    // Z elevations (Z = 0 is bottom outer surface of lower main rails)
    let z_low = mat.primary_od_in / 2.0;
    let z_mid = cfg.beltline_height(); // Upper beltline rail (default 11.5)
    let z_front_up = z_mid - 1.5; // Low nose wedge height (default 10.0)
    let z_dash_top = cfg.dash_height(); // Dash hoop crown (default 18.5)
    let z_cage_base = z_mid + 3.0; // Common datum plane of all 6 cage flanges (default 14.5)
    let z_cage_top = cfg.roll_cage_height(); // Main hoop top (default 37.5)
    let z_cage_front_top = z_cage_top - 6.0; // Raked windshield brow (default 31.5)

    let title = if cfg.name.is_empty() {
        format!("Sloth-Kart Modular Frame (WB {wb}x{tw} in)")
    } else {
        cfg.name.clone()
    };
    let mut b = Builder::new(&mat);

    let mut lower_main_rear: BTreeMap<&str, String> = BTreeMap::new();
    let mut lower_main_front: BTreeMap<&str, String> = BTreeMap::new();
    let mut upper_main_rear: BTreeMap<&str, String> = BTreeMap::new();
    let mut upper_main_front: BTreeMap<&str, String> = BTreeMap::new();

    // =====================================================================================
    // 1. LEFT & RIGHT CNC-BENT LOWER & UPPER MAIN SPINE RAILS (Primary 1.25")
    // =====================================================================================
    for (side, s) in SIDES {
        let low_pts = [
            pt(x_tail, s * y_cockpit, z_low),
            pt(x_cockpit_f, s * y_cockpit, z_low),
            pt(x_front_aft, s * y_front, z_low),
            pt(x_nose, s * y_front, z_low),
        ];
        let low = b.bent_run(
            &format!("main_low_{side}"),
            &low_pts,
            P,
            None,
            None,
            MAIN,
            &format!("Lower Main Rail {side}"),
        );
        lower_main_rear.insert(side, low[0].clone());
        lower_main_front.insert(side, low[2].clone());

        let up_pts = [
            pt(x_tail, s * y_cockpit, z_mid),
            pt(x_cockpit_f, s * y_cockpit, z_mid),
            pt(x_front_aft, s * y_front, z_front_up),
            pt(x_nose, s * y_front, z_front_up),
        ];
        let up = b.bent_run(
            &format!("main_up_{side}"),
            &up_pts,
            P,
            None,
            None,
            MAIN,
            &format!("Upper Beltline Rail {side}"),
        );
        upper_main_rear.insert(side, up[0].clone());
        upper_main_front.insert(side, up[2].clone());
    }

    // =====================================================================================
    // 2. END CROSSMEMBERS, VERTICAL BULKHEAD POSTS & WARREN-TRUSS SIDE BRACING
    // =====================================================================================
    b.tube("nose_low_x", "main_low_L_j3", "main_low_R_j3", P, "Nose Lower Crossmember", MAIN);
    b.tube("nose_up_x", "main_up_L_j3", "main_up_R_j3", P, "Nose Upper Crossmember", MAIN);
    b.tube("tail_low_x", "main_low_L_j0", "main_low_R_j0", P, "Tail Lower Crossmember", MAIN);
    b.tube("tail_up_x", "main_up_L_j0", "main_up_R_j0", P, "Tail Upper Crossmember", MAIN);

    let x_seat_r = x_firewall + 2.2;
    let x_seat_f = x_cockpit_f - 6.5;
    let x_seat_m = r3((x_seat_r + x_seat_f) / 2.0); // Exact midpoint -> identical seat rails

    for (side, s) in SIDES {
        let lmf = lower_main_front[side].clone();
        let umf = upper_main_front[side].clone();
        let lmr = lower_main_rear[side].clone();
        let umr = upper_main_rear[side].clone();

        // A vertical (or diagonal) member coped onto a lower and an upper host.
        let strut = |b: &mut Builder,
                         id: &str,
                         lo_id: &str,
                         hi_id: &str,
                         lo_host: &str,
                         hi_host: &str,
                         lo: Vec3,
                         hi: Vec3,
                         name: &str| {
            let jl = b.cope(&format!("{lo_id}_{side}"), lo_host, lo);
            let jh = b.cope(&format!("{hi_id}_{side}"), hi_host, hi);
            b.tube(&format!("{id}_{side}"), &jl, &jh, S, &format!("{name} {side}"), MAIN);
        };

        // Vertical bulkhead uprights
        strut(
            &mut b, "post_nose", "post_nose_lo", "post_nose_hi", &lmf, &umf,
            pt(x_nose - 2.0, s * y_front, z_low),
            pt(x_nose - 2.0, s * y_front, z_front_up),
            "Nose Upright",
        );
        strut(
            &mut b, "post_fsusp", "post_fsusp_lo", "post_fsusp_hi", &lmf, &umf,
            pt(x_front_aft + 4.0, s * y_front, z_low),
            pt(x_front_aft + 4.0, s * y_front, z_front_up),
            "Front Susp Upright",
        );

        // Mid-taper footwell upright (ties lower & upper tapered nose rails at their midpoints)
        let x_tap_m = (x_cockpit_f + x_front_aft) / 2.0;
        let y_tap_m = (y_cockpit + y_front) / 2.0;
        let z_tap_hi = (z_mid + z_front_up) / 2.0;
        strut(
            &mut b, "post_taper", "post_taper_lo", "post_taper_hi",
            &format!("main_low_{side}_s1"), &format!("main_up_{side}_s1"),
            pt(x_tap_m, s * y_tap_m, z_low),
            pt(x_tap_m, s * y_tap_m, z_tap_hi),
            "Footwell Taper Upright",
        );

        // Dash bulkhead posts at X = x_cockpit_f - 4.0 (on straight rear rail, clear of bend tangent)
        strut(
            &mut b, "post_dash", "post_dash_lo", "post_dash_hi", &lmr, &umr,
            pt(x_cockpit_f - 4.0, s * y_cockpit, z_low),
            pt(x_cockpit_f - 4.0, s * y_cockpit, z_mid),
            "Dash Bulkhead Upright",
        );
        strut(
            &mut b, "post_fw", "post_fw_lo", "post_fw_hi", &lmr, &umr,
            pt(x_firewall, s * y_cockpit, z_low),
            pt(x_firewall, s * y_cockpit, z_mid),
            "Firewall Upright",
        );
        strut(
            &mut b, "post_rsusp", "post_rsusp_lo", "post_rsusp_hi", &lmr, &umr,
            pt(x_rear_axle, s * y_cockpit, z_low),
            pt(x_rear_axle, s * y_cockpit, z_mid),
            "Rear Susp Upright",
        );
        strut(
            &mut b, "post_tail", "post_tail_lo", "post_tail_hi", &lmr, &umr,
            pt(x_tail + 2.0, s * y_cockpit, z_low),
            pt(x_tail + 2.0, s * y_cockpit, z_mid),
            "Tail Upright",
        );

        // Side bay triangulation (every diagonal >= 45 deg from horizontal -> AWS D1.1 prequalified)
        // 1) Front suspension bay diagonal
        strut(
            &mut b, "diag_fsusp", "diag_fsusp_lo", "diag_fsusp_hi", &lmf, &umf,
            pt(x_front_aft + 5.8, s * y_front, z_low),
            pt(x_nose - 3.8, s * y_front, z_front_up),
            "Front Bay Side Diagonal",
        );

        // 2) Symmetric cockpit side V-truss (equal dx -> all 4 tubes share 1 BOM part)
        let v_dx = r3(9.5_f64.min((x_seat_f - x_seat_r) * 0.36));
        strut(
            &mut b, "diag_cockpit_r", "diag_cp_r_lo", "diag_cp_r_hi", &lmr, &umr,
            pt(x_seat_m - 2.0, s * y_cockpit, z_low),
            pt(x_seat_m - 2.0 - v_dx, s * y_cockpit, z_mid),
            "Cockpit Side V-Brace Rear",
        );
        strut(
            &mut b, "diag_cockpit_f", "diag_cp_f_lo", "diag_cp_f_hi", &lmr, &umr,
            pt(x_seat_m + 2.0, s * y_cockpit, z_low),
            pt(x_seat_m + 2.0 + v_dx, s * y_cockpit, z_mid),
            "Cockpit Side V-Brace Front",
        );

        // 3) Symmetric rear motor/susp bay diagonals (equal dx = 5.1" -> all 4 share 1 BOM part)
        let r_dx = 5.1;
        strut(
            &mut b, "diag_rear_a", "diag_rear_a_lo", "diag_rear_a_hi", &lmr, &umr,
            pt(x_rear_axle - 1.8 - r_dx, s * y_cockpit, z_low),
            pt(x_rear_axle - 1.8, s * y_cockpit, z_mid),
            "Rear Tail Bay Diagonal",
        );
        strut(
            &mut b, "diag_rear_b", "diag_rear_b_lo", "diag_rear_b_hi", &lmr, &umr,
            pt(x_rear_axle + 1.8, s * y_cockpit, z_low),
            pt(x_rear_axle + 1.8 + r_dx, s * y_cockpit, z_mid),
            "Motor Bay Side Diagonal",
        );
    }

    // =====================================================================================
    // 3. FLOOR CROSSMEMBERS, FIREWALL BRACE & MODULAR SEAT SUBFRAME
    // =====================================================================================
    let floor_stations: [(&str, f64, bool, f64, &str); 6] = [
        ("x_front_rack", x_front_aft + 6.5, true, y_front, "Front Steering/Susp Lower Crossmember"),
        ("x_cockpit_f", x_seat_f, false, y_cockpit, "Cockpit Front Floor Crossmember"),
        ("x_cockpit_m", x_seat_m, false, y_cockpit, "Cockpit Mid Floor Crossmember"),
        ("x_firewall_l", x_seat_r, false, y_cockpit, "Firewall Floor Crossmember"),
        ("x_motor_f", x_firewall - 3.0, false, y_cockpit, "Motor Bay Front Crossmember"),
        ("x_motor_r", x_tail + 4.2, false, y_cockpit, "Motor Bay Rear Crossmember"),
    ];
    for (xid, xpos, front, yval, xname) in floor_stations {
        let hosts = if front { &lower_main_front } else { &lower_main_rear };
        let jl = b.cope(&format!("{xid}_L"), &hosts["L"], pt(xpos, yval, z_low));
        let jr = b.cope(&format!("{xid}_R"), &hosts["R"], pt(xpos, -yval, z_low));
        b.tube(xid, &jl, &jr, S, xname, MAIN);
    }

    // Upper crossmembers (front bulkhead & rear firewall)
    let upper_stations: [(&str, f64, bool, f64, f64, &str); 2] = [
        ("x_front_up", x_front_aft + 6.5, true, y_front, z_front_up, "Front Bulkhead Upper Crossmember"),
        ("x_fw_up", x_firewall - 2.2, false, y_cockpit, z_mid, "Firewall Upper Crossmember"),
    ];
    for (xid, xpos, front, yval, zval, xname) in upper_stations {
        let hosts = if front { &upper_main_front } else { &upper_main_rear };
        let jl = b.cope(&format!("{xid}_L"), &hosts["L"], pt(xpos, yval, zval));
        let jr = b.cope(&format!("{xid}_R"), &hosts["R"], pt(xpos, -yval, zval));
        b.tube(xid, &jl, &jr, S, xname, MAIN);
    }

    // Rear firewall torsional diagonal (lower firewall floor -> upper firewall crossmember).
    // Slopes naturally rearward matching zero-G seat recline.
    let y_fw_diag = y_cockpit - 1.8; // 8.2" at the default cockpit width
    let jfw_d1 = b.cope("fw_diag_lo", "x_firewall_l", pt(x_seat_r, y_fw_diag, z_low));
    let jfw_d2 = b.cope("fw_diag_hi", "x_fw_up", pt(x_firewall - 2.2, -y_fw_diag, z_mid));
    b.tube("fw_diag", &jfw_d1, &jfw_d2, S, "Firewall Torsional Diagonal", MAIN);

    // Twin longitudinal seat mounting sub-rails (Y = +-6.0", split at x_cockpit_m)
    for (side, s) in SIDES {
        let jsr_a = b.cope(&format!("seat_rail_ra_{side}"), "x_firewall_l", pt(x_seat_r, s * y_seat, z_low));
        let jsr_b = b.cope(&format!("seat_rail_rb_{side}"), "x_cockpit_m", pt(x_seat_m, s * y_seat, z_low));
        b.tube(&format!("seat_rail_r_{side}"), &jsr_a, &jsr_b, S, &format!("Seat Sub-Rail Rear {side}"), MAIN);

        let jsf_a = b.cope(&format!("seat_rail_fa_{side}"), "x_cockpit_m", pt(x_seat_m, s * y_seat, z_low));
        let jsf_b = b.cope(&format!("seat_rail_fb_{side}"), "x_cockpit_f", pt(x_seat_f, s * y_seat, z_low));
        b.tube(&format!("seat_rail_f_{side}"), &jsf_a, &jsf_b, S, &format!("Seat Sub-Rail Front {side}"), MAIN);

        // 4 coplanar bolt-on seat mount flanges (2 per side, top face Z = z_low + 2.75")
        let xpad_r = (x_seat_r + x_seat_m) / 2.0;
        let xpad_f = (x_seat_m + x_seat_f) / 2.0;
        for (tag, host_seg, xpad) in [
            ("r", format!("seat_rail_r_{side}"), xpad_r),
            ("f", format!("seat_rail_f_{side}"), xpad_f),
        ] {
            let up = tag.to_uppercase();
            let jp_base = b.cope(&format!("seat_pad_base_{tag}_{side}"), &host_seg, pt(xpad, s * y_seat, z_low));
            let fl = b.flange(&format!("Seat Mount Pad {up}{side}"), "5/16", false, None, None);
            let jp_top = b.joint(
                &format!("seat_pad_top_{tag}_{side}"),
                pt(xpad, s * y_seat, z_low + 2.75),
                Some(fl),
                true,
            );
            b.tube(&format!("seat_stub_{tag}_{side}"), &jp_base, &jp_top, S, &format!("Seat Mount Stub {up}{side}"), MAIN);
        }
    }

    // =====================================================================================
    // 4. REAR MOTOR BAY — 4 BOLT-ON ADAPTER PLATE FLANGES (Electric or Gas)
    // =====================================================================================
    let y_motor = 6.5;
    let x_mot_f = x_firewall - 3.0;
    let x_mot_r = x_tail + 4.2;
    for (side, s) in SIDES {
        let jm_r = b.cope(&format!("mot_rail_r_{side}"), "x_motor_r", pt(x_mot_r, s * y_motor, z_low));
        let jm_f = b.cope(&format!("mot_rail_f_{side}"), "x_motor_f", pt(x_mot_f, s * y_motor, z_low));
        b.tube(&format!("mot_rail_{side}"), &jm_r, &jm_f, S, &format!("Motor Bay Sub-Rail {side}"), MAIN);

        // 4 coplanar 3/8"-bolt flanges at Z = z_low + 2.75" for bolt-on gas/EV adapter plates
        for (tag, xpad) in [("r", x_mot_r + 2.2), ("f", x_mot_f - 2.2)] {
            let up = tag.to_uppercase();
            let jmb = b.cope(
                &format!("mot_pad_base_{tag}_{side}"),
                &format!("mot_rail_{side}"),
                pt(xpad, s * y_motor, z_low),
            );
            let fl = b.flange(&format!("Motor Adapter Flange {up}{side}"), "3/8", false, None, None);
            let jmt = b.joint(
                &format!("mot_pad_top_{tag}_{side}"),
                pt(xpad, s * y_motor, z_low + 2.75),
                Some(fl),
                true,
            );
            b.tube(&format!("mot_stub_{tag}_{side}"), &jmb, &jmt, S, &format!("Motor Mount Stub {up}{side}"), MAIN);
        }
    }

    // =====================================================================================
    // 5. DASH HOOP & MODULAR STEERING MOUNTS (Mechanical OR Drive-by-Wire)
    // =====================================================================================
    let x_dash = x_cockpit_f - 8.2;
    let j_dash_l = b.cope("dash_base_L", &upper_main_rear["L"], pt(x_dash, y_cockpit, z_mid));
    let j_dash_r = b.cope("dash_base_R", &upper_main_rear["R"], pt(x_dash, -y_cockpit, z_mid));
    let dash_tids = b.bent_run(
        "dash_hoop",
        &[
            pt(x_dash, y_cockpit, z_mid),
            pt(x_dash, y_cockpit - 1.5, z_dash_top),
            pt(x_dash, -(y_cockpit - 1.5), z_dash_top),
            pt(x_dash, -y_cockpit, z_mid),
        ],
        P,
        Some(&j_dash_l),
        Some(&j_dash_r),
        MAIN,
        "Dash Steering Hoop",
    );
    let dash_top_tube = dash_tids.get(1).cloned().unwrap_or_default();

    // Modular steering column / drive-by-wire helm mount flange at center of dash hoop (Y = 0)
    let j_steer_col_b = b.cope("steer_col_base", &dash_top_tube, pt(x_dash, 0.0, z_dash_top));
    let fl = b.flange("Modular Steering Column / DBW Helm Flange", "5/16", false, None, None);
    let j_steer_col_f = b.joint("steer_col_flange", pt(x_dash - 3.0, 0.0, z_dash_top - 1.0), Some(fl), true);
    b.tube("steer_col_stub", &j_steer_col_b, &j_steer_col_f, S, "Steering Column / DBW Mount Stub", MAIN);

    // Modular lower steering rack / linear actuator mount flanges on front lower crossmember
    for (side, s) in SIDES {
        let jsr_b = b.cope(&format!("steer_rack_base_{side}"), "x_front_rack", pt(x_front_aft + 6.5, s * 3.5, z_low));
        let fl = b.flange(&format!("Steering Rack / DBW Actuator Flange {side}"), "5/16", false, None, None);
        let jsr_t = b.joint(
            &format!("steer_rack_pad_{side}"),
            pt(x_front_aft + 6.5, s * 3.5, z_low + 2.75),
            Some(fl),
            true,
        );
        b.tube(&format!("steer_rack_stub_{side}"), &jsr_b, &jsr_t, S, &format!("Steering Rack Stub {side}"), MAIN);
    }

    // =====================================================================================
    // 6. BOLT-ON INDEPENDENT SUSPENSION PICKUP FLANGES (Front & Rear, Adjustable)
    // =====================================================================================
    let stub_out = 2.75;
    for (side, s) in SIDES {
        let susp = |b: &mut Builder, base_id: &str, fl_id: &str, stub_id: &str, host: &str, x: f64, y: f64, z: f64, fl_name: &str, stub_name: &str| {
            let jb = b.cope(&format!("{base_id}_{side}"), host, pt(x, s * y, z));
            let fl = b.flange(&format!("{fl_name} {side}"), "5/16", false, None, None);
            let jo = b.joint(&format!("{fl_id}_{side}"), pt(x, s * (y + stub_out), z), Some(fl), true);
            b.tube(&format!("{stub_id}_{side}"), &jb, &jo, S, &format!("{stub_name} {side}"), MAIN);
        };
        // Front lower & upper outboard-facing suspension flanges at X = x_front_axle
        susp(
            &mut b, "fsusp_fl_lo_b", "fsusp_fl_lo", "fsusp_stub_lo", &lower_main_front[side],
            x_front_axle, y_front, z_low, "Front Lower Susp Flange", "Front Lower Susp Stub",
        );
        susp(
            &mut b, "fsusp_fl_up_b", "fsusp_fl_up", "fsusp_stub_up", &upper_main_front[side],
            x_front_axle, y_front, z_front_up, "Front Upper Susp / Shock Flange", "Front Upper Susp Stub",
        );
        // Rear lower & upper outboard-facing suspension flanges (staggered clear of upright at X = 0)
        let x_rsusp_fl = x_rear_axle - 2.6;
        susp(
            &mut b, "rsusp_fl_lo_b", "rsusp_fl_lo", "rsusp_stub_lo", &lower_main_rear[side],
            x_rsusp_fl, y_cockpit, z_low, "Rear Lower Susp Flange", "Rear Lower Susp Stub",
        );
        susp(
            &mut b, "rsusp_fl_up_b", "rsusp_fl_up", "rsusp_stub_up", &upper_main_rear[side],
            x_rsusp_fl, y_cockpit, z_mid, "Rear Upper Susp / Shock Flange", "Rear Upper Susp Stub",
        );
    }

    // =====================================================================================
    // 7. SIDE BATTERY PODS & CLOSED-WHEEL NERF RAILS (CNC-Bent, Parametric Width)
    // =====================================================================================
    if cfg.include_sidepods {
        // Keep taper angle <= 28 deg from square so all 8 sidepod copes keep self-fixturing tabs
        let dy_pod = y_pod - y_cockpit;
        let pod_taper = r3((dy_pod * 0.50).min((x_pod_front - x_pod_rear) * 0.22));
        let x_pod_r_out = x_pod_rear + pod_taper;
        let x_pod_f_out = x_pod_front - pod_taper;
        let z_pod_up = z_mid - 2.5; // 9.0" at the default beltline

        for (side, s) in SIDES {
            let lmr = lower_main_rear[side].clone();
            let umr = upper_main_rear[side].clone();
            let jpl_r = b.cope(&format!("pod_lo_r_{side}"), &lmr, pt(x_pod_rear, s * y_cockpit, z_low));
            let jpl_f = b.cope(&format!("pod_lo_f_{side}"), &lmr, pt(x_pod_front, s * y_cockpit, z_low));
            let pl_tids = b.bent_run(
                &format!("pod_lo_{side}"),
                &[
                    pt(x_pod_rear, s * y_cockpit, z_low),
                    pt(x_pod_r_out, s * y_pod, z_low),
                    pt(x_pod_f_out, s * y_pod, z_low),
                    pt(x_pod_front, s * y_cockpit, z_low),
                ],
                S,
                Some(&jpl_r),
                Some(&jpl_f),
                MAIN,
                &format!("Lower Battery Sidepod Rail {side}"),
            );

            let jpu_r = b.cope(&format!("pod_up_r_{side}"), &umr, pt(x_pod_rear, s * y_cockpit, z_mid));
            let jpu_f = b.cope(&format!("pod_up_f_{side}"), &umr, pt(x_pod_front, s * y_cockpit, z_mid));
            let pu_tids = b.bent_run(
                &format!("pod_up_{side}"),
                &[
                    pt(x_pod_rear, s * y_cockpit, z_mid),
                    pt(x_pod_r_out, s * y_pod, z_pod_up),
                    pt(x_pod_f_out, s * y_pod, z_pod_up),
                    pt(x_pod_front, s * y_cockpit, z_mid),
                ],
                S,
                Some(&jpu_r),
                Some(&jpu_f),
                MAIN,
                &format!("Upper Battery Sidepod Rail {side}"),
            );
            let pl_mid = pl_tids.get(1).cloned().unwrap_or_default();
            let pu_mid = pu_tids.get(1).cloned().unwrap_or_default();

            // Two vertical sidepod corner/body posts connecting lower & upper outer straight rails
            let mid_pod_x = (x_pod_r_out + x_pod_f_out) / 2.0;
            let half_span = 2.5_f64.max((x_pod_f_out - x_pod_r_out) * 0.25);
            for (tag, xpost) in [("r", mid_pod_x - half_span), ("f", mid_pod_x + half_span)] {
                let jpv_lo = b.cope(&format!("pod_v_lo_{tag}_{side}"), &pl_mid, pt(xpost, s * y_pod, z_low));
                let jpv_hi = b.cope(&format!("pod_v_hi_{tag}_{side}"), &pu_mid, pt(xpost, s * y_pod, z_pod_up));
                b.tube(
                    &format!("pod_post_{tag}_{side}"),
                    &jpv_lo,
                    &jpv_hi,
                    S,
                    &format!("Sidepod Post {}{side}", tag.to_uppercase()),
                    MAIN,
                );
            }

            // Battery tray floor support tie-bar centered at mid_pod_x
            let x_tie = r3(mid_pod_x);
            let jpt_in = b.cope(&format!("pod_tie_in_{side}"), &lmr, pt(x_tie, s * y_cockpit, z_low));
            let jpt_out = b.cope(&format!("pod_tie_out_{side}"), &pl_mid, pt(x_tie, s * y_pod, z_low));
            b.tube(&format!("pod_tie_{side}"), &jpt_in, &jpt_out, S, &format!("Battery Pod Floor Support {side}"), MAIN);
        }
    }

    // =====================================================================================
    // 8. BOLT-ON REMOVABLE 6-POINT ROLL CAGE (Separate Weldment via Flange Pairs)
    // =====================================================================================
    let x_cage_main = x_firewall + 1.0;
    let x_cage_front = x_cockpit_f - 4.0;
    let x_cage_tail = x_tail + 2.5;

    let mut cage_flange_joints: BTreeMap<String, String> = BTreeMap::new();
    for (side, s) in SIDES {
        let umr = upper_main_rear[side].clone();
        // All 6 chassis cage stubs share identical height (z_mid -> z_cage_base) and a horizontal
        // flange plane: 1 stub BOM part, 1 flange BOM part, and the cage drops straight on.
        let cage_flange = |b: &Builder, label: &str, stub_id: &str| -> FlangeDef {
            let plane = if cfg.include_roll_cage { Some(stub_id) } else { None };
            b.flange(label, "5/16", false, None, plane)
        };

        let stub = format!("cage_main_stub_{side}");
        let jcm_b = b.cope(&format!("cage_main_stub_b_{side}"), &umr, pt(x_cage_main, s * y_cockpit, z_mid));
        let fl = cage_flange(&b, &format!("Roll Cage Main Flange {side}"), &stub);
        let jcm_f = b.joint(&format!("cage_main_flange_{side}"), pt(x_cage_main, s * y_cockpit, z_cage_base), Some(fl), true);
        b.tube(&stub, &jcm_b, &jcm_f, P, &format!("Cage Main Mount Stub {side}"), MAIN);
        cage_flange_joints.insert(format!("main_{side}"), jcm_f);

        let stub = format!("cage_apillar_stub_{side}");
        let jcf_b = b.cope(&format!("cage_apillar_stub_b_{side}"), &umr, pt(x_cage_front, s * y_cockpit, z_mid));
        let fl = cage_flange(&b, &format!("Roll Cage A-Pillar Flange {side}"), &stub);
        let jcf_f = b.joint(&format!("cage_apillar_flange_{side}"), pt(x_cage_front, s * y_cockpit, z_cage_base), Some(fl), true);
        b.tube(&stub, &jcf_b, &jcf_f, P, &format!("Cage A-Pillar Stub {side}"), MAIN);
        cage_flange_joints.insert(format!("front_{side}"), jcf_f);

        let stub = format!("cage_rear_stub_{side}");
        let jct_b = b.cope(&format!("cage_rear_stub_b_{side}"), &umr, pt(x_cage_tail, s * y_cockpit, z_mid));
        let fl = cage_flange(&b, &format!("Roll Cage Rear Flange {side}"), &stub);
        let jct_f = b.joint(
            &format!("cage_rear_flange_{side}"),
            pt(x_cage_tail, s * y_cockpit, z_cage_base),
            Some(fl),
            !cfg.include_roll_cage,
        );
        b.tube(&stub, &jct_b, &jct_f, P, &format!("Cage Rear Mount Stub {side}"), MAIN);
        cage_flange_joints.insert(format!("tail_{side}"), jct_f);
    }

    if cfg.include_roll_cage {
        let x_hoop_top = x_cage_main - 3.0;
        let y_hoop_top = y_cockpit - 1.5;
        let hoop_tids = b.bent_run(
            "cage_hoop",
            &[
                pt(x_cage_main, y_cockpit, z_cage_base),
                pt(x_hoop_top, y_hoop_top, z_cage_top),
                pt(x_hoop_top, -y_hoop_top, z_cage_top),
                pt(x_cage_main, -y_cockpit, z_cage_base),
            ],
            P,
            Some(&cage_flange_joints["main_L"]),
            Some(&cage_flange_joints["main_R"]),
            CAGE,
            "Main Roll Hoop",
        );
        let hoop = |i: usize| hoop_tids.get(i).cloned().unwrap_or_default();
        let cage_rise = z_cage_top - z_cage_base;
        let on_leg = |z: f64| -> (f64, f64) {
            let t = (z - z_cage_base) / cage_rise;
            (
                x_cage_main + t * (x_hoop_top - x_cage_main),
                y_cockpit + t * (y_hoop_top - y_cockpit),
            )
        };

        // Harness / reclined seat-back support crossbar
        let z_cage_harness = z_cage_base + 6.0; // 20.5" at the default beltline
        let (x_h, y_h) = on_leg(z_cage_harness);
        let jh_l = b.cope("cage_harness_L", &hoop(0), pt(x_h, y_h, z_cage_harness));
        let jh_r = b.cope("cage_harness_R", &hoop(2), pt(x_h, -y_h, z_cage_harness));
        b.tube("cage_harness_bar", &jh_l, &jh_r, S, "Harness / Upper Seat Stay Bar", CAGE);

        // Main hoop diagonal rollover brace
        let jd_hi = b.cope("cage_diag_hi", &hoop(1), pt(x_hoop_top, y_hoop_top - 4.8, z_cage_top));
        let jd_lo = b.cope("cage_diag_lo", "cage_harness_bar", pt(x_h, -(y_h - 4.2), z_cage_harness));
        b.tube("cage_main_diag", &jd_hi, &jd_lo, S, "Main Hoop Rollover Diagonal", CAGE);

        // Left & right A-pillar / roof halo rails + rear downbars
        let x_brow = x_cockpit_f - 13.0; // ~28 deg windshield rake
        let z_roof_join = z_cage_top - 4.3;
        let (x_rj, y_rj) = on_leg(z_roof_join);
        let z_down_join = z_cage_top - 7.8;
        let (x_dj, y_dj) = on_leg(z_down_join);

        let mut roof_mid: BTreeMap<&str, String> = BTreeMap::new();
        for (side, s) in SIDES {
            let hoop_leg = if side == "L" { hoop(0) } else { hoop(2) };
            let j_roof_aft = b.cope(&format!("cage_roof_aft_{side}"), &hoop_leg, pt(x_rj, s * y_rj, z_roof_join));
            let rtids = b.bent_run(
                &format!("cage_apillar_{side}"),
                &[
                    pt(x_cage_front, s * y_cockpit, z_cage_base),
                    pt(x_brow, s * y_rj, z_cage_front_top),
                    pt(x_rj, s * y_rj, z_roof_join),
                ],
                P,
                Some(&cage_flange_joints[&format!("front_{side}")]),
                Some(&j_roof_aft),
                CAGE,
                &format!("A-Pillar & Roof Rail {side}"),
            );
            roof_mid.insert(side, rtids.get(1).cloned().unwrap_or_default());

            let j_down_top = b.cope(&format!("cage_down_top_{side}"), &hoop_leg, pt(x_dj, s * y_dj, z_down_join));
            b.tube(
                &format!("cage_downbar_{side}"),
                &cage_flange_joints[&format!("tail_{side}")],
                &j_down_top,
                P,
                &format!("Rear Cage Downbar {side}"),
                CAGE,
            );
        }

        // Windshield brow header crossbar
        let brow_u = 0.38;
        let x_hdr = x_brow + brow_u * (x_rj - x_brow);
        let z_hdr = z_cage_front_top + brow_u * (z_roof_join - z_cage_front_top);
        let j_hdr_l = b.cope("cage_brow_L", &roof_mid["L"], pt(x_hdr, y_rj, z_hdr));
        let j_hdr_r = b.cope("cage_brow_R", &roof_mid["R"], pt(x_hdr, -y_rj, z_hdr));
        b.tube("cage_brow_bar", &j_hdr_l, &j_hdr_r, S, "Roof Header Crossbar", CAGE);
    }

    // =====================================================================================
    // 9. OPTIONAL BELLY PAN SKID PLATE COVER (Laser-Cut Sheet Metal)
    // =====================================================================================
    let mut covers: BTreeMap<String, CoverDef> = BTreeMap::new();
    if cfg.include_belly_pan {
        // Lower perimeter projected to XY (counter-clockwise seen from +Z), on tube centerlines.
        let centerline: Vec<[f64; 2]> = vec![
            [x_tail, -y_cockpit],
            [x_cockpit_f, -y_cockpit],
            [x_front_aft, -y_front],
            [x_nose, -y_front],
            [x_nose, y_front],
            [x_front_aft, y_front],
            [x_cockpit_f, y_cockpit],
            [x_tail, y_cockpit],
        ];
        // The pan reaches the outer tangent of the perimeter rails.
        let polygon = offset_polygon_ccw(&centerline, mat.primary_od_in / 2.0);
        // Mounting holes on the tube centerlines (weld-nut / rivnut tabs), <= ~9" pitch.
        let mut holes = Vec::new();
        let n = centerline.len();
        for i in 0..n {
            let a = centerline[i];
            let c = centerline[(i + 1) % n];
            let len = ((c[0] - a[0]).powi(2) + (c[1] - a[1]).powi(2)).sqrt();
            let count = (len / 9.0).ceil().max(1.0) as usize;
            for k in 0..count {
                let t = (k as f64 + 0.5) / count as f64;
                holes.push(PlateHole {
                    x_in: r3(a[0] + (c[0] - a[0]) * t),
                    y_in: r3(a[1] + (c[1] - a[1]) * t),
                    diameter_in: COVER_HOLE_DIA_IN,
                    label: "mount_1/4".into(),
                });
            }
        }
        covers.insert(
            "belly_pan".into(),
            CoverDef {
                id: "belly_pan".into(),
                name: "Cockpit & Nose Belly Pan".into(),
                weldment: MAIN.into(),
                tube_ids: vec![
                    lower_main_rear["L"].clone(),
                    "main_low_L_s1".into(),
                    lower_main_front["L"].clone(),
                    "nose_low_x".into(),
                    lower_main_front["R"].clone(),
                    "main_low_R_s1".into(),
                    lower_main_rear["R"].clone(),
                    "tail_low_x".into(),
                ],
                thickness_in: mat.cover_thickness_in,
                material_spec: mat.sheet_material_spec(),
                sheet_group: mat.sheet_group(mat.cover_thickness_in),
                oshcut_sheet_id: mat.oshcut_ids.as_ref().map(|o| o.cover_sheet),
                side: "negative".into(),
                joint_margin_in: 0.125,
                polygon_in: polygon,
                z_top_in: 0.0,
                holes,
            },
        );
    }

    if let Some(e) = b.err.take() {
        bail!("internal frame construction error: {e}");
    }

    // =====================================================================================
    // 10. USER / AI OVERRIDES: custom tubes, flange overrides, suppressed tubes
    // =====================================================================================
    let mut warnings: Vec<String> = Vec::new();
    b.custom = true;
    for ct in &cfg.overrides.custom_tubes {
        add_custom_tube(&mut b, ct)?;
    }
    if let Some(e) = b.err.take() {
        bail!("custom tube error: {e}");
    }

    let Builder { mut joints, mut tubes, mut tube_order, mut bent_runs, .. } = b;

    for fo in &cfg.overrides.flange_overrides {
        let Some(j) = joints.get_mut(&fo.joint_id) else {
            warnings.push(format!("flange override ignored: joint {:?} does not exist", fo.joint_id));
            continue;
        };
        let Some(existing) = j.flange.clone() else {
            warnings.push(format!("flange override ignored: joint {:?} has no flange", fo.joint_id));
            continue;
        };
        if fo.remove {
            j.flange = None;
            continue;
        }
        j.flange = Some(make_flange(
            &mat,
            fo.name.as_deref().unwrap_or(&existing.name),
            fo.bolt.as_deref().unwrap_or(&existing.bolt),
            fo.light.unwrap_or(existing.light),
            fo.size_in.or(existing.size_in),
            existing.plane.clone(),
        ));
    }

    // Suppressed tubes: a bent run is one physical part, so removing any segment (or the run
    // id itself) removes the whole run.
    let mut removed: BTreeSet<String> = BTreeSet::new();
    for rid in &cfg.overrides.removed_tube_ids {
        if let Some(t) = tubes.get(rid) {
            match &t.run_group {
                Some(g) => {
                    let g = g.clone();
                    removed.extend(tubes.values().filter(|t| t.run_group.as_deref() == Some(&g)).map(|t| t.id.clone()));
                }
                None => {
                    removed.insert(rid.clone());
                }
            }
        } else if bent_runs.iter().any(|r| &r.id == rid) {
            removed.extend(tubes.values().filter(|t| t.run_group.as_deref() == Some(rid)).map(|t| t.id.clone()));
        } else {
            warnings.push(format!("removed tube id {rid:?} does not exist in this configuration"));
        }
    }
    if !removed.is_empty() {
        tubes.retain(|id, _| !removed.contains(id));
        tube_order.retain(|id| !removed.contains(id));
        bent_runs.retain(|r| r.tube_ids.iter().all(|t| !removed.contains(t)));
        let used: BTreeSet<&str> = tubes.values().flat_map(|t| [t.start.as_str(), t.end.as_str()]).collect();
        joints.retain(|id, _| used.contains(id.as_str()));
        for j in joints.values_mut() {
            if let Some(c) = &j.cope
                && removed.contains(&c.host_tube_id) {
                    warnings.push(format!(
                        "joint {:?} was coped onto removed tube {:?}; that tube end is now unsupported",
                        j.id, c.host_tube_id
                    ));
                    j.cope = None;
                    j.auto_tabs = false;
                    j.tabs = false;
                }
            if let Some(f) = &mut j.flange
                && f.plane.as_ref().is_some_and(|p| removed.contains(p)) {
                    f.plane = None;
                }
        }
        for c in covers.values() {
            let missing: Vec<&String> = c.tube_ids.iter().filter(|t| removed.contains(*t)).collect();
            if !missing.is_empty() {
                warnings.push(format!(
                    "cover {:?} is fastened to removed perimeter tube(s) {:?}",
                    c.id, missing
                ));
            }
        }
    }

    // Tube lengths.
    for t in tubes.values_mut() {
        if let (Some(a), Some(c)) = (joints.get(&t.start), joints.get(&t.end)) {
            t.length_in = vnorm(vsub(c.position, a.position));
        }
    }

    // Resolve auto tabs: self-fixturing tabs on every cope within 28.5 deg of perpendicular.
    let mut j_to_tubes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for tid in &tube_order {
        let t = &tubes[tid];
        j_to_tubes.entry(t.start.clone()).or_default().push(tid.clone());
        j_to_tubes.entry(t.end.clone()).or_default().push(tid.clone());
    }
    let positions: BTreeMap<String, Vec3> = joints.iter().map(|(k, j)| (k.clone(), j.position)).collect();
    for (jid, j) in joints.iter_mut() {
        let auto = std::mem::take(&mut j.auto_tabs);
        let Some(cope) = &j.cope else { continue };
        let Some(host) = tubes.get(&cope.host_tube_id) else { continue };
        let attached = j_to_tubes.get(jid).map(Vec::as_slice).unwrap_or(&[]);
        let Some(first) = attached.first() else { continue };
        let bt = &tubes[first];
        let (Some(h0), Some(h1), Some(b0), Some(b1)) = (
            positions.get(&host.start),
            positions.get(&host.end),
            positions.get(&bt.start),
            positions.get(&bt.end),
        ) else {
            continue;
        };
        let ang = angle_from_square_deg(vsub(*b1, *b0), vsub(*h1, *h0));
        j.cope_angle_from_square_deg = Some(ang);
        // Directed branch axis: from this cope joint toward the branch's other end.
        let away = if bt.start == *jid { vsub(*b1, *b0) } else { vsub(*b0, *b1) };
        j.cope_included_angle_deg = Some(included_angle_deg(away, vsub(*h1, *h0)));
        if auto && attached.len() == 1 && ang <= AUTO_TAB_MAX_DEG {
            j.tabs = true;
        }
    }

    // Key dimensions (inches).
    let pod = cfg.include_sidepods;
    let mut kd: BTreeMap<String, f64> = BTreeMap::new();
    let mut put = |k: &str, v: f64| {
        kd.insert(k.to_string(), r3(v));
    };
    put("wheelbase_length", wb);
    put("wheelbase_width", tw);
    put("overall_frame_length", x_nose - x_tail + mat.primary_od_in);
    put("cockpit_half_width", y_cockpit);
    put("cockpit_clear_inner_width", 2.0 * y_cockpit - mat.primary_od_in);
    put("cockpit_length_fw_to_dash", x_cockpit_f - x_firewall);
    put("legroom_fw_to_nose", x_nose - x_firewall);
    put("front_bulkhead_half_width", y_front);
    put(
        "sidepod_outer_width",
        if pod { 2.0 * y_pod + mat.secondary_od_in } else { 2.0 * y_cockpit + mat.primary_od_in },
    );
    put("sidepod_bay_clear_width_each", if pod { y_pod - y_cockpit - 1.125 } else { 0.0 });
    put("sidepod_length", if pod { x_pod_front - x_pod_rear } else { 0.0 });
    put("motor_bay_length", x_firewall - x_tail);
    put("motor_bay_clear_width", 2.0 * y_cockpit - mat.primary_od_in);
    put("beltline_height", z_mid + mat.primary_od_in / 2.0);
    put("dash_height", z_dash_top + mat.primary_od_in / 2.0);
    put("cage_flange_datum_height", z_cage_base);
    put(
        "roll_cage_height",
        if cfg.include_roll_cage { z_cage_top } else { z_dash_top } + mat.primary_od_in / 2.0,
    );

    Ok(FrameDesign {
        config: cfg.clone(),
        material: mat,
        name: title,
        joints,
        tubes,
        tube_order,
        bent_runs,
        covers,
        removed_tube_ids: removed.into_iter().collect(),
        warnings,
        key_dimensions_in: kd,
    })
}

fn custom_flange(b: &Builder, ct: &CustomTube, spec: &FlangeSpec, end: &str) -> FlangeDef {
    let name = if spec.name.is_empty() {
        format!("{} {end} Flange", if ct.name.is_empty() { &ct.id } else { &ct.name })
    } else {
        spec.name.clone()
    };
    b.flange(&name, &spec.bolt, spec.light, spec.size_in, None)
}

fn add_custom_tube(b: &mut Builder, ct: &CustomTube) -> anyhow::Result<()> {
    let id = ct.id.as_str();
    if b.tubes.contains_key(id) || b.bent_runs.iter().any(|r| r.id == id) {
        bail!("custom tube id {id:?} collides with an existing tube or bent run id");
    }
    let pts: Vec<Vec3> = ct.points.iter().map(|p| pt(p[0], p[1], p[2])).collect();
    let n = pts.len();
    let name = if ct.name.is_empty() { id.to_string() } else { ct.name.clone() };
    let end_joint = |b: &mut Builder, idx: usize, spec: &Option<FlangeSpec>, tag: &str| -> String {
        let jid = format!("{id}_j{idx}");
        let p = pts[idx];
        if let Some(spec) = spec {
            let fl = custom_flange(b, ct, spec, tag);
            b.joint(&jid, p, Some(fl), true)
        } else if let Some(host) = b.snap_host(p, id) {
            b.cope(&jid, &host, p)
        } else {
            b.joint(&jid, p, None, false)
        }
    };
    let j0 = end_joint(b, 0, &ct.flange_start, "Start");
    let j1 = end_joint(b, n - 1, &ct.flange_end, "End");
    if n == 2 {
        b.tube(id, &j0, &j1, ct.tier, &name, &ct.weldment);
    } else {
        b.bent_run(id, &pts, ct.tier, Some(&j0), Some(&j1), &ct.weldment, &name);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// FrameDesign queries
// ---------------------------------------------------------------------------------------

struct FlangeGroup {
    key: String,
    plate: FlatPlateSpec,
}

impl FrameDesign {
    pub fn joint_pos(&self, joint_id: &str) -> Option<Vec3> {
        self.joints.get(joint_id).map(|j| j.position)
    }

    /// Start and end centerline points of a tube segment.
    pub fn tube_endpoints(&self, tube_id: &str) -> Option<(Vec3, Vec3)> {
        let t = self.tubes.get(tube_id)?;
        Some((self.joint_pos(&t.start)?, self.joint_pos(&t.end)?))
    }

    /// Tube segment ids attached to a joint, in construction order.
    pub fn attached_tubes(&self, joint_id: &str) -> Vec<&TubeDef> {
        self.tube_order
            .iter()
            .filter_map(|id| self.tubes.get(id))
            .filter(|t| t.start == joint_id || t.end == joint_id)
            .collect()
    }

    /// Every physical tube part in construction order: continuous bent runs plus straight
    /// standalone tubes (expressed as 2-point runs whose id is the tube id).
    pub fn fab_runs(&self) -> Vec<BentRunDef> {
        let mut out = Vec::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for tid in &self.tube_order {
            let Some(t) = self.tubes.get(tid) else { continue };
            if let Some(g) = &t.run_group {
                if seen.insert(g.as_str())
                    && let Some(r) = self.bent_runs.iter().find(|r| &r.id == g) {
                        out.push(r.clone());
                    }
                continue;
            }
            let Some((a, c)) = self.tube_endpoints(tid) else { continue };
            let min_straight = match t.tier {
                TubeTier::Primary => self.material.primary_min_straight_in,
                TubeTier::Secondary => self.material.secondary_min_straight_in,
            };
            out.push(BentRunDef {
                id: t.id.clone(),
                name: t.name.clone(),
                points: vec![a, c],
                joint_ids: vec![t.start.clone(), t.end.clone()],
                tube_ids: vec![t.id.clone()],
                tier: t.tier,
                od_in: t.od_in,
                wall_in: t.wall_in,
                clr_in: t.clr_in,
                min_straight_in: min_straight,
                oshcut_profile_id: t.oshcut_profile_id,
                weldment: t.weldment.clone(),
                category: t.category.clone(),
                is_custom: t.is_custom,
            });
        }
        out
    }

    /// Number of physical tube parts (bent runs count once).
    pub fn tube_part_count(&self) -> usize {
        self.fab_runs().len()
    }

    /// Sorted list of weldment names present in the design.
    pub fn weldment_names(&self) -> Vec<String> {
        let mut set: BTreeSet<String> = self.tubes.values().map(|t| t.weldment.clone()).collect();
        set.extend(self.covers.values().map(|c| c.weldment.clone()));
        let mut v: Vec<String> = set.into_iter().collect();
        // Main chassis first, roll cage second, everything else alphabetical.
        v.sort_by_key(|w| (w != WELDMENT_MAIN, w != WELDMENT_CAGE, w.clone()));
        v
    }

    fn flange_groups(&self) -> (Vec<FlangeInstance>, Vec<FlangeGroup>) {
        struct Pending {
            inst: FlangeInstance,
            key: String,
            canonical_slot: f64,
        }
        let mut pending: Vec<Pending> = Vec::new();
        for (jid, j) in &self.joints {
            let Some(fl) = &j.flange else { continue };
            let attached = self.attached_tubes(jid);
            if attached.is_empty() {
                continue;
            }
            let Some(bolt_dia) = bolt_clearance_dia_in(&fl.bolt) else { continue };
            let dir_into = |t: &TubeDef| -> Option<Vec3> {
                let other = if t.end == *jid { &t.start } else { &t.end };
                let d = vsub(j.position, self.joint_pos(other)?);
                (vnorm(d) > 1e-9).then(|| vunit(d))
            };
            let plane_tube = fl
                .plane
                .as_ref()
                .and_then(|p| attached.iter().find(|t| &t.id == p))
                .copied()
                .unwrap_or(attached[0]);
            let Some(normal) = dir_into(plane_tube) else { continue };
            let u = if normal[2].abs() > 0.9 {
                vunit(vsub([1.0, 0.0, 0.0], vscale(normal, normal[0])))
            } else {
                vunit(vcross([0.0, 0.0, 1.0], normal))
            };
            let v = vcross(normal, u);
            let max_od = attached.iter().map(|t| t.od_in).fold(0.0, f64::max);
            let size = fl.size_in.unwrap_or_else(|| default_flange_size_in(max_od, &fl.bolt));
            let bolt_offset = r3(size / 2.0 - bolt_edge_distance_in(&fl.bolt));

            let mut done: Vec<&str> = Vec::new();
            for t in &attached {
                if done.contains(&t.weldment.as_str()) {
                    continue;
                }
                done.push(&t.weldment);
                let Some(d) = dir_into(t) else { continue };
                let primary_side = t.weldment == plane_tube.weldment;
                let cos_tilt = vdot(d, normal).abs().clamp(0.0, 1.0);
                let tilt = cos_tilt.acos().to_degrees();
                let in_plane = vsub(d, vscale(normal, vdot(d, normal)));
                let slot_angle = if tilt > 1.0 && vnorm(in_plane) > 1e-9 {
                    vdot(in_plane, v).atan2(vdot(in_plane, u)).to_degrees()
                } else {
                    0.0
                };
                let tilt_key = if tilt > 1.0 { (tilt * 10.0).round() / 10.0 } else { 0.0 };
                let canonical = if tilt > 1.0 { (canonical_slot_angle(slot_angle) * 10.0).round() / 10.0 } else { 0.0 };
                let key = format!(
                    "{}|{:.3}|{:.3}|{}|{:.3}|{:.1}|{:.1}|{}",
                    t.weldment, fl.thickness_in, size, fl.bolt, t.od_in, tilt_key, canonical, fl.material_spec
                );
                let (lo, hi) = if primary_side { (-fl.thickness_in, 0.0) } else { (0.0, fl.thickness_in) };
                let id = if primary_side {
                    format!("flange_{jid}")
                } else {
                    format!("flange_{jid}_{}", slug(&t.weldment))
                };
                pending.push(Pending {
                    inst: FlangeInstance {
                        id,
                        joint_id: jid.clone(),
                        tube_id: t.id.clone(),
                        name: fl.name.clone(),
                        weldment: t.weldment.clone(),
                        plate_id: String::new(),
                        center: j.position,
                        normal,
                        u,
                        v,
                        offset_lo: lo,
                        offset_hi: hi,
                        thickness_in: fl.thickness_in,
                        size_in: size,
                        bolt: fl.bolt.clone(),
                        bolt_hole_dia_in: bolt_dia,
                        bolt_offset_in: bolt_offset,
                        tube_od_in: t.od_in,
                        tilt_deg: tilt_key,
                        slot_angle_deg: slot_angle,
                        material_spec: fl.material_spec.clone(),
                        sheet_group: fl.sheet_group.clone(),
                        outline_in: flange_outline(size),
                    },
                    key,
                    canonical_slot: canonical,
                });
            }
        }

        // Unique groups, ordered main chassis first then by key for stable ids.
        let mut keys: Vec<String> = pending.iter().map(|p| p.key.clone()).collect();
        keys.sort_by_key(|k| (!k.starts_with(WELDMENT_MAIN), !k.starts_with(WELDMENT_CAGE), k.clone()));
        keys.dedup();
        let mut groups: Vec<FlangeGroup> = Vec::new();
        for (idx, key) in keys.iter().enumerate() {
            let members: Vec<&Pending> = pending.iter().filter(|p| &p.key == key).collect();
            let first = &members[0].inst;
            let e = first.bolt_offset_in;
            let mut holes: Vec<PlateHole> = [(-e, -e), (e, -e), (e, e), (-e, e)]
                .iter()
                .map(|(x, y)| PlateHole {
                    x_in: *x,
                    y_in: *y,
                    diameter_in: first.bolt_hole_dia_in,
                    label: format!("bolt_{}", first.bolt),
                })
                .collect();
            let mut inner = Vec::new();
            let bore_desc = if first.tilt_deg > 1.0 {
                inner.push(slot_polygon(first.tube_od_in, first.tilt_deg, members[0].canonical_slot));
                format!("{:.2}\" tube slot @ {:.1} deg", first.tube_od_in, first.tilt_deg)
            } else {
                holes.push(PlateHole {
                    x_in: 0.0,
                    y_in: 0.0,
                    diameter_in: r3(first.tube_od_in + TUBE_BORE_CLEARANCE_IN),
                    label: "tube_bore".into(),
                });
                format!("{:.2}\" tube bore", first.tube_od_in)
            };
            groups.push(FlangeGroup {
                key: key.clone(),
                plate: FlatPlateSpec {
                    id: format!("FLG-{:02}", idx + 1),
                    name: format!(
                        "Flange {:.2}\" sq x {:.3}\", 4x {}\" bolt, {}",
                        first.size_in, first.thickness_in, first.bolt, bore_desc
                    ),
                    weldment: first.weldment.clone(),
                    material_spec: first.material_spec.clone(),
                    thickness_in: first.thickness_in,
                    quantity: members.len() as u32,
                    outer_polygon_in: flange_outline(first.size_in),
                    holes,
                    inner_polygons_in: inner,
                    sheet_group: first.sheet_group.clone(),
                },
            });
        }
        let instances = pending
            .into_iter()
            .map(|mut p| {
                if let Some(g) = groups.iter().find(|g| g.key == p.key) {
                    p.inst.plate_id = g.plate.id.clone();
                }
                p.inst
            })
            .collect();
        (instances, groups)
    }

    /// Every physical flange plate placed in 3D.
    pub fn flange_instances(&self) -> Vec<FlangeInstance> {
        self.flange_groups().0
    }

    /// Exact 2D flat patterns for every unique welded flange group and every cover.
    /// `cam.rs` and `rfq.rs` both consume this list so nests, DXFs and BOMs always agree.
    pub fn flat_plates(&self) -> Vec<FlatPlateSpec> {
        let mut out: Vec<FlatPlateSpec> = self.flange_groups().1.into_iter().map(|g| g.plate).collect();
        for c in self.covers.values() {
            let min_x = c.polygon_in.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
            let min_y = c.polygon_in.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            out.push(FlatPlateSpec {
                id: c.id.clone(),
                name: c.name.clone(),
                weldment: c.weldment.clone(),
                material_spec: c.material_spec.clone(),
                thickness_in: c.thickness_in,
                quantity: 1,
                outer_polygon_in: c.polygon_in.iter().map(|p| [r3(p[0] - min_x), r3(p[1] - min_y)]).collect(),
                holes: c
                    .holes
                    .iter()
                    .map(|h| PlateHole {
                        x_in: r3(h.x_in - min_x),
                        y_in: r3(h.y_in - min_y),
                        diameter_in: h.diameter_in,
                        label: h.label.clone(),
                    })
                    .collect(),
                inner_polygons_in: Vec::new(),
                sheet_group: c.sheet_group.clone(),
            });
        }
        out
    }
}

/// Lowercase ASCII slug (`"Removable Roll Cage"` -> `"removable_roll_cage"`).
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigPatch, FlangeOverride};

    fn default_design() -> FrameDesign {
        build_frame(&FrameConfig::default()).unwrap()
    }

    #[test]
    fn default_matches_sloth_kart_topology() {
        let d = default_design();
        // Reference generator: 113 tube segments, 91 physical tubes, 190 joints,
        // 25 flange joints, 142 tabbed joints.
        assert_eq!(d.tubes.len(), 113);
        assert_eq!(d.tube_part_count(), 91);
        assert_eq!(d.joints.len(), 190);
        assert_eq!(d.joints.values().filter(|j| j.flange.is_some()).count(), 25);
        assert_eq!(d.joints.values().filter(|j| j.tabs).count(), 142);
        assert_eq!(d.weldment_names(), vec![WELDMENT_MAIN, WELDMENT_CAGE]);
        assert_eq!(d.name, "Sloth-Kart Modular Frame (WB 64x50 in)");
        assert_eq!(d.bent_runs.len(), 12);
        assert!(d.covers.is_empty());
        assert!(d.warnings.is_empty());

        // Spot-check exact ids and coordinates from the reference.
        assert_eq!(d.joint_pos("main_low_L_j0").unwrap(), [-10.5, 10.0, 0.625]);
        assert_eq!(d.joint_pos("main_up_R_j2").unwrap(), [54.0, -8.0, 10.0]);
        assert_eq!(d.joint_pos("steer_col_flange").unwrap(), [30.8, 0.0, 17.5]);
        let hoop = d.bent_runs.iter().find(|r| r.id == "cage_hoop").unwrap();
        assert_eq!(hoop.joint_ids, vec!["cage_main_flange_L", "cage_hoop_j1", "cage_hoop_j2", "cage_main_flange_R"]);
        assert_eq!(hoop.weldment, WELDMENT_CAGE);
        assert_eq!(d.joints["cage_hoop_j1"].mode, JointMode::Bend);
        assert_eq!(d.joints["cage_hoop_j1"].bend_radius, Some(3.75));
        let f = d.joints["mot_pad_top_f_L"].flange.as_ref().unwrap();
        assert_eq!((f.bolt.as_str(), f.name.as_str()), ("3/8", "Motor Adapter Flange FL"));
        assert_eq!(d.joints["cage_main_flange_L"].flange.as_ref().unwrap().plane.as_deref(), Some("cage_main_stub_L"));
        assert_eq!(d.tubes["cage_downbar_L"].weldment, WELDMENT_CAGE);
        assert_eq!(d.tubes["cage_main_stub_L"].weldment, WELDMENT_MAIN);
        assert_eq!(d.tubes["fw_diag"].oshcut_profile_id, Some(306));
        assert_eq!(d.key_dimensions_in["overall_frame_length"], 81.75);
        assert_eq!(d.key_dimensions_in["roll_cage_height"], 38.125);
    }

    #[test]
    fn included_angle_is_signed_and_square_measure_is_its_fold() {
        let host = [1.0, 0.0, 0.0];
        let lean = |deg: f64| [deg.to_radians().cos(), 0.0, deg.to_radians().sin()];
        for deg in [15.0, 45.0, 90.0, 135.0, 165.0] {
            let inc = included_angle_deg(lean(deg), host);
            assert!((inc - deg).abs() < 1e-9, "{deg}: {inc}");
            // The AWS perpendicularity measure is the unsigned fold of the included angle.
            assert!((angle_from_square_deg(lean(deg), host) - (90.0 - deg).abs()).abs() < 1e-9);
        }
        // An acute joint and its obtuse mirror are NOT the same joint.
        assert!((included_angle_deg(lean(45.0), host) - included_angle_deg(lean(135.0), host)).abs() > 89.0);
        // Reversing the branch direction mirrors the angle about 90.
        assert!((included_angle_deg([-1.0, 0.0, -1.0], host) - 135.0).abs() < 1e-9);
        assert_eq!(included_angle_deg([0.0; 3], host), 90.0);

        // Every resolved cope carries both, and they agree.
        let d = default_design();
        let mut obtuse = 0;
        let mut acute = 0;
        for j in d.joints.values().filter(|j| j.cope.is_some()) {
            let (Some(sq), Some(inc)) = (j.cope_angle_from_square_deg, j.cope_included_angle_deg) else {
                panic!("cope {} has no resolved angles", j.id);
            };
            assert!(inc > 0.0 && inc < 180.0, "{}: {inc}", j.id);
            assert!((sq - (90.0 - inc).abs()).abs() < 1e-6, "{}: {sq} vs {inc}", j.id);
            if inc > 90.5 {
                obtuse += 1;
            } else if inc < 89.5 {
                acute += 1;
            }
        }
        // The stock kart has copes on both sides of square: folding them was a real loss.
        assert!(obtuse > 0 && acute > 0, "obtuse {obtuse}, acute {acute}");
    }

    #[test]
    fn auto_tabs_follow_28_5_degree_rule() {
        let d = default_design();
        for j in d.joints.values() {
            if let (Some(_), Some(a)) = (&j.cope, j.cope_angle_from_square_deg)
                && d.attached_tubes(&j.id).len() == 1 {
                    assert_eq!(j.tabs, a <= AUTO_TAB_MAX_DEG, "joint {} at {a:.2} deg", j.id);
                }
        }
        // Vertical posts are square; the ~39 deg cockpit V-braces are not tab eligible.
        assert!(d.joints["post_fw_lo_L"].tabs);
        assert!(!d.joints["diag_cp_r_lo_L"].tabs);
    }

    #[test]
    fn flat_plates_are_exact_and_deduplicated() {
        let d = default_design();
        let inst = d.flange_instances();
        // 25 flange joints + 6 mating cage-side plates.
        assert_eq!(inst.len(), 31);
        let plates = d.flat_plates();
        assert_eq!(plates.iter().map(|p| p.quantity).sum::<u32>(), 31);
        assert!(plates.len() >= 4 && plates.len() <= 10, "{} unique plates", plates.len());
        for p in &plates {
            assert!(polygon_signed_area(&p.outer_polygon_in) > 0.0, "{} must be CCW", p.id);
            let bolts: Vec<&PlateHole> = p.holes.iter().filter(|h| h.label.starts_with("bolt_")).collect();
            assert_eq!(bolts.len(), 4);
            let has_bore = p.holes.iter().any(|h| h.label == "tube_bore");
            assert!(has_bore ^ !p.inner_polygons_in.is_empty(), "{} needs a bore or a slot", p.id);
            assert!(plate_net_area_in2(p) > 4.0);
            assert!(inst.iter().any(|i| i.plate_id == p.id));
        }
        let m516 = plates.iter().find(|p| p.holes.iter().any(|h| h.label == "bolt_5/16")).unwrap();
        assert!(m516.holes.iter().any(|h| (h.diameter_in - 0.344).abs() < 1e-9));
        let m38 = plates.iter().find(|p| p.holes.iter().any(|h| h.label == "bolt_3/8")).unwrap();
        assert!(m38.holes.iter().any(|h| (h.diameter_in - 0.406).abs() < 1e-9));
        assert_eq!(m38.quantity, 4);
        assert_eq!(m38.sheet_group, "0.188_a36");
        // The six chassis-side cage flanges are one part.
        let cage_chassis = inst.iter().find(|i| i.id == "flange_cage_main_flange_L").unwrap();
        let p = plates.iter().find(|p| p.id == cage_chassis.plate_id).unwrap();
        assert_eq!(p.quantity, 6);
        assert!(inst.iter().any(|i| i.id == "flange_cage_main_flange_L_removable_roll_cage"));
    }

    #[test]
    fn variants_build() {
        for (wb, tw) in [(54.0, 40.0), (58.0, 44.0), (72.0, 58.0), (80.0, 64.0)] {
            for mat in ["4130", "1020_dom", "a513", "6061_t6"] {
                let cfg = FrameConfig { wheelbase_length: wb, wheelbase_width: tw, material: mat.into(), ..Default::default() };
                let d = build_frame(&cfg).unwrap();
                assert_eq!(d.tubes.len(), 113);
                assert_eq!(d.tube_part_count(), 91);
            }
        }
        let no_cage = build_frame(&FrameConfig { include_roll_cage: false, ..Default::default() }).unwrap();
        assert_eq!(no_cage.weldment_names(), vec![WELDMENT_MAIN]);
        assert!(no_cage.joints["cage_rear_flange_L"].tabs);
        assert!(no_cage.joints["cage_main_flange_L"].flange.as_ref().unwrap().plane.is_none());
        assert_eq!(no_cage.flange_instances().len(), 25);
        let no_pods = build_frame(&FrameConfig { include_sidepods: false, ..Default::default() }).unwrap();
        assert_eq!(no_pods.tubes.len(), 95);
        assert_eq!(no_pods.joints.len(), 162);
    }

    #[test]
    fn belly_pan_cover_and_flat_pattern() {
        let cfg = FrameConfig { include_belly_pan: true, include_roll_cage: false, ..Default::default() };
        let d = build_frame(&cfg).unwrap();
        assert_eq!(d.tubes.len(), 101);
        let c = &d.covers["belly_pan"];
        assert_eq!(c.tube_ids.len(), 8);
        assert_eq!(c.side, "negative");
        assert!(polygon_signed_area(&c.polygon_in) > 0.0);
        let plate = d.flat_plates().into_iter().find(|p| p.id == "belly_pan").unwrap();
        assert_eq!(plate.thickness_in, 0.120);
        assert_eq!(plate.outer_polygon_in.len(), 8);
        assert!(plate.holes.len() >= 16);
        let max_x = plate.outer_polygon_in.iter().map(|p| p[0]).fold(0.0, f64::max);
        let max_y = plate.outer_polygon_in.iter().map(|p| p[1]).fold(0.0, f64::max);
        assert!((max_x - 81.75).abs() < 0.01, "{max_x}");
        assert!((max_y - 21.25).abs() < 0.01, "{max_y}");
        // Every hole is inside the outline with real edge distance.
        for h in &plate.holes {
            assert!(h.x_in > 0.4 && h.x_in < max_x - 0.4 && h.y_in > 0.4 && h.y_in < max_y - 0.4);
        }
    }

    #[test]
    fn overrides_reshape_the_frame() {
        let mut cfg = FrameConfig::default();
        cfg.overrides.cockpit_half_width = Some(12.0);
        cfg.overrides.beltline_height = Some(13.0);
        cfg.overrides.roll_cage_height = Some(41.0);
        cfg.overrides.dash_height = Some(21.0);
        let d = build_frame(&cfg).unwrap();
        assert_eq!(d.joint_pos("main_up_L_j0").unwrap(), [-10.5, 12.0, 13.0]);
        assert_eq!(d.joint_pos("cage_hoop_j1").unwrap()[2], 41.0);
        assert_eq!(d.joint_pos("dash_hoop_j1").unwrap(), [33.8, 10.5, 21.0]);
        assert_eq!(d.joint_pos("cage_main_flange_L").unwrap()[2], 16.0);
        assert_eq!(d.key_dimensions_in["cockpit_clear_inner_width"], 22.75);
        assert_eq!(d.tubes.len(), 113);
    }

    #[test]
    fn custom_tubes_add_remove_restore() {
        let mut cfg = FrameConfig::default();
        let patch: ConfigPatch = serde_json::from_value(serde_json::json!({
            "add_custom_tubes": [
                {"id": "bumper", "name": "Rear Bumper", "tier": "primary", "weldment": "Custom Accessory",
                 "points": [[-10.5, 10.0, 11.5], [-16.0, 8.0, 11.5], [-16.0, -8.0, 11.5], [-10.5, -10.0, 11.5]]},
                {"id": "light_bar", "points": [[20.0, 10.0, 11.5], [20.0, 16.0, 14.0]],
                 "flange_end": {"name": "Light Pod Flange", "bolt": "3/8"}}
            ],
            "remove_tube_ids": ["fw_diag", "pod_lo_L_s1"]
        }))
        .unwrap();
        cfg.apply_patch(&patch);
        let d = build_frame(&cfg).unwrap();
        // +3 bumper segments, +1 light bar, -1 fw_diag, -3 pod_lo_L run segments.
        assert_eq!(d.tubes.len(), 113);
        assert!(d.tubes.contains_key("bumper_s1") && d.tubes.contains_key("light_bar"));
        assert!(!d.tubes.contains_key("fw_diag") && !d.tubes.contains_key("pod_lo_L_s0"));
        assert_eq!(d.removed_tube_ids.len(), 4);
        let run = d.bent_runs.iter().find(|r| r.id == "bumper").unwrap();
        assert!(run.is_custom && run.bend_count() == 2 && run.od_in == 1.25);
        assert_eq!(d.weldment_names().last().unwrap(), "Custom Accessory");
        // Start of the light bar lands on the upper rail and is auto-coped with tabs.
        let j0 = &d.joints["light_bar_j0"];
        assert_eq!(j0.cope.as_ref().unwrap().host_tube_id, "main_up_L_s0");
        assert!(j0.tabs);
        assert_eq!(d.joints["light_bar_j1"].flange.as_ref().unwrap().bolt, "3/8");
        // Tubes that were coped onto the removed sidepod rail are reported.
        assert!(d.warnings.iter().any(|w| w.contains("pod_lo_L_s1")));
        assert!(d.joints["pod_tie_out_L"].cope.is_none());
        assert!(!d.joints.contains_key("fw_diag_lo"));

        // Restore.
        cfg.apply_patch(&ConfigPatch {
            restore_tube_ids: vec!["fw_diag".into(), "pod_lo_L_s1".into()],
            remove_tube_ids: vec!["bumper".into(), "light_bar".into()],
            ..Default::default()
        });
        let d2 = build_frame(&cfg).unwrap();
        assert_eq!(d2.tubes.len(), 113);
        assert!(d2.tubes.contains_key("fw_diag") && d2.warnings.is_empty());
        assert_eq!(cfg, FrameConfig::default());

        // Id collisions with stock tubes are rejected.
        let mut bad = FrameConfig::default();
        bad.overrides.custom_tubes.push(CustomTube {
            id: "fw_diag".into(),
            name: String::new(),
            points: vec![[0.0, 0.0, 5.0], [0.0, 5.0, 5.0]],
            tier: TubeTier::Secondary,
            weldment: "Custom Accessory".into(),
            flange_start: None,
            flange_end: None,
        });
        assert!(build_frame(&bad).is_err());
    }

    #[test]
    fn flange_overrides_apply() {
        let mut cfg = FrameConfig::default();
        cfg.overrides.flange_overrides = vec![
            FlangeOverride { joint_id: "steer_col_flange".into(), bolt: Some("3/8".into()), light: Some(true), ..Default::default() },
            FlangeOverride { joint_id: "seat_pad_top_r_L".into(), remove: true, ..Default::default() },
            FlangeOverride { joint_id: "nope".into(), ..Default::default() },
        ];
        let d = build_frame(&cfg).unwrap();
        let f = d.joints["steer_col_flange"].flange.as_ref().unwrap();
        assert_eq!((f.bolt.as_str(), f.thickness_in), ("3/8", 0.120));
        assert!(d.joints["seat_pad_top_r_L"].flange.is_none());
        assert_eq!(d.flange_instances().len(), 30);
        assert_eq!(d.warnings.len(), 1);
    }

    /// Cross-check against JSON produced by the reference Python generator
    /// (`COLDSTEEL_REF_DIR=/dir/with/ref_64_50.json cargo test`). Skipped when unset.
    #[test]
    fn matches_python_reference_when_available() {
        let Ok(dir) = std::env::var("COLDSTEEL_REF_DIR") else { return };
        let cases = [
            ("ref_64_50.json", FrameConfig::default()),
            ("ref_58_44.json", FrameConfig { wheelbase_length: 58.0, wheelbase_width: 44.0, material: "1020_dom".into(), ..Default::default() }),
            ("ref_72_58.json", FrameConfig { wheelbase_length: 72.0, wheelbase_width: 58.0, material: "a513".into(), ..Default::default() }),
            ("ref_nopods.json", FrameConfig { include_sidepods: false, ..Default::default() }),
            ("ref_nocage_pan.json", FrameConfig { include_roll_cage: false, include_belly_pan: true, ..Default::default() }),
        ];
        for (file, cfg) in cases {
            let text = std::fs::read_to_string(format!("{dir}/{file}")).unwrap();
            let reference: serde_json::Value = serde_json::from_str(&text).unwrap();
            let ours = crate::rfq::export_oshcut_json(&build_frame(&cfg).unwrap());
            assert_eq!(ours, reference, "mismatch against {file}");
        }
    }
}
