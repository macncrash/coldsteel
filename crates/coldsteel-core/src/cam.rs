//! Native `camlib` CAM: sheet nesting, plasma / laser / 3-axis mill toolpaths and
//! decode-verified G-code for ColdSteel flat plates (flanges, gussets, covers).
//!
//! Pipeline (`run_cam_job`):
//! 1. `FlatPlateSpec` (inches) -> exact `camlib::planar::PlanarRegion` (mm): CCW outer
//!    boundary, CW holes; circular holes are two `bulge = -1` semicircular arcs.
//! 2. `camlib::nesting::nest` packs every copy on the sheet; the layout comes back with
//!    camlib's independent `NestCheck` proof of part/part and part/sheet distances.
//! 3. A `camlib::stream::StreamManifest` is built: one `ThermalCut` (plasma / laser) or
//!    helical `Bore` + outside `Contour` operations (mill).
//! 4. `camlib::post_job::run` plans, posts, decodes every written block again and replays
//!    it on the stock. Its report decides `released`; nothing here writes motion words.
//! 5. The released program is parsed back into `ToolpathSeg`s for the 2D/3D viewers.
//!
//! Truthfulness contract: G-code only ever comes from `camlib::post_job::run`. When camlib
//! refuses or fails, `released == false`, `gcode == None`, and the exact camlib refusal /
//! error is in `findings` and `notes`. ColdSteel adds a comment header and, for the two
//! GRBL dialects only, comments out camlib's single `G43 H1` block AFTER camlib's decode
//! verification (camlib has no dialect option that omits it). Such a file is bannered
//! "POST-EDITED AFTER CAMLIB DECODE VERIFICATION", never "decode-verified", and is withheld
//! (`released == false`) unless exactly one such block was found.
//!
//! Z datum: G54 Z0 is the sheet's UNDERSIDE (the table), stated on the first comment line
//! of every program. Mill jobs stop `MILL_PROTECTIVE_SKIN_MM` above it unless
//! `CamJobConfig::cut_through_spoilboard` is set. Thermal jobs are fixed-height: a pierce
//! delay or a pierce height different from the cut height is an input error, not a
//! silently dropped setting.
//!
//! Controller dialects: camlib's Rust post is its *default post* driven by a declared
//! dialect (plus a native Haas NGC controller). ColdSteel declares one dialect per
//! `ControllerDialect`; where the default post cannot write a controller's native words
//! (camlib ships those as Python posts), the difference is listed in `CamJobResult::notes`.

use crate::plate::FlatPlateSpec;
use anyhow::{Context, anyhow, bail};
use camlib::nesting::{NestPart, NestRequest, NestResult};
use camlib::planar::{Boundary, Component, PlanarRegion};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::sync::atomic::AtomicBool;

/// Millimetres per inch (exact).
pub const MM_PER_IN: f64 = 25.4;

/// The safety warning attached to every result and prepended to every exported program.
/// It restates camlib's own warning (camlib README, "Safety").
pub const CAMLIB_SAFETY_WARNING: &str = "UNVERIFIED MACHINE PREVIEW - camlib safety warning: review and test ALL G-code \
thoroughly before running it on any machine. Simulate the posted file in independent verification software; check every \
work offset, tool length and tool number against your setup; dry-run above the part, then single-block the first run \
with rapid and feed overrides turned down and a hand on feed hold / E-stop. camlib checks the program against the model \
it is given (stock, tools, declared machine); it cannot know your real work offsets, tool lengths, clamps or tool-change \
position, and no post has been proven on a real machine. This program was released with the machine crash model \
UNCHECKED (accepted finding: unchecked_machine). A wrong program can destroy the machine, the tool, the fixture and the \
part, and can injure or kill. Use entirely at your own risk; MIT licensed, no warranty of any kind.";

/// JSON: `"plasma"`, `"laser"`, `"mill"` (the Rust variant names are accepted as aliases).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CamProcess {
    #[serde(alias = "Plasma", alias = "PLASMA")]
    Plasma,
    #[serde(alias = "Laser", alias = "LASER")]
    Laser,
    #[serde(alias = "Mill", alias = "MILL")]
    Mill,
}

/// JSON: `"grbl_laser"`, `"grbl_mill"`, `"linux_cnc_qt_plasma_c"`, `"linux_cnc_mill"`, `"haas_ngc"`,
/// `"centroid_plasma"`, `"centroid_mill"` (the Rust variant names are accepted as aliases).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ControllerDialect {
    #[serde(alias = "GrblLaser")]
    GrblLaser,
    #[serde(alias = "GrblMill")]
    GrblMill,
    #[serde(alias = "LinuxCncQtPlasmaC")]
    LinuxCncQtPlasmaC,
    #[serde(alias = "LinuxCncMill")]
    LinuxCncMill,
    #[serde(alias = "HaasNgc")]
    HaasNgc,
    #[serde(alias = "CentroidPlasma")]
    CentroidPlasma,
    #[serde(alias = "CentroidMill")]
    CentroidMill,
}

impl ControllerDialect {
    /// The processes this controller dialect can post.
    pub fn supports(self, process: CamProcess) -> bool {
        match self {
            Self::GrblLaser => process == CamProcess::Laser,
            Self::LinuxCncQtPlasmaC | Self::CentroidPlasma => process == CamProcess::Plasma,
            Self::GrblMill | Self::LinuxCncMill | Self::HaasNgc | Self::CentroidMill => {
                process == CamProcess::Mill
            }
        }
    }

    /// The default controller for a process.
    pub fn default_for(process: CamProcess) -> Self {
        match process {
            CamProcess::Laser => Self::GrblLaser,
            CamProcess::Plasma => Self::LinuxCncQtPlasmaC,
            CamProcess::Mill => Self::LinuxCncMill,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GrblLaser => "GRBL 1.1h laser mode",
            Self::GrblMill => "GRBL 1.1h 3-axis mill",
            Self::LinuxCncQtPlasmaC => "LinuxCNC QtPlasmaC plasma",
            Self::LinuxCncMill => "LinuxCNC 3-axis mill",
            Self::HaasNgc => "Haas NGC 3-axis mill",
            Self::CentroidPlasma => "Centroid CNC12 plasma",
            Self::CentroidMill => "Centroid CNC12 mill",
        }
    }

    fn is_grbl(self) -> bool {
        matches!(self, Self::GrblLaser | Self::GrblMill)
    }

    /// Whether a thermal job on this controller runs in fixed-height mode, with the
    /// controller (material table / fixed focus) owning pierce height and pierce delay.
    /// True for every thermal dialect ColdSteel declares: camlib's default post writes one
    /// Z and no pierce move for them.
    pub fn fixed_height_thermal(self) -> bool {
        matches!(self, Self::GrblLaser | Self::LinuxCncQtPlasmaC | Self::CentroidPlasma)
    }

    /// Whether the controller reads `( ... )` as a comment (otherwise `;`).
    fn parentheses_comments(self) -> bool {
        !matches!(self, Self::CentroidPlasma | Self::CentroidMill)
    }
}

fn d_process() -> CamProcess {
    CamProcess::Laser
}
fn d_controller() -> ControllerDialect {
    ControllerDialect::GrblLaser
}
fn d_sheet() -> f64 {
    48.0
}
fn d_kerf() -> f64 {
    0.3
}
fn d_spacing() -> f64 {
    8.0
}
fn d_margin() -> f64 {
    12.0
}
fn d_feed() -> f64 {
    1800.0
}
fn d_cut_height() -> f64 {
    1.5
}
fn d_group() -> String {
    "all".to_string()
}
fn d_true() -> bool {
    true
}

/// Most copies of one plate a job may ask for.
pub const MAX_PLATE_QUANTITY: u32 = 10_000;
/// Most copies of all selected plates together a job may ask for.
pub const MAX_TOTAL_COPIES: u64 = 20_000;
/// Mill: stock left above Z0 (the table / spoilboard surface) unless
/// `CamJobConfig::cut_through_spoilboard` is set, mm.
pub const MILL_PROTECTIVE_SKIN_MM: f64 = 0.15;
/// `pierce_height_mm` and `cut_height_mm` closer than this count as equal, mm.
pub const PIERCE_HEIGHT_TOLERANCE_MM: f64 = 1e-3;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "CamJobConfigWire")]
pub struct CamJobConfig {
    pub process: CamProcess,
    pub controller: ControllerDialect,
    pub sheet_width_in: f64,
    pub sheet_height_in: f64,
    /// Kerf width (plasma / laser) or end mill diameter (mill), mm.
    pub kerf_mm: f64,
    pub part_spacing_mm: f64,
    pub edge_margin_mm: f64,
    pub feed_mm_min: f64,
    /// Every thermal controller here runs in fixed-height mode and owns the pierce delay in
    /// its own material table: this must be 0 (the default) for plasma / laser, and a
    /// non-zero value is refused rather than silently dropped. Ignored for mill.
    pub pierce_delay_s: f64,
    pub cut_height_mm: f64,
    /// Must equal `cut_height_mm` for plasma / laser (fixed-height mode; the controller
    /// owns pierce height). When omitted from JSON it takes `cut_height_mm`. Ignored for mill.
    pub pierce_height_mm: f64,
    /// `"all"`, a `FlatPlateSpec::sheet_group`, or one plate id.
    pub sheet_group: String,
    /// Release the program although no machine crash model is declared (camlib finding
    /// `unchecked_machine`). The safety warning is prepended to the exported G-code.
    pub accept_unchecked_machine: bool,
    /// Mill only. `false` (default): the cutter stops [`MILL_PROTECTIVE_SKIN_MM`] above Z0
    /// (the sheet underside = table surface), leaving a thin skin that protects the table.
    /// `true`: cut to Z0, onto a sacrificial spoilboard the operator has confirmed.
    pub cut_through_spoilboard: bool,
}

/// The JSON shape of [`CamJobConfig`]: every field optional, `pierce_height_mm` defaulting
/// to the cut height it must equal.
#[derive(Deserialize)]
struct CamJobConfigWire {
    #[serde(default = "d_process")]
    process: CamProcess,
    #[serde(default = "d_controller")]
    controller: ControllerDialect,
    #[serde(default = "d_sheet")]
    sheet_width_in: f64,
    #[serde(default = "d_sheet")]
    sheet_height_in: f64,
    #[serde(default = "d_kerf")]
    kerf_mm: f64,
    #[serde(default = "d_spacing")]
    part_spacing_mm: f64,
    #[serde(default = "d_margin")]
    edge_margin_mm: f64,
    #[serde(default = "d_feed")]
    feed_mm_min: f64,
    #[serde(default)]
    pierce_delay_s: f64,
    #[serde(default = "d_cut_height")]
    cut_height_mm: f64,
    #[serde(default)]
    pierce_height_mm: Option<f64>,
    #[serde(default = "d_group")]
    sheet_group: String,
    #[serde(default = "d_true")]
    accept_unchecked_machine: bool,
    #[serde(default)]
    cut_through_spoilboard: bool,
}

impl From<CamJobConfigWire> for CamJobConfig {
    fn from(w: CamJobConfigWire) -> Self {
        Self {
            process: w.process,
            controller: w.controller,
            sheet_width_in: w.sheet_width_in,
            sheet_height_in: w.sheet_height_in,
            kerf_mm: w.kerf_mm,
            part_spacing_mm: w.part_spacing_mm,
            edge_margin_mm: w.edge_margin_mm,
            feed_mm_min: w.feed_mm_min,
            pierce_delay_s: w.pierce_delay_s,
            cut_height_mm: w.cut_height_mm,
            pierce_height_mm: w.pierce_height_mm.unwrap_or(w.cut_height_mm),
            sheet_group: w.sheet_group,
            accept_unchecked_machine: w.accept_unchecked_machine,
            cut_through_spoilboard: w.cut_through_spoilboard,
        }
    }
}

impl Default for CamJobConfig {
    fn default() -> Self {
        Self {
            process: d_process(),
            controller: d_controller(),
            sheet_width_in: d_sheet(),
            sheet_height_in: d_sheet(),
            kerf_mm: d_kerf(),
            part_spacing_mm: d_spacing(),
            edge_margin_mm: d_margin(),
            feed_mm_min: d_feed(),
            pierce_delay_s: 0.0,
            cut_height_mm: d_cut_height(),
            pierce_height_mm: d_cut_height(),
            sheet_group: d_group(),
            accept_unchecked_machine: true,
            cut_through_spoilboard: false,
        }
    }
}

impl CamJobConfig {
    /// Sensible starting values for a process on a controller: kerf 0.3 mm / 1800 mm/min
    /// (laser), 1.5 mm / 2500 mm/min (plasma), 6.35 mm end mill / 400 mm/min (mill).
    ///
    /// Every thermal controller is a fixed-height one, so the preset carries
    /// `pierce_delay_s = 0` and `pierce_height_mm = cut_height_mm`; mill leaves the
    /// protective skin (`cut_through_spoilboard = false`).
    pub fn preset(process: CamProcess, controller: ControllerDialect) -> Self {
        let (kerf_mm, feed_mm_min) = match process {
            CamProcess::Laser => (0.3, 1800.0),
            CamProcess::Plasma => (1.5, 2500.0),
            CamProcess::Mill => (6.35, 400.0),
        };
        let base = Self::default();
        Self {
            process,
            controller,
            kerf_mm,
            feed_mm_min,
            pierce_delay_s: 0.0,
            pierce_height_mm: base.cut_height_mm,
            ..base
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlacedPart2d {
    pub plate_id: String,
    pub name: String,
    pub copy_index: u32,
    /// Translation of the plate's local origin on the sheet (after rotation), mm.
    pub x_mm: f64,
    pub y_mm: f64,
    /// Counter-clockwise rotation about the plate's local origin, degrees.
    pub rotation_deg: f64,
    /// Outer polygon on the sheet, mm.
    pub outer_mm: Vec<[f64; 2]>,
    /// Circular holes on the sheet: `[cx, cy, radius]`, mm.
    pub holes_mm: Vec<[f64; 3]>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolpathSeg {
    pub from_mm: [f64; 3],
    pub to_mm: [f64; 3],
    /// `"rapid"`, `"cut"`, `"lead"`, `"pierce"` or `"plunge"`.
    pub kind: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CamJobResult {
    /// True only when camlib released a verified program.
    pub ok: bool,
    pub released: bool,
    pub process: CamProcess,
    pub controller: ControllerDialect,
    /// The released program: camlib's verified blocks under a comment header. For the GRBL
    /// dialects one block (`G43 H1`) is commented out AFTER camlib's decode verification; the
    /// header says so, and the file is withheld unless exactly one such block was found.
    pub gcode: Option<String>,
    /// Program blocks camlib posted (comment header not counted).
    pub lines: usize,
    /// Motions camlib decoded from the posted blocks and replayed on the stock.
    pub motions: u64,
    pub safety_warning: String,
    pub sheet_width_mm: f64,
    pub sheet_height_mm: f64,
    pub nest_utilization: f64,
    pub min_part_distance_mm: Option<f64>,
    pub placed_parts: Vec<PlacedPart2d>,
    pub unplaced_parts: Vec<String>,
    /// Parsed from the released program (mm, work coordinates).
    pub toolpath_segments: Vec<ToolpathSeg>,
    pub findings: Value,
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------------------
// Plate geometry (inches -> mm)
// ---------------------------------------------------------------------------------------

/// One plate in millimetres, local coordinates.
#[derive(Clone, Debug)]
struct PlateMm {
    id: String,
    name: String,
    quantity: u32,
    thickness_mm: f64,
    /// CCW, no repeated closing vertex.
    outer: Vec<[f64; 2]>,
    /// `[cx, cy, r]`.
    circles: Vec<[f64; 3]>,
    /// CW polygons.
    cutouts: Vec<Vec<[f64; 2]>>,
}

fn signed_area(poly: &[[f64; 2]]) -> f64 {
    let n = poly.len();
    (0..n)
        .map(|i| {
            let (a, b) = (poly[i], poly[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum::<f64>()
        / 2.0
}

/// The narrowest width of a polygon's convex hull (the smallest gap between two parallel
/// lines that enclose it), measured across every edge that lies on the hull. Exact for a
/// convex cutout such as the elliptical tube slots (their minor axis); an upper bound on
/// the passable width of a non-convex one. `None` when no edge lies on the hull.
fn polygon_min_width(poly: &[[f64; 2]]) -> Option<f64> {
    let n = poly.len();
    let mut best: Option<f64> = None;
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        let (ex, ey) = (b[0] - a[0], b[1] - a[1]);
        let len = ex.hypot(ey);
        if len < 1e-9 {
            continue;
        }
        let (mut lo, mut hi) = (0.0_f64, 0.0_f64);
        for p in poly {
            let d = ((p[0] - a[0]) * ey - (p[1] - a[1]) * ex) / len;
            lo = lo.min(d);
            hi = hi.max(d);
        }
        // A hull edge has every vertex on one side of it.
        if lo > -1e-7 || hi < 1e-7 {
            let width = hi - lo;
            best = Some(best.map_or(width, |w: f64| w.min(width)));
        }
    }
    best
}

/// Inches -> mm, without consecutive duplicates or a repeated closing vertex.
fn clean_polygon_mm(points_in: &[[f64; 2]], what: &str) -> anyhow::Result<Vec<[f64; 2]>> {
    let mut out: Vec<[f64; 2]> = Vec::with_capacity(points_in.len());
    for p in points_in {
        if !(p[0].is_finite() && p[1].is_finite()) {
            bail!("{what}: non-finite vertex");
        }
        let q = [p[0] * MM_PER_IN, p[1] * MM_PER_IN];
        if out
            .last()
            .is_none_or(|l| (l[0] - q[0]).hypot(l[1] - q[1]) > 1e-6)
        {
            out.push(q);
        }
    }
    while out.len() > 1 {
        let (f, l) = (out[0], out[out.len() - 1]);
        if (f[0] - l[0]).hypot(f[1] - l[1]) <= 1e-6 {
            out.pop();
        } else {
            break;
        }
    }
    if out.len() < 3 || signed_area(&out).abs() < 1e-6 {
        bail!("{what}: needs at least 3 distinct, non-collinear vertices");
    }
    Ok(out)
}

fn plate_to_mm(plate: &FlatPlateSpec) -> anyhow::Result<PlateMm> {
    let what = format!("plate {:?}", plate.id);
    let mut outer = clean_polygon_mm(&plate.outer_polygon_in, &format!("{what} outer polygon"))?;
    if signed_area(&outer) < 0.0 {
        outer.reverse();
    }
    let mut circles = Vec::with_capacity(plate.holes.len());
    for h in &plate.holes {
        if !(h.x_in.is_finite() && h.y_in.is_finite() && h.diameter_in.is_finite())
            || h.diameter_in <= 0.0
        {
            bail!("{what}: hole {:?} needs a finite position and a positive diameter", h.label);
        }
        circles.push([
            h.x_in * MM_PER_IN,
            h.y_in * MM_PER_IN,
            h.diameter_in * MM_PER_IN / 2.0,
        ]);
    }
    let mut cutouts = Vec::with_capacity(plate.inner_polygons_in.len());
    for (i, poly) in plate.inner_polygons_in.iter().enumerate() {
        let mut p = clean_polygon_mm(poly, &format!("{what} inner polygon {i}"))?;
        if signed_area(&p) > 0.0 {
            p.reverse();
        }
        cutouts.push(p);
    }
    if !(plate.thickness_in.is_finite() && plate.thickness_in > 0.0) {
        bail!("{what}: thickness_in must be positive");
    }
    Ok(PlateMm {
        id: plate.id.clone(),
        name: plate.name.clone(),
        quantity: plate.quantity,
        thickness_mm: plate.thickness_in * MM_PER_IN,
        outer,
        circles,
        cutouts,
    })
}

fn polygon_boundary(poly: &[[f64; 2]]) -> Boundary {
    Boundary {
        vertices: poly.iter().map(|p| [p[0], p[1], 0.0]).collect(),
    }
}

/// A clockwise circle: two semicircular arcs of bulge -1.
fn circle_hole_boundary(c: &[f64; 3]) -> Boundary {
    Boundary {
        vertices: vec![[c[0] + c[2], c[1], -1.0], [c[0] - c[2], c[1], -1.0]],
    }
}

fn region(name: &str, components: Vec<Component>) -> PlanarRegion {
    PlanarRegion {
        version: 1,
        units: "mm".into(),
        name: name.into(),
        boundary_error_mm: 0.0,
        components,
        source: Value::Null,
    }
}

/// The exact `PlanarRegion` of one plate: CCW outer, CW circular holes and cutouts.
fn plate_region(p: &PlateMm) -> PlanarRegion {
    let mut holes: Vec<Boundary> = p.circles.iter().map(circle_hole_boundary).collect();
    holes.extend(p.cutouts.iter().map(|c| polygon_boundary(c)));
    region(
        &p.id,
        vec![Component {
            outer: polygon_boundary(&p.outer),
            holes,
        }],
    )
}

/// Build the exact camlib region of one plate (public for DXF/preview reuse and tests).
pub fn plate_planar_region(plate: &FlatPlateSpec) -> anyhow::Result<PlanarRegion> {
    Ok(plate_region(&plate_to_mm(plate)?))
}

fn transform(p: [f64; 2], rotation_deg: f64, t: [f64; 2]) -> [f64; 2] {
    // Exact for the quarter turns the nest uses.
    let quarter = (rotation_deg / 90.0).round();
    let (s, c) = if (rotation_deg - quarter * 90.0).abs() < 1e-12 {
        match (quarter as i64).rem_euclid(4) {
            0 => (0.0, 1.0),
            1 => (1.0, 0.0),
            2 => (0.0, -1.0),
            _ => (-1.0, 0.0),
        }
    } else {
        rotation_deg.to_radians().sin_cos()
    };
    [c * p[0] - s * p[1] + t[0], s * p[0] + c * p[1] + t[1]]
}

// ---------------------------------------------------------------------------------------
// Process parameters
// ---------------------------------------------------------------------------------------

/// Thermal leads: (lead-in length, lead-in radius, lead-out length, lead-out radius), mm.
fn thermal_leads(process: CamProcess, kerf: f64) -> (f64, f64, f64, f64) {
    match process {
        CamProcess::Plasma => (2.0_f64.max(kerf), 3.0_f64.max(1.5 * kerf), 1.0, 2.0_f64.max(kerf)),
        _ => (1.5_f64.max(2.0 * kerf), 1.0_f64.max(2.0 * kerf), 0.5, 1.0_f64.max(2.0 * kerf)),
    }
}

const TOLERANCE_MM: f64 = 1e-5;
const BOUNDARY_TOLERANCE_MM: f64 = 0.01;
const MILL_SPINDLE_RPM: f64 = 6000.0;
const MILL_CLEARANCE_MM: f64 = 10.0;
/// Rapid descents stop this far above the sheet top; the plunge feed begins there.
const MILL_FEED_GAP_MM: f64 = 1.5;
/// Holding tabs on every outside profile, so a part is not cut free under the cutter.
const MILL_TABS_PER_PART: u32 = 4;
const MILL_TAB_WIDTH_MM: f64 = 6.0;
const TOOL_ID_BEAM: &str = "beam";
const TOOL_ID_MILL: &str = "endmill";

// ---------------------------------------------------------------------------------------
// Machine / dialect declarations for camlib's Rust post
// ---------------------------------------------------------------------------------------

/// LinuxCNC words: camlib's default dialect (`GCodeDialect()` / `_DEFAULT_COMMANDS`).
const LINUXCNC_COMMANDS: [(&str, &str); 41] = [
    ("rapid", "G0"),
    ("linear", "G1"),
    ("arc_cw", "G2"),
    ("arc_ccw", "G3"),
    ("units_mm", "G21"),
    ("units_inch", "G20"),
    ("absolute", "G90"),
    ("center_incremental", "G91.1"),
    ("plane_xy", "G17"),
    ("plane_xz", "G18"),
    ("plane_yz", "G19"),
    ("feed_per_minute", "G94"),
    ("rpm_mode", "G97"),
    ("radius_off", "G40"),
    ("radius_left", "G41"),
    ("radius_right", "G42"),
    ("length_off", "G49"),
    ("cycles_off", "G80"),
    ("frame_reset", "G92.1"),
    ("exact_stop", "G61.1"),
    ("length_on", "G43"),
    ("spindle_cw", "M3"),
    ("spindle_ccw", "M4"),
    ("spindle_off", "M5"),
    ("tool_change", "M6"),
    ("mist", "M7"),
    ("flood", "M8"),
    ("coolant_off", "M9"),
    ("stop", "M0"),
    ("optional_stop", "M1"),
    ("end", "M2"),
    ("dwell", "G4"),
    ("drill_cycle", "G81"),
    ("drill_dwell_cycle", "G82"),
    ("peck_cycle", "G83"),
    ("chip_break_cycle", "G73"),
    ("cycle_return_initial", "G98"),
    ("bore_cycle", "G85"),
    ("bore_dwell_cycle", "G89"),
    ("bore_stop_cycle", "G86"),
    ("tap_synchronized", "G33.1"),
];

const CANNED_CYCLES: [&str; 9] = [
    "drill_cycle",
    "drill_dwell_cycle",
    "peck_cycle",
    "chip_break_cycle",
    "cycle_return_initial",
    "bore_cycle",
    "bore_dwell_cycle",
    "bore_stop_cycle",
    "tap_synchronized",
];

/// The default commands with some removed and some replaced or added.
fn commands(remove: &[&str], set: &[(&str, &str)]) -> Value {
    let mut list: Vec<(String, String)> = LINUXCNC_COMMANDS
        .iter()
        .filter(|(e, _)| !remove.contains(e))
        .map(|(e, c)| (e.to_string(), c.to_string()))
        .collect();
    for (effect, code) in set {
        match list.iter_mut().find(|(e, _)| e == effect) {
            Some(entry) => entry.1 = code.to_string(),
            None => list.push((effect.to_string(), code.to_string())),
        }
    }
    Value::Array(
        list.into_iter()
            .map(|(effect, code)| json!({"effect": effect, "code": code}))
            .collect(),
    )
}

/// What ColdSteel needs to know about a declared machine besides its JSON.
struct MachineProfile {
    json: Value,
    /// Arcs kept as native G2/G3 blocks where exact words exist.
    native_arcs: bool,
    /// The codes that fire and stop the beam (thermal) for the toolpath parser.
    beam_on: &'static str,
    beam_off: &'static str,
    /// Rapids are written as `G1` at this feed (controllers whose G0 is not a line).
    traverse_feed: Option<f64>,
    /// Torch height control is declared (plasma THC on/off codes).
    height_control: bool,
    /// The dialect can write a dwell with the beam fired.
    beam_dwell: bool,
    /// How this declared dialect differs from the controller's native program format.
    caveats: Vec<String>,
}

fn identity_frame() -> Value {
    json!({"origin_mm": [0.0, 0.0, 0.0], "x": [1.0, 0.0, 0.0], "y": [0.0, 1.0, 0.0], "z": [0.0, 0.0, 1.0]})
}

fn base_dialect() -> Value {
    json!({
        "commands": commands(&[], &[]),
        "work_offsets": ["G54", "G55", "G56", "G57", "G58", "G59"],
        "axes": ["X", "Y", "Z"],
        "centers": ["I", "J", "K"],
        "tool_word": "T",
        "length_word": "H",
        "feed_word": "F",
        "speed_word": "S",
        "parentheses_comments": true,
        "tool_change": "m6",
        "length_activation": "explicit",
        "radius_tolerance_mm": 0.00127,
        "radius_relative_tolerance": 0.001,
        "fixed_modes": [],
        "tap_pitch_word": null,
        "compensation_word": "D",
        "compensation_with_move": false,
        "compensation_register": true,
        "dwell_word": "P",
        "dwell_resolution_s": 0.001,
        "dwell_max_s": 100000.0,
        "cycle_dwell_unit": "s",
        "peck_reentry_mm": 0.254,
        "chip_break_lift_mm": 0.254,
        "oriented_edge_deg": null,
        "beam_s_max": null,
        "beam_effect": "spindle_cw",
        "x_diameter": false,
        "thread_lead_word": "K",
        "height_control_word": null,
        "css_limit_word": null,
        "probing": null,
        "probe_fast_feed_mm_min": null,
        "probe_switching": false
    })
}

/// The declared machine for a controller: one preloaded tool (T1/H1) whose tip stands at
/// `start_mm` (work coordinates) when the program starts.
fn machine_profile(
    controller: ControllerDialect,
    tool_id: &str,
    gauge_length_mm: f64,
    start_mm: [f64; 3],
) -> MachineProfile {
    let mut dialect = base_dialect();
    let mut machine = json!({
        "name": format!("ColdSteel preview machine ({})", controller.label()),
        "tools": [{
            "tool": tool_id,
            "number": 1,
            "length_register": 1,
            "gauge_length_mm": gauge_length_mm,
            "position_after_mm": start_mm,
            "diameter_register": null
        }],
        "work_offset": 1,
        "frame": identity_frame(),
        "work_to_machine": identity_frame(),
        "tip_travel_mm": null,
        "output_units": "mm",
        "decimals": 3,
        "tolerance_mm": 0.01,
        "feed_tolerance_mm_min": 0.1,
        "traverse_feed_mm_min": null,
        "max_feed_mm_min": 20000.0,
        "max_spindle_rpm": 24000.0,
        "planes": ["xy"],
        "arcs": true,
        "helices": true,
        "max_sweep_rad": TAU,
        "max_tool_number": 99,
        "max_length_register": 99,
        "tool_changes": true,
        "flood": true,
        "mist": false,
        "revision": "coldsteel-1",
        "tool_change_position_mode": "preserve_tip",
        "tool_change_home_z_mm": null,
        "rapid_mm_min": 10000.0
    });
    let mut profile = MachineProfile {
        json: Value::Null,
        native_arcs: true,
        beam_on: "M3",
        beam_off: "M5",
        traverse_feed: None,
        height_control: false,
        beam_dwell: true,
        caveats: vec![],
    };
    let generic = "This is camlib's Rust default post driven by a ColdSteel-declared dialect";
    match controller {
        ControllerDialect::LinuxCncMill => {
            // camlib's default dialect is LinuxCNC's: nothing to change.
            dialect["commands"] = commands(&["mist"], &[]);
        }
        ControllerDialect::LinuxCncQtPlasmaC => {
            // camlib examples/qtplasmac_post.py `_dialect`, with exact path mode (G61) in
            // place of its `G64 P<blend>` (the default post cannot write the P word).
            let mut remove = vec!["center_incremental", "rpm_mode", "mist", "flood"];
            remove.extend(CANNED_CYCLES);
            dialect["commands"] = commands(
                &remove,
                &[
                    ("exact_stop", "G61"),
                    ("height_control_on", "M63"),
                    ("height_control_off", "M62"),
                ],
            );
            dialect["fixed_modes"] = json!(["center_incremental", "rpm_mode"]);
            dialect["beam_s_max"] = json!(1.0);
            dialect["height_control_word"] = json!("P2");
            machine["flood"] = json!(false);
            machine["tool_changes"] = json!(false);
            profile.height_control = true;
            profile.caveats = vec![
                format!("{generic}, not camlib's QtPlasmaC reference post (examples/qtplasmac_post.py, Python). Differences from the QtPlasmaC program format: the torch is selected as 'T1 M6' / 'G43 H1' (reference: 'T0 M6' / 'G43 H0'), fired with 'M3 S1' / 'M5' (reference: 'M3 $0 S1' / 'M5 $0'), the preamble has no 'M52 P1' (paused motion), and path mode is exact path 'G61' (reference: 'G64 P<blend>')."),
                "QtPlasmaC owns Z, probing, pierce height, pierce delay and cut height (material file): the program holds one Z and writes no pierce delay. Torch height control is switched with 'M62 P2' (off) / 'M63 P2' (on).".into(),
            ];
        }
        ControllerDialect::GrblLaser | ControllerDialect::GrblMill => {
            // camlib examples/grbl_post.py `_dialect` (GRBL 1.1h gcode.c subset): lines
            // only, no G97, no M6, no canned cycles, no cutter compensation, no M1/M7.
            let mut remove = vec![
                "rpm_mode",
                "tool_change",
                "optional_stop",
                "radius_left",
                "radius_right",
                "mist",
                "plane_xz",
                "plane_yz",
            ];
            remove.extend(CANNED_CYCLES);
            dialect["commands"] = commands(&remove, &[("exact_stop", "G61")]);
            dialect["fixed_modes"] = json!(["rpm_mode"]);
            dialect["tool_change"] = json!("direct_t");
            dialect["radius_tolerance_mm"] = json!(0.0);
            machine["arcs"] = json!(false);
            machine["helices"] = json!(false);
            machine["tool_changes"] = json!(false);
            machine["max_tool_number"] = json!(255);
            machine["max_length_register"] = json!(1);
            profile.native_arcs = false;
            profile.caveats = vec![
                format!("{generic}, not camlib's GRBL reference post (examples/grbl_post.py, Python), which also reproduces GRBL's binary32 / eight-digit arithmetic. Arcs are posted as checked line segments, as that reference does."),
                "GRBL has no tool-length registers: camlib's default post writes 'G43 H1' after 'T1', which GRBL 1.1h rejects (error 20), and camlib has no dialect option that omits the block (length_activation is 'explicit' = 'G43 H1' or 'tool_edge' = a bare 'H1'). ColdSteel therefore comments that one block out AFTER camlib's decode verification: this file is post-edited and is not byte-for-byte the program camlib replayed. Every other block is camlib's verified output. Motion words are tool-TIP positions in work coordinates, so the tool length must be part of the work offset: touch off the tip of the mounted tool, never the spindle nose. Simulate this exact file before running it.".into(),
            ];
            if controller == ControllerDialect::GrblLaser {
                // Laser mode ($32=1): M4 dynamic power, S scaled by $30 (default 1000).
                dialect["beam_effect"] = json!("spindle_ccw");
                dialect["beam_s_max"] = json!(1000.0);
                machine["flood"] = json!(false);
                profile.beam_on = "M4";
                profile.beam_dwell = false;
                profile.caveats.push(
                    "Laser mode ($32=1) with dynamic power 'M4 S<power>', S scaled to $30=1000. Under M4 the beam is off while the machine stands still, so camlib refuses a pierce dwell: none is written.".into(),
                );
            }
        }
        ControllerDialect::HaasNgc => {
            // camlib's native Haas NGC controller (src/gcode/haas.rs): this exact command
            // subset, traverses as fed lines (G0 doglegs), linear curve policy.
            dialect["commands"] = commands(
                &[
                    "rapid",
                    "center_incremental",
                    "plane_xz",
                    "plane_yz",
                    "rpm_mode",
                    "radius_left",
                    "radius_right",
                    "mist",
                    "peck_cycle",
                    "chip_break_cycle",
                    "bore_stop_cycle",
                    "tap_synchronized",
                ],
                &[("frame_reset", "G52"), ("exact_stop", "G61"), ("end", "M30")],
            );
            dialect["fixed_modes"] = json!(["center_incremental", "rpm_mode"]);
            dialect["radius_tolerance_mm"] = json!(0.0);
            dialect["peck_reentry_mm"] = Value::Null;
            dialect["chip_break_lift_mm"] = Value::Null;
            machine["controller"] = json!({
                "name": "haas_ngc",
                "coordinate_system": "fanuc",
                "h_t_agreement": true,
                "g92_shift_mm": [0.0, 0.0, 0.0],
                "rotation_scaling": false,
                "program_number": 1000,
                "optional_stop_enabled": false,
                "mirror_settings_xyz": [false, false, false],
                "curve_policy": "linear",
                "rigid_tapping": false,
                "cutter_compensation": false,
                "setting_22_mm": null,
                "setting_52_mm": null,
                "reference": "Haas NGC milling;96-8210 RevN December2020"
            });
            machine["traverse_feed_mm_min"] = json!(5000.0);
            machine["arcs"] = json!(false);
            machine["helices"] = json!(false);
            machine["max_tool_number"] = json!(200);
            machine["max_length_register"] = json!(200);
            profile.native_arcs = false;
            profile.traverse_feed = Some(5000.0);
            profile.caveats = vec![
                "camlib's native Haas NGC controller post (program O1000, Setting 33 FANUC, rotation/scaling option not used). Traverses are written as G1 at 5000 mm/min (a Haas G0 doglegs) and arcs as checked line segments (curve policy 'linear').".into(),
                "The program assumes the tool tip stays where it was over the 'T1 M6' block (declared tool_change_position_mode 'preserve_tip'): mount T1 before starting and position it at the stated start position.".into(),
            ];
        }
        ControllerDialect::CentroidMill | ControllerDialect::CentroidPlasma => {
            // camlib examples/centroid_post.py / centroid_plasma_post.py dialects (CNC12):
            // `;` comments, exact arc words, G61, M30. The local offset reset (G52) is
            // declared fixed because the default post cannot write 'G52 X0 Y0 Z0'.
            let plasma = controller == ControllerDialect::CentroidPlasma;
            let mut remove = vec![
                "center_incremental",
                "rpm_mode",
                "tap_synchronized",
                "bore_stop_cycle",
                "peck_cycle",
                "chip_break_cycle",
                "mist",
                "plane_xz",
                "plane_yz",
            ];
            let mut set = vec![("frame_reset", "G52"), ("exact_stop", "G61"), ("end", "M30")];
            if plasma {
                remove.extend(["flood", "dwell", "tool_change"]);
                remove.extend(CANNED_CYCLES);
                set.extend([("spindle_cw", "M61"), ("spindle_off", "M62"), ("spindle_ccw", "M4")]);
            } else {
                remove.push("rapid");
            }
            dialect["commands"] = commands(&remove, &set);
            dialect["parentheses_comments"] = json!(false);
            dialect["radius_tolerance_mm"] = json!(0.0);
            dialect["fixed_modes"] = json!(["center_incremental", "rpm_mode", "frame_reset"]);
            dialect["peck_reentry_mm"] = Value::Null;
            dialect["chip_break_lift_mm"] = Value::Null;
            dialect["dwell_resolution_s"] = json!(0.01);
            dialect["dwell_max_s"] = json!(327.67);
            if plasma {
                dialect["beam_s_max"] = json!(1.0);
                dialect["tool_change"] = json!("direct_t");
                machine["flood"] = json!(false);
                machine["tool_changes"] = json!(false);
                profile.beam_on = "M61";
                profile.beam_off = "M62";
                profile.beam_dwell = false;
                profile.caveats = vec![
                    format!("{generic}, not camlib's CNC12 plasma reference post (examples/centroid_plasma_post.py, Python). Differences from the CNC12 plasma program format: the torch is selected with 'T1' / 'G43 H1' (reference: 'M65' loads the material profile; make sure H1 holds a zero length offset), the torch-on block is 'M61 S1' (reference: 'M61' alone) and no 'G52 X0 Y0 Z0' is written (cancel any local offset before running)."),
                    "CNC12's material profile (M61) owns touch-off, pierce height, pierce delay, cut height and THC: the program carries XY geometry at one Z, no pierce delay and no height-control codes. Torch off is 'M62'.".into(),
                ];
            } else {
                machine["traverse_feed_mm_min"] = json!(5000.0);
                profile.traverse_feed = Some(5000.0);
                profile.caveats = vec![
                    format!("{generic}, following camlib's CNC12 mill reference dialect (examples/centroid_post.py). Traverses are written as G1 at 5000 mm/min (CNC12 G0 is not guaranteed to be a straight line) and no 'G52 X0 Y0 Z0' is written (cancel any local offset before running)."),
                    "The program assumes the tool tip stays where it was over the 'T1' / 'M6' blocks (declared tool_change_position_mode 'preserve_tip'): mount T1 before starting and position it at the stated start position.".into(),
                ];
            }
        }
    }
    machine["dialect"] = dialect;
    profile.json = machine;
    profile
}

// ---------------------------------------------------------------------------------------
// Tools, stock, manifest
// ---------------------------------------------------------------------------------------

/// A beam tool as `camlib.Torch` / `camlib.LaserHead` build it: the kerf is its diameter.
fn beam_tool(process: CamProcess, kerf: f64) -> (Value, f64) {
    let (nozzle_d, nozzle_len, body_d, body_len) = match process {
        CamProcess::Plasma => (6.0_f64.max(2.0 * kerf), 20.0, 30.0_f64.max(2.0 * kerf), 150.0),
        _ => (3.0_f64.max(2.0 * kerf), 15.0, 25.0_f64.max(2.0 * kerf), 80.0),
    };
    let stickout = nozzle_len * 0.75;
    let gauge = stickout + body_len;
    let tool = json!({
        "id": TOOL_ID_BEAM,
        "cutter": {
            "id": "nozzle", "name": "nozzle", "shape": {"kind": "beam"},
            "diameter_mm": kerf, "cutting_length_mm": nozzle_len / 2.0,
            "overall_length_mm": nozzle_len, "shank_diameter_mm": nozzle_d,
            "flutes": 1, "center_cutting": true, "material": "", "neck": null
        },
        "stickout_mm": stickout,
        "gauge_length_mm": gauge,
        "holders": [{"z_min_mm": stickout, "z_max_mm": gauge,
                     "radius_min_mm": body_d / 2.0, "radius_max_mm": body_d / 2.0}]
    });
    (tool, gauge)
}

/// A flat end mill long enough to cut through the sheet.
fn end_mill_tool(diameter: f64, thickness: f64) -> (Value, f64) {
    let flute = (3.0 * diameter).max(thickness + 6.0);
    let stickout = flute + 8.0;
    let gauge = stickout + 40.0;
    let holder_r = (diameter / 2.0).max(10.0);
    let tool = json!({
        "id": TOOL_ID_MILL,
        "cutter": {
            "id": "flat-end-mill", "name": format!("{diameter} mm flat end mill"),
            "shape": {"kind": "flat"}, "diameter_mm": diameter, "cutting_length_mm": flute,
            "overall_length_mm": stickout + 20.0, "shank_diameter_mm": diameter,
            "flutes": 4, "center_cutting": true, "material": "carbide", "neck": null
        },
        "stickout_mm": stickout,
        "gauge_length_mm": gauge,
        "holders": [{"z_min_mm": stickout, "z_max_mm": gauge,
                     "radius_min_mm": holder_r, "radius_max_mm": holder_r}]
    });
    (tool, gauge)
}

/// The sheet as a height-field stock: Z0 is the sheet's underside (the table), its top
/// is the thickness. The cell size keeps the grid near four million cells.
fn stock_spec(width_mm: f64, height_mm: f64, thickness_mm: f64) -> Value {
    const TARGET_CELLS: f64 = 4.0e6;
    let raw = (width_mm * height_mm / TARGET_CELLS).sqrt();
    let cell = ((raw / 0.05).ceil() * 0.05).max(0.25);
    json!({
        "version": 1, "units": "mm",
        "min_mm": [0.0, 0.0, 0.0],
        "max_mm": [width_mm, height_mm, thickness_mm],
        "cell_size_mm": cell,
        "max_cells": 16_000_000u64
    })
}

fn sweep_options() -> Value {
    json!({
        "tolerance_mm": TOLERANCE_MM, "chord_error_mm": 0.002, "max_tip_step_mm": 0.1,
        "max_segments": 100000, "max_scratch_cells": 4294967295u64,
        "max_changed_cells": 4294967295u64, "max_cell_visits": 100000000u64
    })
}

// ---------------------------------------------------------------------------------------
// Nesting
// ---------------------------------------------------------------------------------------

struct NestSetup {
    request: NestRequest,
    lead: (f64, f64, f64, f64),
}

fn nest_request(
    cfg: &CamJobConfig,
    sheet_mm: [f64; 2],
    plates: &[PlateMm],
) -> anyhow::Result<NestSetup> {
    let thermal = cfg.process != CamProcess::Mill;
    let lead = if thermal {
        thermal_leads(cfg.process, cfg.kerf_mm)
    } else {
        // A mill profile has no pierce and no lead: everything cut for a part lies
        // within one cutter diameter of it (the nest's "kerf").
        (0.0, 0.0, 0.0, 0.0)
    };
    let parts: Vec<NestPart> = plates
        .iter()
        .map(|p| NestPart {
            region: plate_region(p),
            quantity: p.quantity,
            rotations_deg: vec![0.0, 90.0],
            mirror: false,
            priority: 0,
            fill: false,
            kit: None,
            marks: vec![],
            no_lead: vec![],
        })
        .collect();
    let sheet = region(
        "sheet",
        vec![Component {
            outer: polygon_boundary(&[
                [0.0, 0.0],
                [sheet_mm[0], 0.0],
                [sheet_mm[0], sheet_mm[1]],
                [0.0, sheet_mm[1]],
            ]),
            holes: vec![],
        }],
    );
    let mut value = json!({
        "sheet": sheet,
        "parts": parts,
        "kerf_mm": cfg.kerf_mm,
        "lead_in": {"length_mm": lead.0, "radius_mm": lead.1},
        "lead_out": {"length_mm": lead.2, "radius_mm": lead.3},
        "part_spacing_mm": cfg.part_spacing_mm,
        "edge_margin_mm": cfg.edge_margin_mm,
        "resolution_mm": 1.0,
        "part_in_part": false,
        "allow_unplaced": true,
        "boundary_tolerance_mm": BOUNDARY_TOLERANCE_MM,
        "tolerance_mm": TOLERANCE_MM
    });
    if !thermal {
        value["pierce_clearance_mm"] = json!(0.0);
    }
    let request: NestRequest =
        serde_json::from_value(value).context("building the camlib nest request")?;
    Ok(NestSetup { request, lead })
}

// ---------------------------------------------------------------------------------------
// G-code -> toolpath segments
// ---------------------------------------------------------------------------------------

struct ParseContext<'a> {
    start_mm: [f64; 3],
    thermal: bool,
    beam_on: &'a str,
    beam_off: &'a str,
    /// Path length of a thermal lead-in / lead-out (straight part + arc).
    lead_in_len: f64,
    lead_out_len: f64,
    /// Mill: the stock top; fed moves wholly above it are traverses.
    top_z: f64,
    traverse_feed: Option<f64>,
}

/// The words of one block outside comments: `(letter, value)`.
fn block_words(line: &str) -> Vec<(char, f64)> {
    let mut body = String::with_capacity(line.len());
    let mut depth = 0usize;
    for ch in line.chars() {
        match ch {
            ';' if depth == 0 => break,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => body.push(ch.to_ascii_uppercase()),
            _ => {}
        }
    }
    let chars: Vec<char> = body.chars().collect();
    let mut words = vec![];
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if !c.is_ascii_alphabetic() {
            continue;
        }
        let begin = i;
        while i < chars.len() && (chars[i].is_ascii_digit() || matches!(chars[i], '.' | '-' | '+')) {
            i += 1;
        }
        if let Ok(v) = chars[begin..i].iter().collect::<String>().parse::<f64>() {
            words.push((c, v));
        }
    }
    words
}

fn code_is(words: &[(char, f64)], code: &str) -> bool {
    let mut chars = code.chars();
    let (Some(letter), Ok(number)) = (chars.next(), code[1..].parse::<f64>()) else {
        return false;
    };
    words
        .iter()
        .any(|(l, v)| *l == letter && (*v - number).abs() < 1e-9)
}

/// Parse a posted program into straight toolpath segments (arcs and helices sampled).
fn parse_toolpath(gcode: &str, ctx: &ParseContext<'_>) -> Vec<ToolpathSeg> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Rapid,
        Line,
        Cw,
        Ccw,
    }
    let mut segs: Vec<ToolpathSeg> = vec![];
    let mut pos = ctx.start_mm;
    let mut mode: Option<Mode> = None;
    let mut feed: Option<f64> = None;
    let mut beam = false;
    // Thermal: index of the first segment cut since the beam fired.
    let mut burn_start: Option<usize> = None;

    // A burn is lead-in, a closed loop, lead-out: the loop starts and ends at one point,
    // so the moves before its first visit and after its last are the leads.
    let relabel_leads = |segs: &mut Vec<ToolpathSeg>, from: usize, ctx: &ParseContext<'_>| {
        let cut: Vec<usize> = (from..segs.len()).filter(|&i| segs[i].kind == "cut").collect();
        if cut.is_empty() {
            return;
        }
        let key = |p: &[f64; 3]| ((p[0] * 1e3).round() as i64, (p[1] * 1e3).round() as i64);
        let mut vertices = vec![segs[cut[0]].from_mm];
        vertices.extend(cut.iter().map(|&i| segs[i].to_mm));
        let last: std::collections::HashMap<(i64, i64), usize> =
            vertices.iter().enumerate().map(|(i, v)| (key(v), i)).collect();
        if let Some((i, j)) = vertices
            .iter()
            .enumerate()
            .find_map(|(i, v)| last.get(&key(v)).filter(|&&j| j > i).map(|&j| (i, j)))
        {
            for (k, &s) in cut.iter().enumerate() {
                if k < i || k >= j {
                    segs[s].kind = "lead".into();
                }
            }
            return;
        }
        // No closed loop found: label by the planned lead lengths.
        let len = |s: &ToolpathSeg| (s.to_mm[0] - s.from_mm[0]).hypot(s.to_mm[1] - s.from_mm[1]);
        let total: f64 = cut.iter().map(|&i| len(&segs[i])).sum();
        if total <= ctx.lead_in_len + ctx.lead_out_len + 1e-6 {
            return;
        }
        let mut run = 0.0;
        for &i in &cut {
            let l = len(&segs[i]);
            if run + l <= ctx.lead_in_len + 1e-3 {
                segs[i].kind = "lead".into();
            }
            run += l;
        }
        let mut run = 0.0;
        for &i in cut.iter().rev() {
            let l = len(&segs[i]);
            if run + l <= ctx.lead_out_len + 1e-3 {
                segs[i].kind = "lead".into();
            }
            run += l;
        }
    };

    for line in gcode.lines() {
        let words = block_words(line);
        if words.is_empty() {
            continue;
        }
        // Beam state (thermal).
        if ctx.thermal {
            if code_is(&words, ctx.beam_on) {
                beam = true;
                burn_start = Some(segs.len() + 1);
                segs.push(ToolpathSeg {
                    from_mm: pos,
                    to_mm: pos,
                    kind: "pierce".into(),
                });
            } else if code_is(&words, ctx.beam_off) && beam {
                beam = false;
                if let Some(from) = burn_start.take() {
                    relabel_leads(&mut segs, from, ctx);
                }
            }
        }
        // A dwell block (G4 P) carries no motion and does not change the motion mode.
        if code_is(&words, "G4") {
            continue;
        }
        for (l, v) in &words {
            match *l {
                'G' if *v == 0.0 => mode = Some(Mode::Rapid),
                'G' if *v == 1.0 => mode = Some(Mode::Line),
                'G' if *v == 2.0 => mode = Some(Mode::Cw),
                'G' if *v == 3.0 => mode = Some(Mode::Ccw),
                'F' => feed = Some(*v),
                _ => {}
            }
        }
        let get = |letter: char| words.iter().find(|(l, _)| *l == letter).map(|(_, v)| *v);
        let (x, y, z) = (get('X'), get('Y'), get('Z'));
        if x.is_none() && y.is_none() && z.is_none() {
            continue;
        }
        // A block with a G code other than motion (G43 H, G52 X..., G53, G92) moves nothing.
        if words.iter().any(|(l, v)| {
            *l == 'G' && ![0.0, 1.0, 2.0, 3.0, 17.0, 90.0, 94.0, 21.0].contains(v)
        }) {
            continue;
        }
        let Some(mode) = mode else { continue };
        let end = [x.unwrap_or(pos[0]), y.unwrap_or(pos[1]), z.unwrap_or(pos[2])];
        let dz = end[2] - pos[2];
        // A straight move along Z alone (a full-turn helix also ends over its start).
        let vertical = matches!(mode, Mode::Rapid | Mode::Line)
            && (end[0] - pos[0]).hypot(end[1] - pos[1]) < 1e-9;
        let kind: &str = if mode == Mode::Rapid {
            "rapid"
        } else if ctx.thermal {
            if beam {
                "cut"
            } else if vertical && dz < 0.0 {
                "plunge"
            } else {
                "rapid"
            }
        } else {
            let traverse = ctx
                .traverse_feed
                .is_some_and(|t| feed.is_some_and(|f| (f - t).abs() < 1e-6));
            let above = pos[2].min(end[2]) >= ctx.top_z - 1e-6;
            if traverse && above {
                "rapid"
            } else if vertical && dz < 0.0 {
                "plunge"
            } else if above || (vertical && dz > 0.0) {
                "rapid"
            } else {
                "cut"
            }
        };
        match mode {
            Mode::Rapid | Mode::Line => segs.push(ToolpathSeg {
                from_mm: pos,
                to_mm: end,
                kind: kind.into(),
            }),
            Mode::Cw | Mode::Ccw => {
                let center = [
                    pos[0] + get('I').unwrap_or(0.0),
                    pos[1] + get('J').unwrap_or(0.0),
                ];
                let radius = (pos[0] - center[0]).hypot(pos[1] - center[1]);
                let a0 = (pos[1] - center[1]).atan2(pos[0] - center[0]);
                let a1 = (end[1] - center[1]).atan2(end[0] - center[0]);
                let mut sweep = a1 - a0;
                if mode == Mode::Ccw {
                    if sweep <= 1e-12 {
                        sweep += TAU;
                    }
                } else if sweep >= -1e-12 {
                    sweep -= TAU;
                }
                // Chord error about 0.02 mm, 4..=180 pieces a turn.
                let step = if radius > 0.02 {
                    2.0 * (1.0 - 0.02 / radius).clamp(-1.0, 1.0).acos()
                } else {
                    FRAC_PI_2
                };
                let n = ((sweep.abs() / step.max(TAU / 180.0)).ceil() as usize).clamp(
                    ((sweep.abs() / FRAC_PI_2).ceil() as usize).max(1),
                    180,
                );
                let mut from = pos;
                for k in 1..=n {
                    let t = k as f64 / n as f64;
                    let to = if k == n {
                        end
                    } else {
                        let a = a0 + sweep * t;
                        [
                            center[0] + radius * a.cos(),
                            center[1] + radius * a.sin(),
                            pos[2] + dz * t,
                        ]
                    };
                    segs.push(ToolpathSeg {
                        from_mm: from,
                        to_mm: to,
                        kind: kind.into(),
                    });
                    from = to;
                }
            }
        }
        pos = end;
    }
    if let Some(from) = burn_start {
        relabel_leads(&mut segs, from, ctx);
    }
    segs
}

// ---------------------------------------------------------------------------------------
// Export header
// ---------------------------------------------------------------------------------------

/// One comment line in the controller's comment syntax, ASCII, at most 76 characters.
fn comment_line(text: &str, parentheses: bool) -> String {
    let clean: String = text
        .chars()
        .map(|c| match c {
            '(' => '[',
            ')' => ']',
            ';' => ',',
            c if c.is_ascii() && !c.is_ascii_control() => c,
            _ => '?',
        })
        .collect();
    if parentheses {
        format!("({clean})")
    } else {
        format!("; {clean}")
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![];
    let mut current = String::new();
    for word in text.split_whitespace() {
        if !current.is_empty() && current.len() + 1 + word.len() > width {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// What a program line has to do with tool-length compensation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LengthBlock {
    /// No length word.
    None,
    /// Exactly `G43 H1`, optionally with an `N` line number and/or a trailing comment.
    Activation,
    /// Any other block touching length compensation (`G43` with other words, another H
    /// register, `G43.x`): nothing ColdSteel knows how to remove safely. (`G49`, cancel, is
    /// a GRBL word and is left alone.)
    Other,
}

fn classify_length_block(line: &str) -> LengthBlock {
    let words: Vec<(char, f64)> = block_words(line).into_iter().filter(|(l, _)| *l != 'N').collect();
    let is_g = |v: f64, code: f64| (v - code).abs() < 1e-9;
    let g43 = words.iter().any(|(l, v)| *l == 'G' && is_g(*v, 43.0));
    let related = words
        .iter()
        .any(|(l, v)| *l == 'H' || (*l == 'G' && v.floor() == 43.0));
    if !related {
        return LengthBlock::None;
    }
    let pure = words.len() == 2
        && g43
        && words.iter().any(|(l, v)| *l == 'H' && is_g(*v, 1.0));
    if pure { LengthBlock::Activation } else { LengthBlock::Other }
}

/// The comment that replaces GRBL's one `G43 H1` block.
const GRBL_G43_REPLACEMENT: &str = "G43 H1 omitted for GRBL: tool length is in the work offset";

/// camlib's program under a comment header (setup datum first, then the title, the safety
/// warning and the dialect caveats). Only comments are added, with one exception: for GRBL
/// the single `G43 H1` block is commented out (GRBL 1.1h rejects it and camlib cannot post
/// without it). That edit happens after camlib's decode verification, so the caller must
/// banner the file as post-edited, and this function REFUSES (`Err`) unless it found exactly
/// one such block and no other length-compensation block: a mismatch is never released.
fn export_program(
    program: &str,
    controller: ControllerDialect,
    header: &[String],
    notes: &mut Vec<String>,
) -> Result<String, String> {
    let paren = controller.parentheses_comments();
    let mut banner: Vec<String> = vec![];
    for text in header {
        for piece in wrap(text, 70) {
            banner.push(comment_line(&piece, paren));
        }
    }
    let mut body: Vec<String> = program.lines().map(str::to_string).collect();
    if controller.is_grbl() {
        let mut replaced = 0usize;
        let mut other: Vec<String> = vec![];
        for line in &mut body {
            match classify_length_block(line) {
                LengthBlock::None => {}
                LengthBlock::Activation => {
                    *line = comment_line(GRBL_G43_REPLACEMENT, true);
                    replaced += 1;
                }
                LengthBlock::Other => other.push(line.clone()),
            }
        }
        if replaced != 1 || !other.is_empty() {
            return Err(format!(
                "GRBL export refused: expected exactly one 'G43 H1' tool-length block to comment out and no other length-compensation block, but found {replaced} 'G43 H1' block(s) and {} other length block(s){}. GRBL 1.1h rejects these words and ColdSteel will not guess which to remove, so no program is released.",
                other.len(),
                if other.is_empty() { String::new() } else { format!(" ({})", other.join(" | ")) },
            ));
        }
        if let Some(long) = body.iter().find(|l| !l.starts_with('(') && l.len() > 79) {
            notes.push(format!(
                "GRBL export: a block is longer than GRBL's 79 characters: {long:?}"
            ));
        }
    }
    // Haas programs are framed by '%' and start with their O number: comments follow it.
    let at = if controller == ControllerDialect::HaasNgc {
        body.iter()
            .position(|l| l.starts_with('O'))
            .map_or(0, |i| i + 1)
    } else {
        0
    };
    let mut out = String::with_capacity(program.len() + banner.iter().map(|l| l.len() + 1).sum::<usize>());
    for line in body[..at].iter().chain(&banner).chain(&body[at..]) {
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// The first header line of every program: the Z datum and the touch-off rule.
fn setup_datum_line() -> String {
    "SETUP: G54 Z0 = SHEET UNDERSIDE (TABLE SURFACE, NOT TOP OF SHEET); TOUCH OFF MOUNTED TOOL TIP (NOT SPINDLE NOSE)".to_string()
}

/// The mill floor line of the header.
fn mill_floor_line(cut_through: bool, floor_mm: f64) -> String {
    if cut_through {
        "SPOILBOARD CUT-THROUGH ENABLED (Z0): Z0 = SHEET UNDERSIDE (TABLE); MILL FLOOR = Z0, THE CUTTER REACHES THE TABLE SURFACE - A SACRIFICIAL SPOILBOARD IS REQUIRED (cut_through_spoilboard=true)".to_string()
    } else {
        format!(
            "Z0 = SHEET UNDERSIDE (TABLE); MILL FLOOR = +{floor_mm:.2}mm PROTECTIVE SKIN (set cut_through_spoilboard=true to cut to Z0)"
        )
    }
}

/// The title line: what camlib verified, and whether the file was edited afterwards.
fn program_title(process: CamProcess, controller: ControllerDialect) -> String {
    let what = match process {
        CamProcess::Plasma => "plasma",
        CamProcess::Laser => "laser",
        CamProcess::Mill => "3-axis mill",
    };
    if controller.is_grbl() {
        format!(
            "ColdSteel {what} program for {} - POST-EDITED AFTER CAMLIB DECODE VERIFICATION (G43 H1 commented out for GRBL 1.1h compatibility) - SIMULATE THIS EXACT FILE BEFORE RUNNING",
            controller.label()
        )
    } else {
        format!(
            "ColdSteel {what} program for {} - posted and decode-verified by camlib (program blocks unmodified, only this comment header was added)",
            controller.label()
        )
    }
}

// ---------------------------------------------------------------------------------------
// The job
// ---------------------------------------------------------------------------------------

fn validate_config(cfg: &CamJobConfig) -> anyhow::Result<()> {
    let positive = |name: &str, v: f64, max: f64| -> anyhow::Result<()> {
        if !(v.is_finite() && v > 0.0 && v <= max) {
            bail!("{name} must be a positive number up to {max} (got {v})");
        }
        Ok(())
    };
    positive("sheet_width_in", cfg.sheet_width_in, 1000.0)?;
    positive("sheet_height_in", cfg.sheet_height_in, 1000.0)?;
    positive("kerf_mm", cfg.kerf_mm, 50.0)?;
    positive("feed_mm_min", cfg.feed_mm_min, 20000.0)?;
    for (name, v) in [
        ("part_spacing_mm", cfg.part_spacing_mm),
        ("edge_margin_mm", cfg.edge_margin_mm),
        ("pierce_delay_s", cfg.pierce_delay_s),
    ] {
        if !(v.is_finite() && (0.0..=1000.0).contains(&v)) {
            bail!("{name} must be a finite, nonnegative number (got {v})");
        }
    }
    if cfg.process != CamProcess::Mill {
        positive("cut_height_mm", cfg.cut_height_mm, 100.0)?;
        positive("pierce_height_mm", cfg.pierce_height_mm, 100.0)?;
    }
    if !cfg.controller.supports(cfg.process) {
        bail!(
            "controller {:?} ({}) cannot post process {:?}; use {:?} or another {:?} controller",
            cfg.controller,
            cfg.controller.label(),
            cfg.process,
            ControllerDialect::default_for(cfg.process),
            cfg.process,
        );
    }
    // Pierce settings are posted or refused, never accepted and dropped.
    if cfg.process != CamProcess::Mill && cfg.controller.fixed_height_thermal() {
        let delay = cfg.pierce_delay_s > 0.0;
        let height = (cfg.pierce_height_mm - cfg.cut_height_mm).abs() > PIERCE_HEIGHT_TOLERANCE_MM;
        if delay || height {
            bail!(
                "{} runs in fixed-height mode and owns pierce height and pierce delay in its own material table / laser settings: the posted program holds one Z ({} mm above the sheet top) and writes no pierce move and no pierce dwell. This job asked for pierce_delay_s = {} and pierce_height_mm = {}, which would be silently discarded. Set pierce_delay_s = 0 and pierce_height_mm = cut_height_mm ({}) to confirm, and enter the pierce delay / pierce height on the controller.",
                cfg.controller.label(),
                cfg.cut_height_mm,
                cfg.pierce_delay_s,
                cfg.pierce_height_mm,
                cfg.cut_height_mm,
            );
        }
    }
    Ok(())
}

/// The plates the job cuts: those of `cfg.sheet_group` (a sheet group or a plate id),
/// of one thickness. Returns (selected, set-aside descriptions, notes).
fn select_plates(
    plates: &[FlatPlateSpec],
    cfg: &CamJobConfig,
) -> anyhow::Result<(Vec<PlateMm>, Vec<String>, Vec<String>)> {
    if plates.is_empty() {
        bail!("no flat plates to cut: the design has no flanges, gussets or covers");
    }
    let group = cfg.sheet_group.trim();
    let all = group.is_empty() || group.eq_ignore_ascii_case("all");
    let chosen: Vec<&FlatPlateSpec> = plates
        .iter()
        .filter(|p| all || p.sheet_group == group || p.id == group)
        .collect();
    if chosen.is_empty() {
        let mut groups: Vec<&str> = plates.iter().map(|p| p.sheet_group.as_str()).collect();
        groups.sort_unstable();
        groups.dedup();
        bail!(
            "sheet_group {group:?} matches no plate: use \"all\", a plate id, or one of {groups:?}"
        );
    }
    // Cap the copies before any geometry is converted or nested.
    if let Some(p) = chosen.iter().find(|p| p.quantity > MAX_PLATE_QUANTITY) {
        bail!(
            "plate {:?} asks for {} copies; at most {MAX_PLATE_QUANTITY} copies of one plate can be nested in a job",
            p.id,
            p.quantity
        );
    }
    let total: u64 = chosen.iter().map(|p| u64::from(p.quantity)).sum();
    if total > MAX_TOTAL_COPIES {
        bail!(
            "the selected plates ask for {total} copies in total; at most {MAX_TOTAL_COPIES} copies can be nested in a job (split it by sheet_group or plate id)"
        );
    }
    let mut notes = vec![];
    let mut set_aside = vec![];
    let mut converted = vec![];
    for p in chosen {
        if p.quantity == 0 {
            notes.push(format!("plate {:?} has quantity 0 and is skipped", p.id));
            continue;
        }
        converted.push(plate_to_mm(p)?);
    }
    if converted.is_empty() {
        bail!("every selected plate has quantity 0: nothing to cut");
    }
    // One sheet has one thickness: keep the thickness with the most copies.
    let mut tally: Vec<(f64, u32)> = vec![];
    for p in &converted {
        match tally
            .iter_mut()
            .find(|(t, _)| (t - p.thickness_mm).abs() < 1e-6)
        {
            Some(entry) => entry.1 += p.quantity,
            None => tally.push((p.thickness_mm, p.quantity)),
        }
    }
    if tally.len() > 1 {
        let (keep, _) = tally
            .iter()
            .copied()
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.total_cmp(&a.0)))
            .expect("non-empty tally");
        let (kept, other): (Vec<PlateMm>, Vec<PlateMm>) = converted
            .into_iter()
            .partition(|p| (p.thickness_mm - keep).abs() < 1e-6);
        for p in &other {
            set_aside.push(format!("{} x{}", p.id, p.quantity));
        }
        notes.push(format!(
            "The selection mixes {} sheet thicknesses; this job cuts the {:.3} mm ({:.4} in) plates. {} plate type(s) of other thicknesses are listed as unplaced: run them as their own job with their sheet_group.",
            tally.len(),
            keep,
            keep / MM_PER_IN,
            other.len()
        ));
        converted = kept;
    }
    Ok((converted, set_aside, notes))
}

/// Nest the selected flat plates on the sheet and post verified G-code through
/// `camlib::post_job::run`.
///
/// `Err` is returned only for invalid input (no plates, an unknown sheet group, an
/// impossible configuration, degenerate plate geometry). Everything camlib decides
/// (a nest that leaves parts out, a refused or failed post) is reported in the result
/// with `released == false` and camlib's own words in `findings` / `notes`.
pub fn run_cam_job(plates: &[FlatPlateSpec], cfg: &CamJobConfig) -> anyhow::Result<CamJobResult> {
    validate_config(cfg)?;
    let (selected, set_aside, mut notes) = select_plates(plates, cfg)?;
    let cancel = AtomicBool::new(false);
    let sheet_mm = [cfg.sheet_width_in * MM_PER_IN, cfg.sheet_height_in * MM_PER_IN];
    let thickness = selected[0].thickness_mm;
    let thermal = cfg.process != CamProcess::Mill;

    let mut result = CamJobResult {
        ok: false,
        released: false,
        process: cfg.process,
        controller: cfg.controller,
        gcode: None,
        lines: 0,
        motions: 0,
        safety_warning: CAMLIB_SAFETY_WARNING.to_string(),
        sheet_width_mm: sheet_mm[0],
        sheet_height_mm: sheet_mm[1],
        nest_utilization: 0.0,
        min_part_distance_mm: None,
        placed_parts: vec![],
        unplaced_parts: set_aside,
        toolpath_segments: vec![],
        findings: Value::Null,
        notes: vec![],
    };

    // ---- Nest -------------------------------------------------------------------------
    let setup = nest_request(cfg, sheet_mm, &selected)?;
    let nest: NestResult = match camlib::nesting::nest(&setup.request, &cancel) {
        Ok(nest) => nest,
        Err(error) => {
            notes.push(format!("camlib nesting refused the layout: {error}"));
            result.findings = json!({"stage": "nest", "error": error});
            result.notes = notes;
            return Ok(result);
        }
    };
    result.nest_utilization = nest.utilisation;
    result.min_part_distance_mm = nest.check.min_part_distance_mm;
    for u in &nest.unplaced {
        let p = &selected[u.part];
        result.unplaced_parts.push(format!("{} x{}", p.id, u.quantity));
    }
    for placement in &nest.placements {
        let p = &selected[placement.part];
        let (rot, t) = (placement.rotation_deg, placement.translation_mm);
        result.placed_parts.push(PlacedPart2d {
            plate_id: p.id.clone(),
            name: p.name.clone(),
            copy_index: placement.copy,
            x_mm: t[0],
            y_mm: t[1],
            rotation_deg: rot,
            outer_mm: p.outer.iter().map(|v| transform(*v, rot, t)).collect(),
            holes_mm: p
                .circles
                .iter()
                .map(|c| {
                    let q = transform([c[0], c[1]], rot, t);
                    [q[0], q[1], c[2]]
                })
                .collect(),
        });
    }
    let nest_json = json!({
        "strategy": nest.strategy,
        "check": nest.check,
        "placed": nest.placements.len(),
        "unplaced": nest.unplaced,
        "utilisation": nest.utilisation,
        "used_bounds_mm": nest.used_bounds_mm,
        "lead_reach_mm": nest.lead_reach_mm,
        "diagnostics": nest.diagnostics,
    });
    notes.push(format!(
        "camlib nest ({}): {} cop{} placed on a {:.1} x {:.1} mm sheet, utilisation {:.1}%, layout check '{}'{}.",
        nest.strategy,
        nest.placements.len(),
        if nest.placements.len() == 1 { "y" } else { "ies" },
        sheet_mm[0],
        sheet_mm[1],
        100.0 * nest.utilisation,
        nest.check.status,
        nest.check
            .min_part_distance_mm
            .map(|d| format!(
                " (parts at least {d:.3} mm apart, {:.3} mm required)",
                nest.check.part_distance_mm
            ))
            .unwrap_or_default(),
    ));
    if !result.unplaced_parts.is_empty() {
        notes.push(format!(
            "Not on this sheet: {}. Use a larger sheet or run the rest as another job.",
            result.unplaced_parts.join(", ")
        ));
    }
    if nest.placements.is_empty() {
        notes.push("No part fits the sheet with the declared kerf, spacing and edge margin: no program was posted.".into());
        result.findings = json!({"stage": "nest", "nest": nest_json});
        result.notes = notes;
        return Ok(result);
    }

    // ---- Manifest ---------------------------------------------------------------------
    let top = thickness;
    let mut skipped_holes: Vec<Value> = vec![];
    let mut skipped_cutouts: Vec<Value> = vec![];
    let (mut mill_floor, mut mill_tab_height) = (0.0_f64, 0.0_f64);
    let (tool, gauge, start, operations, parse_lead) = if thermal {
        let (tool, gauge) = beam_tool(cfg.process, cfg.kerf_mm);
        // Fixed height mode: the program holds the cut height; the start is at it, so
        // no Z word is needed.
        let start = [0.0, 0.0, top + cfg.cut_height_mm];
        let lead = setup.lead;
        let op = json!({
            "kind": "thermal_cut",
            "id": match cfg.process { CamProcess::Plasma => "plasma_cut", _ => "laser_cut" },
            "tool": TOOL_ID_BEAM,
            "parts": nest.region,
            "feed_mm_min": cfg.feed_mm_min,
            "cut_height_mm": cfg.cut_height_mm,
            "height_mode": "fixed",
            "pierce_delay_s": 0.0,
            "power_percent": 100.0,
            "lead_in": {"length_mm": lead.0, "radius_mm": lead.1},
            "lead_out": {"length_mm": lead.2, "radius_mm": lead.3},
            "boundary_tolerance_mm": BOUNDARY_TOLERANCE_MM,
            "tolerance_mm": TOLERANCE_MM,
            "work_offset": 1, "tool_number": 1, "length_register": 1
        });
        let lead_len = (
            lead.0 + lead.1 * FRAC_PI_2,
            lead.2 + lead.3 * FRAC_PI_2,
        );
        (tool, gauge, start, vec![op], lead_len)
    } else {
        let diameter = cfg.kerf_mm;
        let (tool, gauge) = end_mill_tool(diameter, thickness);
        let clearance = top + MILL_CLEARANCE_MM;
        let start = [0.0, 0.0, clearance];
        let stepdown = thickness.min((diameter * 0.25).max(0.5));
        let plunge = (cfg.feed_mm_min / 3.0).max(1.0);
        // Z0 is the table. Unless the operator confirmed a sacrificial spoilboard, stop a
        // protective skin above it (never more than half of a very thin sheet).
        mill_floor = if cfg.cut_through_spoilboard {
            0.0
        } else {
            MILL_PROTECTIVE_SKIN_MM.min(thickness / 2.0)
        };
        let floor = mill_floor;
        let tab_height = ((thickness - floor) / 2.0).min(1.5);
        mill_tab_height = tab_height;
        let coolant = if cfg.controller.is_grbl() { "off" } else { "flood" };
        let common = json!({
            "tool": TOOL_ID_MILL,
            "clearance_z_mm": clearance,
            "feed_z_mm": top + MILL_FEED_GAP_MM,
            "feed_mm_min": cfg.feed_mm_min,
            "radial_allowance_mm": 0.0, "bottom_allowance_mm": 0.0,
            "boundary_tolerance_mm": BOUNDARY_TOLERANCE_MM, "tolerance_mm": TOLERANCE_MM,
            "spindle_rpm": MILL_SPINDLE_RPM,
            "work_offset": 1, "tool_number": 1, "length_register": 1,
            "coolant": coolant
        });
        let with = |extra: Value| {
            let mut op = common.clone();
            for (k, v) in extra.as_object().expect("object") {
                op[k] = v.clone();
            }
            op
        };
        let mut ops: Vec<Value> = vec![];
        // Bolt holes: helical bores, one operation per diameter, before the profiles.
        let mut by_diameter: Vec<(f64, Vec<[f64; 2]>)> = vec![];
        for (placement, placed) in nest.placements.iter().zip(&result.placed_parts) {
            let plate = &selected[placement.part];
            for hole in &placed.holes_mm {
                let d = 2.0 * hole[2];
                if d < diameter + 0.2 {
                    skipped_holes.push(json!({
                        "plate_id": plate.id, "copy_index": placement.copy,
                        "center_mm": [hole[0], hole[1]], "diameter_mm": d,
                        "reason": format!("a {diameter} mm end mill cannot helically bore a {d:.3} mm hole (needs at least {:.2} mm)", diameter + 0.2)
                    }));
                    continue;
                }
                match by_diameter.iter_mut().find(|(k, _)| (k - d).abs() < 1e-6) {
                    Some(entry) => entry.1.push([hole[0], hole[1]]),
                    None => by_diameter.push((d, vec![[hole[0], hole[1]]])),
                }
            }
        }
        by_diameter.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (i, (d, centers)) in by_diameter.iter().enumerate() {
            ops.push(with(json!({
                "kind": "bore", "id": format!("bore_{}", i + 1),
                "centers_mm": centers, "diameter_mm": d,
                "floor_z_mm": floor, "stepdown_mm": stepdown,
                "radial_stepover_mm": null, "clockwise": false,
                "entry_feed_mm_min": plunge, "retract_feed_mm_min": cfg.feed_mm_min
            })));
        }
        // Profiles: the placed outlines with their polygonal cutouts (round holes are
        // bored above), cutouts first so nothing is cut free before its inner features.
        // A cutout narrower than the cutter plus 0.2 mm (the same rule as round holes) is
        // not handed to camlib: it is recorded in `skipped_cutouts` and left uncut. The
        // width is the cutout's narrowest hull width (the minor axis of a tube slot); a
        // non-convex cutout that passes this test is still judged by camlib's own planner.
        let mut components = vec![];
        let mut any_cutout = false;
        for placement in &nest.placements {
            let plate = &selected[placement.part];
            let (rot, t) = (placement.rotation_deg, placement.translation_mm);
            let map = |poly: &Vec<[f64; 2]>| -> Vec<[f64; 2]> {
                poly.iter().map(|v| transform(*v, rot, t)).collect()
            };
            let mut holes = vec![];
            for (index, cutout) in plate.cutouts.iter().enumerate() {
                let placed = map(cutout);
                match polygon_min_width(&placed) {
                    Some(width) if width < diameter + 0.2 => {
                        let n = placed.len() as f64;
                        let center = placed.iter().fold([0.0, 0.0], |c, v| [c[0] + v[0] / n, c[1] + v[1] / n]);
                        skipped_cutouts.push(json!({
                            "plate_id": plate.id, "copy_index": placement.copy,
                            "cutout_index": index, "center_mm": center, "min_width_mm": width,
                            "reason": format!("a {diameter} mm end mill cannot enter a cutout {width:.3} mm wide (needs at least {:.2} mm)", diameter + 0.2)
                        }));
                    }
                    _ => holes.push(polygon_boundary(&placed)),
                }
            }
            any_cutout |= !holes.is_empty();
            components.push(Component {
                outer: polygon_boundary(&map(&plate.outer)),
                holes,
            });
        }
        let profiles = region("nested-profiles", components);
        let contour = |id: &str, boundaries: &str| {
            with(json!({
                "kind": "contour", "id": id, "region": profiles,
                "boundaries": boundaries,
                "floor_z_mm": floor, "stepdown_mm": stepdown,
                "plunge_mm_min": plunge, "reverse": false,
                "lead_in_mm": 0.0, "lead_out_mm": 0.0
            }))
        };
        if any_cutout {
            ops.push(contour("cutouts", "holes"));
        }
        let mut outer = contour("profiles", "outer");
        outer["tabs"] = json!({
            "width_mm": MILL_TAB_WIDTH_MM, "height_mm": tab_height,
            "count": MILL_TABS_PER_PART, "shape": "triangle"
        });
        ops.push(outer);
        (tool, gauge, start, ops, (0.0, 0.0))
    };

    let profile = machine_profile(
        cfg.controller,
        if thermal { TOOL_ID_BEAM } else { TOOL_ID_MILL },
        gauge,
        start,
    );
    let mut operations = operations;
    if thermal && profile.height_control {
        operations[0]["height_control"] = json!(true);
    }
    if thermal && cfg.process == CamProcess::Plasma {
        // Hypertherm small-hole guidance: reduced feed, height control locked out.
        operations[0]["small_holes"] = json!({"feed_percent": 60.0});
    }
    if thermal {
        notes.push(format!(
            "Height mode is 'fixed' (one Z, {:.3} mm above the sheet top): {} owns pierce height and pierce delay, so the program writes no pierce move and no pierce dwell. This job confirmed that with pierce_delay_s = 0 and pierce_height_mm = cut_height_mm{}.",
            cfg.cut_height_mm,
            cfg.controller.label(),
            if profile.beam_dwell { "; set the real pierce delay and pierce height in the controller's material settings" } else { "" },
        ));
    } else {
        notes.push(format!(
            "Mill: {} mm flat end mill, S{} M3, feed {} mm/min, cut down to Z{:.2} in {:.2} mm steps; bolt holes are helical bores, profiles are outside contours with {} triangular holding tabs per part ({} mm wide, {:.2} mm high) to break off after cutting. Hole slugs and polygonal cutouts have no tabs: clamp the sheet so nothing shifts.",
            cfg.kerf_mm,
            MILL_SPINDLE_RPM,
            cfg.feed_mm_min,
            mill_floor,
            thickness.min((cfg.kerf_mm * 0.25).max(0.5)),
            MILL_TABS_PER_PART,
            MILL_TAB_WIDTH_MM,
            mill_tab_height,
        ));
        notes.push(if cfg.cut_through_spoilboard {
            format!("{}. The cutter breaks through the sheet onto whatever is under it: run this only on a sacrificial spoilboard.", mill_floor_line(true, mill_floor))
        } else {
            format!("{}. Parts and slugs stay joined to the sheet by a {mill_floor:.2} mm skin: break or deburr them out. Nothing is cut free and the table is not touched, provided Z0 really is the sheet underside.", mill_floor_line(false, mill_floor))
        });
        if !skipped_holes.is_empty() {
            notes.push(format!(
                "{} hole(s) are smaller than the end mill can bore and are NOT machined (see findings.skipped_holes): drill them separately or use a smaller tool (kerf_mm).",
                skipped_holes.len()
            ));
        }
        if !skipped_cutouts.is_empty() {
            notes.push(format!(
                "{} polygonal cutout(s) are narrower than the end mill plus 0.2 mm and are NOT machined (see findings.skipped_cutouts): cut them separately or use a smaller tool (kerf_mm).",
                skipped_cutouts.len()
            ));
        }
    }
    notes.push(format!(
        "Setup premises: work offset G54 with X0 Y0 at the sheet's lower-left corner and Z0 at the sheet's UNDERSIDE (table surface), NOT the top of the sheet; sheet top at Z{:.3}; touch off the tip of the mounted tool (posted Z words are tool-tip positions), never the spindle nose; the program starts with T1 at X0 Y0 Z{:.3}; units mm. Setting Z0 on the top of the sheet drives the tool one sheet thickness ({:.3} mm) too deep.",
        top, start[2], top
    ));
    notes.extend(profile.caveats.iter().cloned());

    let manifest = json!({
        "version": 1,
        "run": {"id": "coldsteel-cam", "revision": "1"},
        "stock": stock_spec(sheet_mm[0], sheet_mm[1], thickness),
        "tools": [tool],
        "initial_position_mm": start,
        "sweep": sweep_options(),
        "operations": operations,
        "rapid_retracts": true
    });
    let accept: Vec<&str> = if cfg.accept_unchecked_machine {
        vec!["unchecked_machine"]
    } else {
        vec![]
    };
    let input = json!({
        "manifest": manifest,
        "program_id": "coldsteel",
        "frame": identity_frame(),
        "machine": profile.json,
        "lowering": {
            "chord_tolerance_mm": 0.0025,
            "max_segments_per_source": 1_000_000,
            "max_total_segments": 10_000_000,
            "native_arcs": profile.native_arcs
        },
        "accept": accept
    });

    // ---- Post (plan, write, decode, replay) ---------------------------------------------
    let report: Value = match camlib::post_job::run(&input.to_string(), &cancel) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| anyhow!("camlib::post_job::run returned an unreadable report: {e}"))?,
        Err(error) => {
            notes.push(format!("camlib::post_job::run failed, no program was released: {error}"));
            result.findings = json!({
                "stage": "post", "error": error, "nest": nest_json,
                "skipped_holes": skipped_holes, "skipped_cutouts": skipped_cutouts
            });
            result.notes = notes;
            return Ok(result);
        }
    };
    result.released = report["released"].as_bool().unwrap_or(false);
    result.lines = report["lines"].as_u64().unwrap_or(0) as usize;
    result.motions = report["motions"].as_u64().unwrap_or(0);
    let mut camlib_report = report.clone();
    if let Some(map) = camlib_report.as_object_mut() {
        map.remove("program");
    }
    result.findings = json!({
        "stage": "post",
        "camlib": camlib_report,
        "nest": nest_json,
        "skipped_holes": skipped_holes,
        "skipped_cutouts": skipped_cutouts
    });
    match report["program"].as_str().filter(|_| result.released) {
        Some(program) => {
            result.toolpath_segments = parse_toolpath(
                program,
                &ParseContext {
                    start_mm: start,
                    thermal,
                    beam_on: profile.beam_on,
                    beam_off: profile.beam_off,
                    lead_in_len: parse_lead.0,
                    lead_out_len: parse_lead.1,
                    top_z: top,
                    traverse_feed: profile.traverse_feed,
                },
            );
            // The Z datum and touch-off rule are the very first comment lines of every file.
            let mut header = vec![setup_datum_line()];
            if !thermal {
                header.push(mill_floor_line(cfg.cut_through_spoilboard, mill_floor));
            }
            header.push(program_title(cfg.process, cfg.controller));
            header.push(CAMLIB_SAFETY_WARNING.to_string());
            header.push(format!(
                "Setup detail: G54 X0 Y0 = sheet lower-left corner, Z0 = sheet underside, sheet top Z{:.3}, start T1 at X0 Y0 Z{:.3}, units mm.",
                top, start[2]
            ));
            header.extend(profile.caveats.iter().cloned());
            match export_program(program, cfg.controller, &header, &mut notes) {
                Ok(text) => result.gcode = Some(text),
                Err(refusal) => {
                    // camlib released its program, but the file ColdSteel would ship is not
                    // that program: withhold it rather than release an unknown edit.
                    result.released = false;
                    result.ok = false;
                    result.gcode = None;
                    result.toolpath_segments.clear();
                    result.findings["coldsteel_export_refused"] = json!(refusal);
                    notes.push(refusal);
                    result.notes = notes;
                    return Ok(result);
                }
            }
            if cfg.controller.is_grbl() {
                notes.push("GRBL export: this file was POST-EDITED AFTER camlib's decode verification (exactly one 'G43 H1' block commented out; no other block changed). camlib's replay covered the unedited program. Simulate this exact file before running it.".into());
            }
            let accepted: Vec<&str> = report["accepted"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let unchecked: Vec<&str> = report["unchecked"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            notes.push(format!(
                "camlib released its program: {} blocks, {} motions decoded from the written blocks and replayed on the stock. Accepted findings: [{}]. Checks not configured (no claim either way): [{}].",
                result.lines,
                result.motions,
                accepted.join(", "),
                unchecked.join(", "),
            ));
            result.ok = true;
        }
        None => {
            let message = report["refused"]["message"]
                .as_str()
                .unwrap_or("camlib withheld the program without a refusal message");
            notes.push(format!("camlib refused to release the program: {message}"));
            if !cfg.accept_unchecked_machine {
                notes.push("accept_unchecked_machine is false and no machine crash model is declared, so camlib's 'unchecked_machine' finding blocks release. Set accept_unchecked_machine to true to export a preview program under the safety warning.".into());
            }
        }
    }
    result.notes = notes;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plate::PlateHole;
    use std::f64::consts::PI;

    /// A Sloth-Kart style 3" x 3" x 3/16" flange with four 5/16" bolt holes.
    fn flange(id: &str, quantity: u32) -> FlatPlateSpec {
        let mut holes = vec![];
        for (i, (x, y)) in [(0.5, 0.5), (2.5, 0.5), (2.5, 2.5), (0.5, 2.5)].iter().enumerate() {
            holes.push(PlateHole {
                x_in: *x,
                y_in: *y,
                diameter_in: 0.3125,
                label: format!("bolt_{i}"),
            });
        }
        FlatPlateSpec {
            id: id.into(),
            name: "4-bolt flange".into(),
            weldment: "Main Chassis".into(),
            material_spec: "A36".into(),
            thickness_in: 0.1875,
            quantity,
            outer_polygon_in: vec![[0.0, 0.0], [3.0, 0.0], [3.0, 3.0], [0.0, 3.0]],
            holes,
            inner_polygons_in: vec![],
            sheet_group: "0.188_a36".into(),
        }
    }

    fn small_sheet(process: CamProcess, controller: ControllerDialect) -> CamJobConfig {
        CamJobConfig {
            sheet_width_in: 12.0,
            sheet_height_in: 12.0,
            ..CamJobConfig::preset(process, controller)
        }
    }

    fn assert_released(result: &CamJobResult) {
        assert!(
            result.released && result.ok,
            "not released: notes={:#?}\nfindings={}",
            result.notes,
            result.findings
        );
        let gcode = result.gcode.as_deref().expect("released program");
        assert!(!gcode.trim().is_empty());
        assert!(result.lines > 0);
        assert!(result.motions > 0);
        assert!(!result.toolpath_segments.is_empty());
        assert!(gcode.contains("camlib safety warning"));
        assert_eq!(result.findings["camlib"]["released"], true);
        assert_eq!(
            result.findings["camlib"]["motions"],
            result.findings["camlib"]["posting"]["checked_motions"]
        );
        for seg in &result.toolpath_segments {
            assert!(
                ["rapid", "cut", "lead", "pierce", "plunge"].contains(&seg.kind.as_str()),
                "{}",
                seg.kind
            );
            for v in seg.from_mm.iter().chain(&seg.to_mm) {
                assert!(v.is_finite());
            }
        }
    }

    /// The comment header of a program as one line of text (comment syntax stripped).
    fn header_text(gcode: &str) -> String {
        gcode
            .lines()
            .skip_while(|l| *l == "%" || l.starts_with('O'))
            .take_while(|l| l.starts_with('(') || l.starts_with(';'))
            .map(|l| l.trim_start_matches("; ").trim_start_matches('(').trim_end_matches(')'))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The Z datum / touch-off rule is the very first comment of the file.
    fn assert_setup_is_first(gcode: &str, controller: ControllerDialect) {
        let first = gcode.lines().find(|l| *l != "%" && !l.starts_with('O')).unwrap();
        let open = if controller.parentheses_comments() { "(" } else { "; " };
        assert!(first.starts_with(&format!("{open}SETUP: G54 Z0 = SHEET UNDERSIDE")), "{controller:?}: {first}");
        assert!(
            header_text(gcode).starts_with(
                "SETUP: G54 Z0 = SHEET UNDERSIDE [TABLE SURFACE, NOT TOP OF SHEET], TOUCH OFF MOUNTED TOOL TIP [NOT SPINDLE NOSE]"
            ),
            "{controller:?}: {}",
            &header_text(gcode)[..160]
        );
    }

    fn lowest_z(result: &CamJobResult) -> f64 {
        result.toolpath_segments.iter().map(|s| s.to_mm[2]).fold(f64::INFINITY, f64::min)
    }

    fn count(result: &CamJobResult, kind: &str) -> usize {
        result
            .toolpath_segments
            .iter()
            .filter(|s| s.kind == kind)
            .count()
    }

    #[test]
    fn config_defaults_and_serde_names() {
        let cfg = CamJobConfig::default();
        assert_eq!(cfg.process, CamProcess::Laser);
        assert_eq!(cfg.controller, ControllerDialect::GrblLaser);
        assert_eq!((cfg.sheet_width_in, cfg.sheet_height_in), (48.0, 48.0));
        assert_eq!((cfg.kerf_mm, cfg.part_spacing_mm, cfg.edge_margin_mm), (0.3, 8.0, 12.0));
        // Fixed-height thermal defaults: no pierce delay, pierce height = cut height.
        assert_eq!((cfg.feed_mm_min, cfg.pierce_delay_s), (1800.0, 0.0));
        assert_eq!((cfg.cut_height_mm, cfg.pierce_height_mm), (1.5, 1.5));
        assert_eq!(cfg.sheet_group, "all");
        assert!(cfg.accept_unchecked_machine);
        assert!(!cfg.cut_through_spoilboard);
        let empty: CamJobConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.kerf_mm, 0.3);
        assert_eq!((empty.pierce_delay_s, empty.cut_height_mm, empty.pierce_height_mm), (0.0, 1.5, 1.5));
        assert!(!empty.cut_through_spoilboard);
        // An omitted pierce height follows the cut height; a stated one is kept as stated.
        let follow: CamJobConfig = serde_json::from_str(r#"{"cut_height_mm":2.25}"#).unwrap();
        assert_eq!(follow.pierce_height_mm, 2.25);
        let stated: CamJobConfig =
            serde_json::from_str(r#"{"cut_height_mm":2.25,"pierce_height_mm":4.0,"cut_through_spoilboard":true}"#).unwrap();
        assert_eq!(stated.pierce_height_mm, 4.0);
        assert!(stated.cut_through_spoilboard);
        // The config round-trips through its own JSON, new field included.
        let json = serde_json::to_value(&stated).unwrap();
        assert_eq!(json["cut_through_spoilboard"], true);
        let back: CamJobConfig = serde_json::from_value(json).unwrap();
        assert_eq!((back.pierce_height_mm, back.cut_through_spoilboard), (4.0, true));
        for (process, controller) in [
            (CamProcess::Laser, ControllerDialect::GrblLaser),
            (CamProcess::Plasma, ControllerDialect::LinuxCncQtPlasmaC),
            (CamProcess::Plasma, ControllerDialect::CentroidPlasma),
            (CamProcess::Mill, ControllerDialect::GrblMill),
        ] {
            let preset = CamJobConfig::preset(process, controller);
            assert_eq!(preset.pierce_delay_s, 0.0, "{controller:?}");
            assert_eq!(preset.pierce_height_mm, preset.cut_height_mm, "{controller:?}");
            assert!(!preset.cut_through_spoilboard);
            validate_config(&preset).unwrap();
        }
        let parsed: CamJobConfig = serde_json::from_str(
            r#"{"process":"plasma","controller":"linux_cnc_qt_plasma_c","kerf_mm":1.5}"#,
        )
        .unwrap();
        assert_eq!(parsed.process, CamProcess::Plasma);
        assert_eq!(parsed.controller, ControllerDialect::LinuxCncQtPlasmaC);
        assert_eq!(
            serde_json::to_value(ControllerDialect::HaasNgc).unwrap(),
            json!("haas_ngc")
        );
        assert_eq!(CamJobConfig::preset(CamProcess::Mill, ControllerDialect::GrblMill).kerf_mm, 6.35);
        assert_eq!(
            CamJobConfig::preset(CamProcess::Plasma, ControllerDialect::CentroidPlasma).kerf_mm,
            1.5
        );
    }

    #[test]
    fn plate_region_is_exact_mm_with_ccw_outer_and_cw_two_arc_holes() {
        // A clockwise outer polygon with a repeated closing vertex is normalised.
        let mut plate = flange("f", 1);
        plate.outer_polygon_in = vec![[0.0, 0.0], [0.0, 3.0], [3.0, 3.0], [3.0, 0.0], [0.0, 0.0]];
        let region = plate_planar_region(&plate).unwrap();
        assert_eq!((region.version, region.units.as_str()), (1, "mm"));
        let c = &region.components[0];
        let outer: Vec<[f64; 2]> = c.outer.vertices.iter().map(|v| [v[0], v[1]]).collect();
        assert_eq!(outer.len(), 4);
        assert!((signed_area(&outer) - 76.2 * 76.2).abs() < 1e-9);
        assert!(c.outer.vertices.iter().all(|v| v[2] == 0.0));
        assert_eq!(c.holes.len(), 4);
        let r = 0.3125 * 25.4 / 2.0;
        assert_eq!(c.holes[0].vertices, vec![[12.7 + r, 12.7, -1.0], [12.7 - r, 12.7, -1.0]]);
        // camlib accepts it and measures the exact area.
        let prepared = region.prepare(Default::default()).unwrap();
        let area = prepared.summary().area_mm2;
        assert!((area - (76.2 * 76.2 - 4.0 * PI * r * r)).abs() < 1e-6, "{area}");
    }

    #[test]
    fn nests_sloth_kart_flanges_on_a_48_inch_sheet_with_proven_clearances() {
        let cfg = CamJobConfig::default();
        let plates = [plate_to_mm(&flange("flange_a", 8)).unwrap(), plate_to_mm(&flange("flange_b", 4)).unwrap()];
        let sheet = [48.0 * 25.4, 48.0 * 25.4];
        let setup = nest_request(&cfg, sheet, &plates).unwrap();
        let nest = camlib::nesting::nest(&setup.request, &AtomicBool::new(false)).unwrap();
        assert!(nest.unplaced.is_empty());
        assert_eq!(nest.placements.len(), 12);
        assert_eq!(nest.region.components.len(), 12);
        assert_eq!(nest.check.status, "proven");
        // Kerf + lead reach on both parts + the declared spacing; margin to the edge.
        assert!(nest.check.part_distance_mm > cfg.part_spacing_mm + 2.0 * cfg.kerf_mm);
        assert!(nest.check.min_part_distance_mm.unwrap() >= nest.check.part_distance_mm);
        assert!(nest.check.sheet_distance_mm > cfg.edge_margin_mm + cfg.kerf_mm);
        assert!(nest.check.min_sheet_distance_mm.unwrap() >= nest.check.sheet_distance_mm);
        let part_area = 76.2 * 76.2 - 4.0 * PI * (0.3125 * 25.4 / 2.0_f64).powi(2);
        assert!((nest.utilisation - 12.0 * part_area / (sheet[0] * sheet[1])).abs() < 1e-9);
        // The independent check accepts the layout on its own.
        let again = camlib::nesting::verify(&setup.request, &nest.placements, &nest.region, &[]).unwrap();
        assert_eq!(again, nest.check);
    }

    #[test]
    fn laser_grbl_job_on_a_full_sheet_is_released_with_toolpaths() {
        let plates = [flange("flange_a", 6)];
        let cfg = CamJobConfig::default();
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_released(&result);
        assert_eq!(result.process, CamProcess::Laser);
        assert_eq!(result.controller, ControllerDialect::GrblLaser);
        assert_eq!(result.placed_parts.len(), 6);
        assert!(result.unplaced_parts.is_empty());
        assert!((result.sheet_width_mm - 1219.2).abs() < 1e-9);
        assert!(result.nest_utilization > 0.0 && result.nest_utilization < 1.0);
        assert!(result.min_part_distance_mm.unwrap() >= cfg.part_spacing_mm);
        assert_eq!(result.safety_warning, CAMLIB_SAFETY_WARNING);
        // Every placed part lies on the sheet inside the margin, with its four holes.
        for part in &result.placed_parts {
            assert_eq!(part.holes_mm.len(), 4);
            for v in &part.outer_mm {
                assert!(v[0] >= cfg.edge_margin_mm && v[0] <= result.sheet_width_mm - cfg.edge_margin_mm);
                assert!(v[1] >= cfg.edge_margin_mm && v[1] <= result.sheet_height_mm - cfg.edge_margin_mm);
            }
        }
        // 6 outlines + 24 holes: one pierce each, with cuts, leads and rapids between.
        assert_eq!(count(&result, "pierce"), 30);
        assert!(count(&result, "cut") > 30);
        assert!(count(&result, "lead") >= 30);
        assert!(count(&result, "rapid") >= 30);
        // Cuts stay on the sheet.
        for seg in result.toolpath_segments.iter().filter(|s| s.kind == "cut") {
            assert!(seg.to_mm[0] > 0.0 && seg.to_mm[0] < result.sheet_width_mm);
            assert!(seg.to_mm[1] > 0.0 && seg.to_mm[1] < result.sheet_height_mm);
        }
        let gcode = result.gcode.as_deref().unwrap();
        assert!(gcode.contains("M4 S1000"), "{gcode}");
        assert!(gcode.contains("M5"));
        // GRBL: no arcs, no M6, the H offset block commented out, short lines.
        assert!(!gcode.lines().any(|l| l.starts_with("G2 ") || l.starts_with("G3 ")));
        assert!(!gcode.lines().any(|l| l.trim() == "M6" || l.trim() == "G43 H1"));
        assert_eq!(gcode.matches("(G43 H1 omitted for GRBL").count(), 1);
        assert!(gcode.lines().all(|l| l.len() <= 79), "line too long for GRBL");
        // CAM-01: the banner never calls the post-edited file decode-verified.
        let flat = header_text(gcode);
        assert!(!flat.contains("posted and decode-verified by camlib"), "{flat}");
        assert!(flat.contains("POST-EDITED AFTER CAMLIB DECODE VERIFICATION [G43 H1 commented out for GRBL 1.1h compatibility] - SIMULATE THIS EXACT FILE BEFORE RUNNING"), "{flat}");
        assert!(result.notes.iter().any(|n| n.contains("POST-EDITED AFTER camlib's decode verification")));
        assert_setup_is_first(gcode, ControllerDialect::GrblLaser);
        // Apart from the header and that one block, the file is camlib's program.
        assert_eq!(gcode.lines().filter(|l| !l.starts_with('(')).count(), result.lines - 1);
        assert_eq!(result.findings["camlib"]["accepted"], json!(["unchecked_machine"]));
    }

    #[test]
    fn plasma_qtplasmac_job_is_released() {
        let plates = [flange("flange_a", 2)];
        let cfg = small_sheet(CamProcess::Plasma, ControllerDialect::LinuxCncQtPlasmaC);
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_released(&result);
        assert_eq!(result.placed_parts.len(), 2);
        let gcode = result.gcode.as_deref().unwrap();
        assert!(gcode.contains("M3 S1"), "{gcode}");
        // Torch height control on over the loops, native arcs for the round holes.
        assert!(gcode.contains("M63 P2") && gcode.contains("M62 P2"));
        assert_setup_is_first(gcode, ControllerDialect::LinuxCncQtPlasmaC);
        assert!(gcode.lines().any(|l| l.starts_with("G2 ") || l.starts_with("G3 ")));
        assert_eq!(count(&result, "pierce"), 10);
        assert!(count(&result, "lead") > 0 && count(&result, "cut") > 0);
    }

    #[test]
    fn plasma_centroid_job_is_released() {
        let plates = [flange("flange_a", 1)];
        let cfg = small_sheet(CamProcess::Plasma, ControllerDialect::CentroidPlasma);
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_released(&result);
        let gcode = result.gcode.as_deref().unwrap();
        assert!(gcode.contains("M61") && gcode.contains("M62") && gcode.contains("M30"));
        // CNC12 comments are `;`, and the program carries no Z word.
        assert!(gcode.starts_with("; SETUP: G54 Z0 = SHEET UNDERSIDE"));
        assert_setup_is_first(gcode, ControllerDialect::CentroidPlasma);
        assert!(header_text(gcode).contains("posted and decode-verified by camlib"));
        assert!(!gcode.lines().any(|l| !l.starts_with(';') && l.contains('Z')), "{gcode}");
        assert_eq!(count(&result, "pierce"), 5);
    }

    #[test]
    fn mill_linuxcnc_job_is_released() {
        let plates = [flange("flange_a", 1)];
        let cfg = small_sheet(CamProcess::Mill, ControllerDialect::LinuxCncMill);
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_released(&result);
        let gcode = result.gcode.as_deref().unwrap();
        assert!(gcode.contains("M6") && gcode.contains("G43 H1") && gcode.contains("M3 S6000"));
        assert!(count(&result, "cut") > 0 && count(&result, "plunge") > 0 && count(&result, "rapid") > 0);
        // The outside profile climbs over its holding tabs (1.5 mm above the floor).
        assert!(result.notes.iter().any(|n| n.contains("holding tabs")));
        assert!(
            result
                .toolpath_segments
                .iter()
                .any(|s| s.kind == "cut" && (s.to_mm[2] - (MILL_PROTECTIVE_SKIN_MM + 1.5)).abs() < 1e-3 && s.to_mm[0] < 20.0),
            "no tab crest on the profile"
        );
        // Four 5/16" holes bored with the 1/4" end mill: none skipped.
        assert_eq!(result.findings["skipped_holes"], json!([]));
        assert_eq!(result.findings["skipped_cutouts"], json!([]));
        // CAM-02: by default the cutter stops a 0.15 mm skin above the table (Z0) and
        // never goes below it.
        let lowest = lowest_z(&result);
        assert!((lowest - 0.15).abs() < 1e-6, "{lowest}");
        assert_setup_is_first(gcode, ControllerDialect::LinuxCncMill);
        let flat = header_text(gcode);
        assert!(flat.contains("Z0 = SHEET UNDERSIDE [TABLE], MILL FLOOR = +0.15mm PROTECTIVE SKIN [set cut_through_spoilboard=true to cut to Z0]"), "{flat}");
        assert!(!flat.contains("SPOILBOARD CUT-THROUGH ENABLED"));
        // The floor line comes straight after the setup line, before the title.
        assert!(flat.find("MILL FLOOR").unwrap() < flat.find("ColdSteel 3-axis mill program").unwrap());
        // LinuxCNC keeps camlib's G43 H1, so this file is what camlib verified.
        assert!(flat.contains("posted and decode-verified by camlib [program blocks unmodified, only this comment header was added]"));
        assert!(!flat.contains("POST-EDITED"));
        assert!(result.notes.iter().any(|n| n.contains("MILL FLOOR = +0.15mm PROTECTIVE SKIN")));
        assert_eq!(gcode.lines().filter(|l| !l.starts_with('(')).count(), result.lines);
    }

    #[test]
    fn mill_cut_through_spoilboard_is_an_explicit_choice() {
        let plates = [flange("flange_a", 1)];
        let cfg = CamJobConfig {
            cut_through_spoilboard: true,
            ..small_sheet(CamProcess::Mill, ControllerDialect::LinuxCncMill)
        };
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_released(&result);
        let lowest = lowest_z(&result);
        assert!(lowest.abs() < 1e-6, "{lowest}");
        let gcode = result.gcode.as_deref().unwrap();
        assert_setup_is_first(gcode, ControllerDialect::LinuxCncMill);
        let flat = header_text(gcode);
        assert!(flat.contains("SPOILBOARD CUT-THROUGH ENABLED [Z0]"), "{flat}");
        assert!(!flat.contains("PROTECTIVE SKIN"));
        assert!(result.notes.iter().any(|n| n.contains("SPOILBOARD CUT-THROUGH ENABLED (Z0)") && n.contains("sacrificial spoilboard")));
        // Tabs stand 1.5 mm above the Z0 floor.
        assert!(result.toolpath_segments.iter().any(|s| s.kind == "cut" && (s.to_mm[2] - 1.5).abs() < 1e-3));
    }

    /// CAM-03: pierce settings a fixed-height controller cannot post are refused, not dropped.
    #[test]
    fn pierce_settings_are_rejected_on_fixed_height_controllers() {
        let plates = [flange("flange_a", 1)];
        for (process, controller) in [
            (CamProcess::Laser, ControllerDialect::GrblLaser),
            (CamProcess::Plasma, ControllerDialect::LinuxCncQtPlasmaC),
            (CamProcess::Plasma, ControllerDialect::CentroidPlasma),
        ] {
            assert!(controller.fixed_height_thermal());
            let base = small_sheet(process, controller);
            let delay = CamJobConfig { pierce_delay_s: 0.6, ..base.clone() };
            let error = run_cam_job(&plates, &delay).unwrap_err().to_string();
            assert!(
                error.contains("fixed-height mode")
                    && error.contains("pierce_delay_s = 0.6")
                    && error.contains("Set pierce_delay_s = 0 and pierce_height_mm = cut_height_mm (1.5)")
                    && error.contains(controller.label()),
                "{controller:?}: {error}"
            );
            let height = CamJobConfig { pierce_height_mm: 3.8, ..base.clone() };
            let error = run_cam_job(&plates, &height).unwrap_err().to_string();
            assert!(error.contains("pierce_height_mm = 3.8") && error.contains("silently discarded"), "{error}");
            // Just past the tolerance is refused; inside it is the same height.
            let near = CamJobConfig { pierce_height_mm: base.cut_height_mm + 0.002, ..base.clone() };
            assert!(validate_config(&near).is_err());
            let same = CamJobConfig { pierce_height_mm: base.cut_height_mm + 0.0005, ..base.clone() };
            validate_config(&same).unwrap();
            // The old serde defaults (0.35 s, 3.5 mm) no longer slip through as JSON either.
            let json = format!(
                r#"{{"process":{},"controller":{},"pierce_delay_s":0.35,"pierce_height_mm":3.5}}"#,
                serde_json::to_string(&process).unwrap(),
                serde_json::to_string(&controller).unwrap()
            );
            let parsed: CamJobConfig = serde_json::from_str(&json).unwrap();
            assert!(run_cam_job(&plates, &parsed).is_err());
        }
        // The confirmed form is accepted and says what it confirmed.
        let ok = run_cam_job(&plates, &small_sheet(CamProcess::Plasma, ControllerDialect::LinuxCncQtPlasmaC)).unwrap();
        assert_released(&ok);
        assert!(ok.notes.iter().any(|n| n.contains("confirmed that with pierce_delay_s = 0 and pierce_height_mm = cut_height_mm")));
        // A mill has no pierce: the two fields are not part of its program and not checked.
        for controller in [ControllerDialect::GrblMill, ControllerDialect::LinuxCncMill] {
            assert!(!controller.fixed_height_thermal());
            let cfg = CamJobConfig { pierce_delay_s: 0.5, pierce_height_mm: 5.0, ..small_sheet(CamProcess::Mill, controller) };
            validate_config(&cfg).unwrap();
        }
    }

    /// SRV-01: a hostile or accidental quantity is refused before anything is nested.
    #[test]
    fn plate_quantity_is_capped() {
        assert_eq!(MAX_PLATE_QUANTITY, 10_000);
        let cfg = CamJobConfig::default();
        let started = std::time::Instant::now();
        let error = run_cam_job(&[flange("flange_a", MAX_PLATE_QUANTITY + 1)], &cfg).unwrap_err().to_string();
        assert!(error.contains("flange_a") && error.contains("10001") && error.contains("at most 10000"), "{error}");
        let error = run_cam_job(&[flange("flange_a", u32::MAX)], &cfg).unwrap_err().to_string();
        assert!(error.contains("4294967295"), "{error}");
        // Each plate within its cap, but more than 20 000 copies together.
        let many = [flange("a", 10_000), flange("b", 10_000), flange("c", 1)];
        let error = run_cam_job(&many, &cfg).unwrap_err().to_string();
        assert!(error.contains("20001 copies in total") && error.contains("at most 20000"), "{error}");
        assert!(started.elapsed().as_secs() < 5, "the cap must be checked before nesting");
        // Plates the job does not select do not count against it.
        let mut other = flange("elsewhere", u32::MAX);
        other.sheet_group = "other".into();
        let mut cfg = small_sheet(CamProcess::Laser, ControllerDialect::GrblLaser);
        cfg.sheet_group = "0.188_a36".into();
        assert_released(&run_cam_job(&[flange("flange_a", 1), other], &cfg).unwrap());
    }

    /// CAM-01: the `G43 H1` edit is exact, robust, and refused on any mismatch.
    #[test]
    fn grbl_g43_block_is_matched_robustly_and_a_mismatch_is_refused() {
        use LengthBlock::*;
        for (line, expected) in [
            ("G43 H1", Activation),
            ("  g43 h1  ", Activation),
            ("N10 G43 H1", Activation),
            ("N0030 G43 H01 (tool length)", Activation),
            ("G43 H1 ; length on", Activation),
            ("G43H1", Activation),
            ("G43 H2", Other),
            ("G43 H1 Z10", Other),
            ("G43", Other),
            ("H1", Other),
            ("G43.1 Z-5", Other),
            ("G0 X1 Y2", None),
            ("G49", None),
            ("(G43 H1 in a comment)", None),
            ("; G43 H1", None),
            ("T1", None),
            ("G4 P0.5", None),
        ] {
            assert_eq!(classify_length_block(line), expected, "{line:?}");
        }
        let header = vec![setup_datum_line(), program_title(CamProcess::Mill, ControllerDialect::GrblMill)];
        let post = |program: &str, controller| {
            let mut notes = vec![];
            export_program(program, controller, &header, &mut notes)
        };
        // Exactly one block, however it is written, is commented out; nothing else changes.
        for g43 in ["G43 H1", "N20 G43 H1", "G43 H01 (len)"] {
            let program = format!("G21\nT1\n{g43}\nG0 X1\nM2\n");
            let out = post(&program, ControllerDialect::GrblMill).unwrap();
            let body: Vec<&str> = out.lines().filter(|l| !l.starts_with("(SETUP") && !l.contains("TOUCH OFF") && !l.contains("ColdSteel") && !l.contains("VERIFICATION") && !l.contains("SIMULATE") && !l.contains("BEFORE RUNNING")).collect();
            assert!(body.ends_with(&["G21", "T1", "(G43 H1 omitted for GRBL: tool length is in the work offset)", "G0 X1", "M2"]), "{out}");
            assert!(!out.lines().any(|l| classify_length_block(l) != None));
        }
        // Zero, two, or an unexpected length block: refused, never released.
        for bad in [
            "G21\nT1\nG0 X1\nM2\n",
            "G21\nT1\nG43 H1\nG0 X1\nG43 H1\nM2\n",
            "G21\nT1\nG43 H2\nG0 X1\nM2\n",
            "G21\nT1\nG43 H1\nG43 H1 Z5\nM2\n",
        ] {
            let error = post(bad, ControllerDialect::GrblMill).unwrap_err();
            assert!(error.contains("GRBL export refused") && error.contains("no program is released"), "{error}");
            assert!(post(bad, ControllerDialect::GrblLaser).is_err());
        }
        // Other controllers keep camlib's blocks untouched.
        let out = post("G21\nT1\nM6\nG43 H1\nM2\n", ControllerDialect::LinuxCncMill).unwrap();
        assert!(out.ends_with("G21\nT1\nM6\nG43 H1\nM2\n"));
        // Titles: only an unedited file may be called decode-verified.
        for controller in [ControllerDialect::GrblLaser, ControllerDialect::GrblMill] {
            let title = program_title(CamProcess::Mill, controller);
            assert!(!title.contains("posted and decode-verified by camlib"));
            assert!(title.contains("POST-EDITED AFTER CAMLIB DECODE VERIFICATION (G43 H1 commented out for GRBL 1.1h compatibility)"));
            assert!(title.contains("SIMULATE THIS EXACT FILE BEFORE RUNNING"));
        }
        for controller in [
            ControllerDialect::LinuxCncQtPlasmaC,
            ControllerDialect::LinuxCncMill,
            ControllerDialect::HaasNgc,
            ControllerDialect::CentroidPlasma,
            ControllerDialect::CentroidMill,
        ] {
            let title = program_title(CamProcess::Mill, controller);
            assert!(title.contains("posted and decode-verified by camlib") && !title.contains("POST-EDITED"));
        }
        assert_eq!(
            setup_datum_line(),
            "SETUP: G54 Z0 = SHEET UNDERSIDE (TABLE SURFACE, NOT TOP OF SHEET); TOUCH OFF MOUNTED TOOL TIP (NOT SPINDLE NOSE)"
        );
    }

    /// A real roll-cage flange: the plate with a clockwise elliptical tube slot.
    fn cage_flange() -> FlatPlateSpec {
        let design = crate::frame::build_frame(&crate::config::FrameConfig::default()).unwrap();
        let mut plate = design
            .flat_plates()
            .into_iter()
            .find(|p| p.weldment == crate::frame::WELDMENT_CAGE && !p.inner_polygons_in.is_empty())
            .expect("a roll-cage flange with a tube slot");
        plate.quantity = 1;
        plate
    }

    /// The plate with every slot scaled about its centre so its narrowest width is `width_mm`.
    fn with_slot_width(plate: &FlatPlateSpec, width_mm: f64) -> FlatPlateSpec {
        let mut out = plate.clone();
        for slot in &mut out.inner_polygons_in {
            let mm: Vec<[f64; 2]> = slot.iter().map(|p| [p[0] * MM_PER_IN, p[1] * MM_PER_IN]).collect();
            let k = width_mm / polygon_min_width(&mm).unwrap();
            let n = slot.len() as f64;
            let c = slot.iter().fold([0.0, 0.0], |c, p| [c[0] + p[0] / n, c[1] + p[1] / n]);
            for p in slot.iter_mut() {
                *p = [c[0] + (p[0] - c[0]) * k, c[1] + (p[1] - c[1]) * k];
            }
        }
        out
    }

    /// CAM-04: the elliptical slot of a real roll-cage flange goes through camlib in mill and
    /// laser mode as a clockwise interior loop; a slot the tool cannot enter is skipped
    /// (mill) or refused by camlib (laser) instead of being cut wrong.
    #[test]
    fn roll_cage_flange_slot_is_cut_and_narrow_slots_are_caught() {
        let plate = cage_flange();
        assert_eq!(plate.inner_polygons_in.len(), 1);
        let slot_in = &plate.inner_polygons_in[0];
        assert_eq!(slot_in.len(), 36);
        assert!(signed_area(slot_in) < 0.0, "frame.rs builds the slot clockwise");
        let slot_mm: Vec<[f64; 2]> = slot_in.iter().map(|p| [p[0] * MM_PER_IN, p[1] * MM_PER_IN]).collect();
        let minor = polygon_min_width(&slot_mm).unwrap();
        // The slot is a tube OD plus clearance across its minor axis.
        assert!(minor > 25.0 && minor < 40.0, "{minor}");
        // camlib prepares the region: one component, bolt holes + one polygonal CW hole.
        let region = plate_planar_region(&plate).unwrap();
        let comp = &region.components[0];
        assert_eq!(comp.holes.len(), plate.holes.len() + 1);
        let hole: Vec<[f64; 2]> = comp.holes.last().unwrap().vertices.iter().map(|v| [v[0], v[1]]).collect();
        assert_eq!(hole.len(), 36);
        assert!(signed_area(&hole) < 0.0 && comp.holes.last().unwrap().vertices.iter().all(|v| v[2] == 0.0));
        region.prepare(Default::default()).unwrap();

        let (cx, cy) = (
            slot_mm.iter().map(|p| p[0]).sum::<f64>() / 36.0,
            slot_mm.iter().map(|p| p[1]).sum::<f64>() / 36.0,
        );
        // Cut moves that lie strictly inside the slot's footprint on the sheet.
        let cuts_in_slot = |result: &CamJobResult, radius: f64| -> usize {
            let part = &result.placed_parts[0];
            let c = transform([cx, cy], part.rotation_deg, [part.x_mm, part.y_mm]);
            result
                .toolpath_segments
                .iter()
                .filter(|s| s.kind == "cut" && (s.to_mm[0] - c[0]).hypot(s.to_mm[1] - c[1]) < radius)
                .count()
        };

        // Cut moves that end within `reach` of the slot's own boundary on the sheet (the
        // kerf / cutter-radius offset path of that one loop).
        let cuts_on_slot = |result: &CamJobResult, reach: f64| -> usize {
            let part = &result.placed_parts[0];
            let placed: Vec<[f64; 2]> =
                slot_mm.iter().map(|p| transform(*p, part.rotation_deg, [part.x_mm, part.y_mm])).collect();
            let near = |q: [f64; 2]| {
                (0..placed.len()).any(|i| {
                    let (a, b) = (placed[i], placed[(i + 1) % placed.len()]);
                    let (ex, ey) = (b[0] - a[0], b[1] - a[1]);
                    let t = (((q[0] - a[0]) * ex + (q[1] - a[1]) * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
                    (q[0] - a[0] - t * ex).hypot(q[1] - a[1] - t * ey) <= reach
                })
            };
            result
                .toolpath_segments
                .iter()
                .filter(|s| s.kind == "cut" && near([s.to_mm[0], s.to_mm[1]]))
                .count()
        };

        // ---- Mill: the slot is an inside contour the 6.35 mm tool can enter.
        let mill = small_sheet(CamProcess::Mill, ControllerDialect::LinuxCncMill);
        let result = run_cam_job(std::slice::from_ref(&plate), &mill).unwrap();
        assert_released(&result);
        assert_eq!(result.findings["skipped_cutouts"], json!([]));
        assert!(cuts_in_slot(&result, minor / 2.0) > 36, "the slot was not milled");
        // The cutter centre runs one tool radius inside the slot boundary, all the way round.
        assert!(cuts_on_slot(&result, 6.35 / 2.0 + 0.05) >= 36, "the slot was not milled");
        assert!((lowest_z(&result) - MILL_PROTECTIVE_SKIN_MM).abs() < 1e-6);

        // ---- Laser: outline + bolt holes + slot, one pierce each.
        let laser = small_sheet(CamProcess::Laser, ControllerDialect::GrblLaser);
        let result = run_cam_job(std::slice::from_ref(&plate), &laser).unwrap();
        assert_released(&result);
        assert_eq!(count(&result, "pierce"), 1 + plate.holes.len() + 1);
        // The beam runs half a kerf inside the slot boundary, all the way round.
        let on_slot = cuts_on_slot(&result, 0.3 / 2.0 + 0.05);
        assert!(on_slot >= 36, "the slot was not laser cut ({on_slot} cut moves on it)");

        // ---- Mill, slot narrower than tool + 0.2 mm: skipped and reported, never cut.
        for width in [5.0, 6.35, 6.5] {
            let narrow = with_slot_width(&plate, width);
            let result = run_cam_job(&[narrow], &mill).unwrap();
            assert_released(&result);
            let skipped = result.findings["skipped_cutouts"].as_array().unwrap();
            assert_eq!(skipped.len(), 1, "{width} mm slot");
            assert_eq!(skipped[0]["plate_id"], plate.id.as_str());
            assert!((skipped[0]["min_width_mm"].as_f64().unwrap() - width).abs() < 1e-6);
            assert!(skipped[0]["reason"].as_str().unwrap().contains("needs at least 6.55 mm"));
            assert!(result.notes.iter().any(|n| n.contains("1 polygonal cutout(s) are narrower") && n.contains("NOT machined")));
            assert_eq!(cuts_in_slot(&result, 3.0), 0, "{width} mm slot was cut");
        }
        // Just wide enough: milled, not skipped.
        let fits = with_slot_width(&plate, 7.0);
        let result = run_cam_job(&[fits], &mill).unwrap();
        assert_released(&result);
        assert_eq!(result.findings["skipped_cutouts"], json!([]));
        assert!(cuts_in_slot(&result, 3.5) > 0);

        // ---- Laser, slot narrower than the kerf: camlib refuses; no program is invented.
        let narrow = with_slot_width(&plate, 0.2);
        let result = run_cam_job(&[narrow], &laser).unwrap();
        assert!(!result.released && !result.ok && result.gcode.is_none(), "{:#?}", result.notes);
        assert!(result.toolpath_segments.is_empty());
    }

    #[test]
    fn mill_grbl_haas_and_centroid_jobs_are_released() {
        let plates = [flange("flange_a", 1)];
        for controller in [
            ControllerDialect::GrblMill,
            ControllerDialect::HaasNgc,
            ControllerDialect::CentroidMill,
        ] {
            let cfg = small_sheet(CamProcess::Mill, controller);
            let result = run_cam_job(&plates, &cfg).unwrap();
            assert_released(&result);
            let gcode = result.gcode.as_deref().unwrap();
            assert!(count(&result, "cut") > 0 && count(&result, "rapid") > 0, "{controller:?}");
            match controller {
                ControllerDialect::HaasNgc => {
                    assert!(gcode.starts_with("%\nO1000\n("), "{}", &gcode[..80]);
                    assert!(gcode.trim_end().ends_with("M30\n%"));
                }
                ControllerDialect::GrblMill => {
                    assert_eq!(gcode.matches("(G43 H1 omitted for GRBL").count(), 1);
                    assert!(!gcode.lines().any(|l| classify_length_block(l) != LengthBlock::None));
                    assert!(header_text(gcode).contains("POST-EDITED AFTER CAMLIB DECODE VERIFICATION"));
                    assert!(!header_text(gcode).contains("posted and decode-verified by camlib"));
                    assert!(gcode.lines().all(|l| l.len() <= 79), "line too long for GRBL");
                }
                _ => assert!(gcode.starts_with("; SETUP: G54 Z0 = SHEET UNDERSIDE")),
            }
            assert_setup_is_first(gcode, controller);
            assert!(header_text(gcode).contains("MILL FLOOR = +0.15mm PROTECTIVE SKIN"), "{controller:?}");
            assert!((lowest_z(&result) - MILL_PROTECTIVE_SKIN_MM).abs() < 1e-6, "{controller:?}");
        }
    }

    #[test]
    fn oversized_parts_are_reported_unplaced_not_panicked() {
        // Three flanges on a 5" sheet: one fits, the rest are reported.
        let plates = [flange("flange_a", 3)];
        let cfg = CamJobConfig {
            sheet_width_in: 5.0,
            sheet_height_in: 5.0,
            ..CamJobConfig::default()
        };
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_released(&result);
        assert_eq!(result.placed_parts.len(), 1);
        assert_eq!(result.unplaced_parts, vec!["flange_a x2".to_string()]);
        // A sheet smaller than the part: nothing placed, nothing posted, nothing invented.
        let tiny = CamJobConfig {
            sheet_width_in: 2.0,
            sheet_height_in: 2.0,
            ..CamJobConfig::default()
        };
        let result = run_cam_job(&plates, &tiny).unwrap();
        assert!(!result.released && !result.ok);
        assert!(result.gcode.is_none());
        assert!(result.placed_parts.is_empty() && result.toolpath_segments.is_empty());
        assert_eq!(result.unplaced_parts, vec!["flange_a x3".to_string()]);
    }

    #[test]
    fn camlib_refusal_is_reported_without_gcode() {
        // Without accepting the unchecked machine, camlib withholds the program.
        let plates = [flange("flange_a", 1)];
        let cfg = CamJobConfig {
            accept_unchecked_machine: false,
            ..small_sheet(CamProcess::Laser, ControllerDialect::GrblLaser)
        };
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert!(!result.released && !result.ok);
        assert!(result.gcode.is_none());
        assert!(result.toolpath_segments.is_empty());
        assert_eq!(
            result.findings["camlib"]["refused"]["statuses"],
            json!(["unchecked_machine"])
        );
        assert!(result.notes.iter().any(|n| n.contains("export refused")));
        assert_eq!(result.placed_parts.len(), 1);
    }

    #[test]
    fn a_planning_failure_is_camlibs_error_not_fabricated_gcode() {
        // A slot narrower than the plasma kerf cannot be cut: camlib says so.
        let mut plate = flange("slotted", 1);
        plate.inner_polygons_in = vec![vec![[1.0, 1.49], [2.0, 1.49], [2.0, 1.51], [1.0, 1.51]]];
        let cfg = small_sheet(CamProcess::Plasma, ControllerDialect::LinuxCncQtPlasmaC);
        let result = run_cam_job(&[plate], &cfg).unwrap();
        assert!(!result.released && result.gcode.is_none());
        assert!(result.toolpath_segments.is_empty());
        let error = result.findings["error"].as_str().expect("camlib error");
        assert!(error.contains("kerf") || error.contains("hole"), "{error}");
        assert!(result.notes.iter().any(|n| n.contains(error)));
    }

    #[test]
    fn sheet_group_filters_plates_and_bad_input_is_a_clear_error() {
        let mut cover = flange("cover_a", 1);
        cover.sheet_group = "0.120_a36".into();
        cover.thickness_in = 0.12;
        let plates = [flange("flange_a", 1), cover];
        let mut cfg = small_sheet(CamProcess::Laser, ControllerDialect::GrblLaser);
        cfg.sheet_group = "0.120_a36".into();
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_released(&result);
        assert_eq!(result.placed_parts.len(), 1);
        assert_eq!(result.placed_parts[0].plate_id, "cover_a");
        // A plate id selects that plate.
        cfg.sheet_group = "flange_a".into();
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_eq!(result.placed_parts[0].plate_id, "flange_a");
        // "all" with two thicknesses cuts one thickness and sets the other aside.
        cfg.sheet_group = "all".into();
        let result = run_cam_job(&plates, &cfg).unwrap();
        assert_released(&result);
        assert_eq!(result.placed_parts.len(), 1);
        assert_eq!(result.unplaced_parts.len(), 1);
        assert!(result.notes.iter().any(|n| n.contains("mixes 2 sheet thicknesses")));
        // Unknown group, no plates, mismatched controller.
        cfg.sheet_group = "nope".into();
        let error = run_cam_job(&plates, &cfg).unwrap_err().to_string();
        assert!(error.contains("matches no plate") && error.contains("0.188_a36"), "{error}");
        assert!(run_cam_job(&[], &CamJobConfig::default()).is_err());
        let wrong = CamJobConfig {
            process: CamProcess::Mill,
            ..CamJobConfig::default()
        };
        let error = run_cam_job(&plates, &wrong).unwrap_err().to_string();
        assert!(error.contains("cannot post process"), "{error}");
    }

    #[test]
    fn toolpath_parser_samples_arcs_and_labels_moves() {
        let ctx = ParseContext {
            start_mm: [0.0, 0.0, 5.0],
            thermal: true,
            beam_on: "M3",
            beam_off: "M5",
            lead_in_len: 2.0,
            lead_out_len: 1.0,
            top_z: 3.0,
            traverse_feed: None,
        };
        let program = "G21\nG90\n(comment X99)\nG0 X10 Y0\nM3 S1\nG1 X12 F1000\nG3 X12 Y0 I5 J0\nG1 X12 Y-1\nM5\nG0 X0 Y0\nM2\n";
        let segs = parse_toolpath(program, &ctx);
        assert_eq!(segs[0].kind, "rapid");
        assert_eq!(segs[0].to_mm, [10.0, 0.0, 5.0]);
        assert_eq!(segs[1].kind, "pierce");
        assert_eq!(segs[2].kind, "lead");
        assert_eq!(segs.last().unwrap().kind, "rapid");
        assert_eq!(segs[segs.len() - 2].kind, "lead");
        // The full circle of radius 5 about (17, 0) is sampled and closes on its start.
        let arc: Vec<&ToolpathSeg> = segs.iter().filter(|s| s.kind == "cut").collect();
        assert!(arc.len() >= 16, "{}", arc.len());
        let length: f64 = arc
            .iter()
            .map(|s| (s.to_mm[0] - s.from_mm[0]).hypot(s.to_mm[1] - s.from_mm[1]))
            .sum();
        assert!((length - TAU * 5.0).abs() < 0.05, "{length}");
        for s in &arc {
            assert!(((s.to_mm[0] - 17.0).hypot(s.to_mm[1]) - 5.0).abs() < 1e-9);
        }
        assert_eq!(arc.last().unwrap().to_mm, [12.0, 0.0, 5.0]);
        // Mill: plunges, cuts below the top, traverses above it, a helix sampled in Z.
        let mill = ParseContext {
            thermal: false,
            traverse_feed: Some(5000.0),
            ..ctx
        };
        let program = "G1 X5 Y5 F5000\nG1 Z3 F100\nG2 X5 Y5 Z1 I2 J0 F300\nG1 X8 F300\nG0 Z5\n";
        let kinds: Vec<String> = parse_toolpath(program, &mill).into_iter().map(|s| s.kind).collect();
        assert_eq!(kinds[0], "rapid");
        assert_eq!(kinds[1], "plunge");
        assert!(kinds[2..kinds.len() - 1].iter().all(|k| k == "cut"));
        assert_eq!(kinds.last().unwrap(), "rapid");
    }

    /// `cargo test dump_programs -- --ignored --nocapture` prints every controller's program.
    #[test]
    #[ignore]
    fn dump_programs() {
        let plates = [flange("flange_a", 1)];
        for (process, controller) in [
            (CamProcess::Laser, ControllerDialect::GrblLaser),
            (CamProcess::Plasma, ControllerDialect::LinuxCncQtPlasmaC),
            (CamProcess::Plasma, ControllerDialect::CentroidPlasma),
            (CamProcess::Mill, ControllerDialect::GrblMill),
            (CamProcess::Mill, ControllerDialect::LinuxCncMill),
            (CamProcess::Mill, ControllerDialect::HaasNgc),
            (CamProcess::Mill, ControllerDialect::CentroidMill),
        ] {
            let started = std::time::Instant::now();
            let result = run_cam_job(&plates, &small_sheet(process, controller)).unwrap();
            let gcode = result.gcode.clone().unwrap_or_default();
            let lines: Vec<&str> = gcode.lines().collect();
            println!("==== {controller:?}: {} lines, {} motions, {:?}", result.lines, result.motions, started.elapsed());
            for l in lines.iter().take(95) {
                println!("{l}");
            }
            println!("...");
            for l in lines.iter().rev().take(8).rev() {
                println!("{l}");
            }
            for n in &result.notes {
                println!("NOTE: {n}");
            }
        }
    }
}
