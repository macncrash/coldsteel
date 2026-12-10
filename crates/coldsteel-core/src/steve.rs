//! STEVEcad (`stevecad.studio`) parametric B-rep CAD & ASME/ISO engineering drawing exporter.
//!
//! Emits genuine STEVEcad Python code using analytic CadQuery/OpenCascade B-rep primitives
//! (hollow annular swept tubes with exact line + circular rotary-draw bend arcs, solid extruded
//! laser-cut flanges with bolt holes, optional belly pan) and `steve.drawing.Drawing` sheets
//! (ANSI D with `[mm]` dual units, orthographic + isometric views, title block, BOM, balloons,
//! and fabrication/YBC bend notes).
//!
//! Two output shapes are provided:
//! - [`export_steve_project`] — a multi-component STEVEcad `Design` (`params.py`, `frame_data.py`,
//!   `tube_builder.py`, `components/*.py`, `main.py`), ready for STEVEcad (`kind="design"`) with
//!   assembly BOM, item balloons, per-weldment drawing sheets, STEP export, and CalculiX FEA.
//! - [`export_steve_single_file`] — a self-contained single-file STEVEcad `Model` (`kind="part"`)
//!   with an embedded assembly drawing sheet, convenient for single-file copy/paste or local
//!   CadQuery builds.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as IoWrite;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::dfm::DfmReport;
use crate::frame::{BentRunDef, CoverDef, FlangeInstance, FrameDesign, WELDMENT_CAGE, WELDMENT_MAIN};
use crate::geometry::{compute_run_path, vadd, vdist, vscale, vsub, vunit};

const MM_PER_IN: f64 = 25.4;

/// A complete multi-file STEVEcad `Design` project (`path -> python source`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SteveProject {
    /// Design title suitable for `write_design(name=...)`.
    pub design_name: String,
    /// Relative file paths inside the STEVEcad design document (`main.py`, `params.py`, ...).
    pub files: BTreeMap<String, String>,
}

/// Map a ColdSteel material key to a verified built-in STEVEcad material library ID.
/// Steel alloys share 7.85 g/cm^3 density; the exact ASTM/AMS tube spec is printed in the
/// drawing title block and fabrication notes.
fn steve_tube_material_id(material_key: &str) -> &'static str {
    match material_key {
        "6061_t6" => "aluminum-6061-t6",
        _ => "steel-a36",
    }
}

fn steve_sheet_material_id(is_aluminum: bool) -> &'static str {
    if is_aluminum {
        "aluminum-6061-t6"
    } else {
        "steel-a36"
    }
}

fn py_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

fn py_pt_mm(p_in: [f64; 3]) -> String {
    format!(
        "({:.3}, {:.3}, {:.3})",
        p_in[0] * MM_PER_IN,
        p_in[1] * MM_PER_IN,
        p_in[2] * MM_PER_IN
    )
}

fn py_vec3(v: [f64; 3]) -> String {
    format!("({:.6}, {:.6}, {:.6})", v[0], v[1], v[2])
}

/// Serialize one physical tube run into exact analytic line + 3-point arc segments (mm).
fn emit_tube_run_entry(out: &mut String, run: &BentRunDef) {
    let path = compute_run_path(&run.points, run.clr_in, 8);
    let mut segs: Vec<String> = Vec::new();
    if path.bends.is_empty() {
        if run.points.len() >= 2 && vdist(run.points[0], run.points[run.points.len() - 1]) > 1e-4 {
            segs.push(format!(
                "(\"line\", {}, {})",
                py_pt_mm(run.points[0]),
                py_pt_mm(run.points[run.points.len() - 1])
            ));
        }
    } else {
        let mut cursor = run.points[0];
        for bend in &path.bends {
            if vdist(cursor, bend.tangent_start) > 1e-4 {
                segs.push(format!(
                    "(\"line\", {}, {})",
                    py_pt_mm(cursor),
                    py_pt_mm(bend.tangent_start)
                ));
            }
            let chord_mid = vscale(vadd(bend.tangent_start, bend.tangent_end), 0.5);
            let radial = vsub(chord_mid, bend.center);
            let r_len = (radial[0] * radial[0] + radial[1] * radial[1] + radial[2] * radial[2]).sqrt();
            if r_len > 1e-6 && vdist(bend.tangent_start, bend.tangent_end) > 1e-4 {
                let arc_mid = vadd(bend.center, vscale(vunit(radial), bend.effective_clr_in));
                segs.push(format!(
                    "(\"arc\", {}, {}, {})",
                    py_pt_mm(bend.tangent_start),
                    py_pt_mm(arc_mid),
                    py_pt_mm(bend.tangent_end)
                ));
            } else if vdist(bend.tangent_start, bend.tangent_end) > 1e-4 {
                segs.push(format!(
                    "(\"line\", {}, {})",
                    py_pt_mm(bend.tangent_start),
                    py_pt_mm(bend.tangent_end)
                ));
            }
            cursor = bend.tangent_end;
        }
        let end_pt = run.points[run.points.len() - 1];
        if vdist(cursor, end_pt) > 1e-4 {
            segs.push(format!("(\"line\", {}, {})", py_pt_mm(cursor), py_pt_mm(end_pt)));
        }
    }
    let _ = writeln!(
        out,
        "    {{\"id\": {}, \"od_mm\": {:.3}, \"wall_mm\": {:.3}, \"segments\": [{}]}},",
        py_str(&run.id),
        run.od_in * MM_PER_IN,
        run.wall_in * MM_PER_IN,
        segs.join(", ")
    );
}

fn emit_flange_entry(out: &mut String, f: &FlangeInstance) {
    let base_origin = vadd(f.center, vscale(f.normal, f.offset_lo));
    let _ = writeln!(
        out,
        "    {{\"id\": {}, \"origin_mm\": {}, \"normal\": {}, \"u\": {}, \"size_mm\": {:.3}, \"thickness_mm\": {:.3}, \"bolt_offset_mm\": {:.3}, \"bolt_dia_mm\": {:.3}, \"bore_dia_mm\": {:.3}, \"tilt_deg\": {:.3}}},",
        py_str(&f.id),
        py_pt_mm(base_origin),
        py_vec3(f.normal),
        py_vec3(f.u),
        f.size_in * MM_PER_IN,
        f.thickness_in * MM_PER_IN,
        f.bolt_offset_in * MM_PER_IN,
        f.bolt_hole_dia_in * MM_PER_IN,
        (f.tube_od_in + 0.030) * MM_PER_IN,
        f.tilt_deg
    );
}

fn emit_cover_entry(out: &mut String, c: &CoverDef) {
    let z_bot_mm = (c.z_top_in - c.thickness_in) * MM_PER_IN;
    let _ = writeln!(out, "    {{");
    let _ = writeln!(out, "        \"id\": {},", py_str(&c.id));
    let _ = writeln!(out, "        \"name\": {},", py_str(&c.name));
    let _ = writeln!(out, "        \"z_bot_mm\": {:.3},", z_bot_mm);
    let _ = writeln!(out, "        \"thickness_mm\": {:.3},", c.thickness_in * MM_PER_IN);
    let _ = writeln!(out, "        \"polygon_mm\": [");
    for p in &c.polygon_in {
        let _ = writeln!(out, "            ({:.3}, {:.3}),", p[0] * MM_PER_IN, p[1] * MM_PER_IN);
    }
    let _ = writeln!(out, "        ],");
    let _ = writeln!(out, "        \"holes_mm\": [");
    for h in &c.holes {
        let _ = writeln!(
            out,
            "            ({:.3}, {:.3}, {:.3}),",
            h.x_in * MM_PER_IN,
            h.y_in * MM_PER_IN,
            h.diameter_in * MM_PER_IN
        );
    }
    let _ = writeln!(out, "        ],");
    let _ = writeln!(out, "    }},");
}

fn build_params_py(design: &FrameDesign) -> String {
    let cfg = &design.config;
    let mat = &design.material;
    format!(
        r#""""Parametric dimensions for {name} (mm, converted from ColdSteel inch design)."""

wheelbase_length_mm = {wb:.3}  # mm Wheelbase (rear axle X=0 to front axle)
wheelbase_width_mm = {tw:.3}  # mm Track width (wheel center to center)
cockpit_half_width_mm = {yc:.3}  # mm Cockpit half-width centerline to rail
beltline_height_mm = {zm:.3}  # mm Upper beltline rail elevation
dash_height_mm = {zd:.3}  # mm Dash hoop crown elevation
roll_cage_height_mm = {zc:.3}  # mm Main roll hoop top elevation
primary_od_mm = {pod:.3}  # mm Primary tube outer diameter
primary_wall_mm = {pwall:.3}  # mm Primary tube wall thickness
primary_clr_mm = {pclr:.3}  # mm Primary rotary-draw centerline bend radius
secondary_od_mm = {sod:.3}  # mm Secondary tube outer diameter
secondary_wall_mm = {swall:.3}  # mm Secondary tube wall thickness
flange_thickness_mm = {fthk:.3}  # mm Structural weld-on flange thickness
"#,
        name = design.name,
        wb = cfg.wheelbase_length * MM_PER_IN,
        tw = cfg.wheelbase_width * MM_PER_IN,
        yc = cfg.cockpit_half_width() * MM_PER_IN,
        zm = cfg.beltline_height() * MM_PER_IN,
        zd = cfg.dash_height() * MM_PER_IN,
        zc = cfg.roll_cage_height() * MM_PER_IN,
        pod = mat.primary_od_in * MM_PER_IN,
        pwall = mat.primary_wall_in * MM_PER_IN,
        pclr = mat.primary_clr_in * MM_PER_IN,
        sod = mat.secondary_od_in * MM_PER_IN,
        swall = mat.secondary_wall_in * MM_PER_IN,
        fthk = mat.flange_thickness_in * MM_PER_IN,
    )
}

fn build_tube_builder_py() -> String {
    r#""""Analytic CadQuery/OpenCascade B-rep builders for ColdSteel tubes, flanges and covers."""

import math
import cadquery as cq


def _vsub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def _vnorm(v):
    return math.sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2])


def _vunit(v):
    n = _vnorm(v)
    return (v[0] / n, v[1] / n, v[2] / n) if n > 1e-9 else (1.0, 0.0, 0.0)


def _ortho_xdir(normal):
    ref = (0.0, 0.0, 1.0) if abs(normal[2]) < 0.9 else (1.0, 0.0, 0.0)
    cx = ref[1] * normal[2] - ref[2] * normal[1]
    cy = ref[2] * normal[0] - ref[0] * normal[2]
    cz = ref[0] * normal[1] - ref[1] * normal[0]
    return _vunit((cx, cy, cz))


def build_tube_solid(run):
    """Build a true hollow B-rep tube solid (analytic cylinder or swept line+arc bend run)."""
    segs = run["segments"]
    if not segs:
        return None
    r_out = run["od_mm"] / 2.0
    r_in = max(0.5, r_out - run["wall_mm"])

    # Fast path for straight single-segment tubes: exact hollow cylinder extrusion.
    if len(segs) == 1 and segs[0][0] == "line":
        p0, p1 = segs[0][1], segs[0][2]
        dv = _vsub(p1, p0)
        length = _vnorm(dv)
        if length < 1e-3:
            return None
        normal = _vunit(dv)
        plane = cq.Plane(origin=cq.Vector(*p0), xDir=cq.Vector(*_ortho_xdir(normal)), normal=cq.Vector(*normal))
        return cq.Workplane(plane).circle(r_out).circle(r_in).extrude(length).val()

    # Multi-segment CNC-bent tube: exact tangent lines + 3-point circular bend arcs.
    edges = []
    start_pt = None
    start_dir = None
    for seg in segs:
        kind = seg[0]
        if kind == "line":
            p0, p1 = seg[1], seg[2]
            if _vnorm(_vsub(p1, p0)) < 1e-3:
                continue
            if start_pt is None:
                start_pt = p0
                start_dir = _vunit(_vsub(p1, p0))
            edges.append(cq.Edge.makeLine(cq.Vector(*p0), cq.Vector(*p1)))
        elif kind == "arc":
            p0, pm, p1 = seg[1], seg[2], seg[3]
            if _vnorm(_vsub(p1, p0)) < 1e-3:
                continue
            edge = cq.Edge.makeThreePointArc(cq.Vector(*p0), cq.Vector(*pm), cq.Vector(*p1))
            if start_pt is None:
                start_pt = p0
                t = edge.tangentAt(0.0)
                start_dir = _vunit((t.x, t.y, t.z))
            edges.append(edge)

    if not edges or start_pt is None or start_dir is None:
        return None

    wire = cq.Wire.assembleEdges(edges)
    plane = cq.Plane(origin=cq.Vector(*start_pt), xDir=cq.Vector(*_ortho_xdir(start_dir)), normal=cq.Vector(*start_dir))
    return cq.Workplane(plane).circle(r_out).circle(r_in).sweep(wire, isFrenet=False).val()


def build_flange_solid(spec):
    """Build a solid extruded flange plate with chamfered corners, 4 bolt holes, and center bore."""
    half = spec["size_mm"] / 2.0
    ch = min(half * 0.28, 8.0)
    pts = [
        (-half + ch, -half),
        (half - ch, -half),
        (half, -half + ch),
        (half, half - ch),
        (half - ch, half),
        (-half + ch, half),
        (-half, half - ch),
        (-half, -half + ch),
    ]
    bo = spec["bolt_offset_mm"]
    br = spec["bolt_dia_mm"] / 2.0
    plane = cq.Plane(
        origin=cq.Vector(*spec["origin_mm"]),
        xDir=cq.Vector(*spec["u"]),
        normal=cq.Vector(*spec["normal"]),
    )
    wp = cq.Workplane(plane).polyline(pts).close()
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            wp = wp.moveTo(sx * bo, sy * bo).circle(br)
    # Center locating bore (elliptical slot when tube meets plate at an angle).
    bore_r = spec["bore_dia_mm"] / 2.0
    tilt_rad = math.radians(min(abs(spec["tilt_deg"]), 72.0))
    cos_t = max(0.3, math.cos(tilt_rad))
    major_r = min(half - 3.0, bore_r / cos_t)
    minor_r = min(half - 3.0, bore_r)
    if minor_r > 1.0:
        if abs(major_r - minor_r) < 0.2:
            wp = wp.moveTo(0.0, 0.0).circle(minor_r)
        else:
            wp = wp.moveTo(0.0, 0.0).ellipse(major_r, minor_r)
    return wp.extrude(spec["thickness_mm"]).val()


def build_cover_solid(spec):
    """Build a solid extruded sheet-metal belly pan cover with mounting holes."""
    poly = spec["polygon_mm"]
    if len(poly) < 3:
        return None
    wp = cq.Workplane("XY").workplane(offset=spec["z_bot_mm"]).polyline(poly).close()
    for hx, hy, dia in spec["holes_mm"]:
        if dia > 0.5:
            wp = wp.moveTo(hx, hy).circle(dia / 2.0)
    return wp.extrude(spec["thickness_mm"]).val()


def build_compound(solids):
    valid = [s for s in solids if s is not None]
    return cq.Compound.makeCompound(valid)
"#
    .to_string()
}

fn build_frame_data_py(design: &FrameDesign) -> String {
    let mut out = String::with_capacity(32_768);
    let _ = writeln!(
        out,
        "\"\"\"Exact tube, flange and cover geometry tables exported by ColdSteel (units: mm).\"\"\"\n"
    );

    let runs = design.fab_runs();
    let _ = writeln!(out, "MAIN_CHASSIS_TUBES = [");
    for run in &runs {
        if run.weldment != WELDMENT_CAGE {
            emit_tube_run_entry(&mut out, run);
        }
    }
    let _ = writeln!(out, "]\n");

    let _ = writeln!(out, "ROLL_CAGE_TUBES = [");
    for run in &runs {
        if run.weldment == WELDMENT_CAGE {
            emit_tube_run_entry(&mut out, run);
        }
    }
    let _ = writeln!(out, "]\n");

    let _ = writeln!(out, "FLANGE_INSTANCES = [");
    for f in design.flange_instances() {
        emit_flange_entry(&mut out, &f);
    }
    let _ = writeln!(out, "]\n");

    let _ = writeln!(out, "COVERS = [");
    for c in design.covers.values() {
        emit_cover_entry(&mut out, c);
    }
    let _ = writeln!(out, "]");
    out
}

fn drawing_notes_list(design: &FrameDesign, dfm: &DfmReport) -> Vec<String> {
    let mat = &design.material;
    let mut notes = vec![
        format!(
            "PRIMARY TUBE: {} ({}) {:.3}\" OD x {:.3}\" WALL, CLR {:.2}\".",
            mat.tube_alloy, mat.tube_spec, mat.primary_od_in, mat.primary_wall_in, mat.primary_clr_in
        ),
        format!(
            "SECONDARY TUBE: {} ({}) {:.3}\" OD x {:.3}\" WALL, CLR {:.2}\".",
            mat.tube_alloy, mat.tube_spec, mat.secondary_od_in, mat.secondary_wall_in, mat.secondary_clr_in
        ),
        format!(
            "FLANGE PLATE: {} ({}) {:.3}\" STRUCTURAL / {:.3}\" LIGHT.",
            mat.sheet_alloy, mat.sheet_spec, mat.flange_thickness_in, mat.light_flange_thickness_in
        ),
        format!(
            "TOTAL MASS (TUBE+PLATE): {:.1} LB; STOCK TUBE: {:.1} IN ({:.1} FT); {} TUBES, {} FLANGES.",
            dfm.total_weight_lb,
            dfm.total_stock_length_in,
            dfm.total_stock_length_in / 12.0,
            dfm.tube_count,
            dfm.flange_count
        ),
        "YBC BEND SIGN: LOAD AT START XYZ, FEED +L; +B = RIGHT-HAND ABOUT +L; C = FINISHED ANGLE (APPLY SPRINGBACK).".to_string(),
        "UNLESS OTHERWISE SPECIFIED: WELD PER AWS D1.1/D1.3; DEBURR ALL LASER EDGES; REMOVE WELD SPATTER.".to_string(),
        "COORDINATE DATUM: +X FORWARD (X=0 REAR AXLE), +Y LEFT (Y=0 CL), +Z UP (Z=0 LOWER RAIL BOTTOM).".to_string(),
    ];
    if mat.is_aluminum {
        notes.push(
            "ALUMINUM 6061-T6 WARNING: FORM BENDS IN T4/O AND POST-WELD HEAT TREAT; HAZ DROPS TO ~T4.".to_string(),
        );
    }
    notes
}

fn format_py_notes(notes: &[String]) -> String {
    let mut s = String::from("[\n");
    for n in notes {
        let _ = writeln!(s, "        {},", py_str(n));
    }
    s.push_str("    ]");
    s
}

/// Export a complete multi-component STEVEcad `Design` project (`kind="design"`).
pub fn export_steve_project(design: &FrameDesign, dfm: &DfmReport) -> SteveProject {
    let mut files = BTreeMap::new();
    let tube_mat = steve_tube_material_id(&design.material.key);
    let sheet_mat = steve_sheet_material_id(design.material.is_aluminum);
    let has_cage = design.config.include_roll_cage
        && design.fab_runs().iter().any(|r| r.weldment == WELDMENT_CAGE);
    let has_belly = !design.covers.is_empty();

    files.insert("params.py".into(), build_params_py(design));
    files.insert("tube_builder.py".into(), build_tube_builder_py());
    files.insert("frame_data.py".into(), build_frame_data_py(design));

    // Component 1: Main Chassis Weldment
    files.insert(
        "components/main_chassis.py".into(),
        format!(
            r##""""Main Chassis Weldment (hollow B-rep CNC-bent & straight tubes)."""

from steve import Component
from frame_data import MAIN_CHASSIS_TUBES
from tube_builder import build_compound, build_tube_solid

main_chassis = Component("main_chassis", name={wname})
_solids = [build_tube_solid(run) for run in MAIN_CHASSIS_TUBES]
main_chassis.add("main_chassis_tubes", build_compound(_solids), name="Main Chassis Tubes")
main_chassis.material({mat}, finish="powder-coated", color="#38bdf8")
"##,
            wname = py_str(WELDMENT_MAIN),
            mat = py_str(tube_mat),
        ),
    );

    // Component 2: Removable 6-Point Roll Cage Weldment (optional)
    if has_cage {
        files.insert(
            "components/roll_cage.py".into(),
            format!(
                r##""""Removable 6-Point Roll Cage Weldment (bolts onto chassis via 6x 4-bolt flanges)."""

from steve import Component
from frame_data import ROLL_CAGE_TUBES
from tube_builder import build_compound, build_tube_solid

roll_cage = Component("roll_cage", name={wname})
_solids = [build_tube_solid(run) for run in ROLL_CAGE_TUBES]
roll_cage.add("roll_cage_tubes", build_compound(_solids), name="Roll Cage Tubes")
roll_cage.material({mat}, finish="powder-coated", color="#f97316")
"##,
                wname = py_str(WELDMENT_CAGE),
                mat = py_str(tube_mat),
            ),
        );
    }

    // Component 3: Laser-Cut Steel Flanges
    files.insert(
        "components/flanges.py".into(),
        format!(
            r##""""Laser-cut weld-on structural mounting flanges (motor, suspension, steering, seat, roll cage)."""

from steve import Component
from frame_data import FLANGE_INSTANCES
from tube_builder import build_compound, build_flange_solid

flanges = Component("flanges", name="Laser-Cut Mounting Flanges")
_solids = [build_flange_solid(f) for f in FLANGE_INSTANCES]
flanges.add("flange_plates", build_compound(_solids), name="Flange Plates")
flanges.material({mat}, finish="mill", color="#eab308")
"##,
            mat = py_str(sheet_mat),
        ),
    );

    // Component 4: Optional Belly Pan Skid Plate
    if has_belly {
        files.insert(
            "components/belly_pan.py".into(),
            format!(
                r##""""Optional laser-cut floor belly pan skid plate."""

from steve import Component
from frame_data import COVERS
from tube_builder import build_compound, build_cover_solid

belly_pan = Component("belly_pan", name="Belly Pan Skid Plate")
_solids = [build_cover_solid(c) for c in COVERS]
belly_pan.add("belly_pan_plate", build_compound(_solids), name="Belly Pan Plate")
belly_pan.material({mat}, finish="mill", color="#64748b")
"##,
                mat = py_str(sheet_mat),
            ),
        );
    }

    // main.py: Assemble Design + Engineering Drawings (ANSI D with [mm] dual units)
    let notes = drawing_notes_list(design, dfm);
    let notes_py = format_py_notes(&notes);
    let mut main_py = String::with_capacity(4096);
    let _ = writeln!(
        main_py,
        "\"\"\"{} — Parametric B-rep Chassis & Engineering Drawings exported from ColdSteel.\n\nAttribution: Forked from Sloth-Kart (slothworks-studio/sloth-kart); CAM via camlib (stevecad/camlib).\n\"\"\"\n",
        design.name
    );
    let _ = writeln!(main_py, "from steve import Design");
    let _ = writeln!(main_py, "from steve.drawing import Drawing");
    let _ = writeln!(main_py, "from components.main_chassis import main_chassis");
    if has_cage {
        let _ = writeln!(main_py, "from components.roll_cage import roll_cage");
    }
    let _ = writeln!(main_py, "from components.flanges import flanges");
    if has_belly {
        let _ = writeln!(main_py, "from components.belly_pan import belly_pan");
    }
    let _ = writeln!(main_py, "\ndesign = Design()");
    let _ = writeln!(main_py, "design.add(main_chassis)");
    if has_cage {
        let _ = writeln!(main_py, "design.add(roll_cage)");
    }
    let _ = writeln!(main_py, "design.add(flanges)");
    if has_belly {
        let _ = writeln!(main_py, "design.add(belly_pan)");
    }
    let _ = writeln!(main_py, "result = design.result()\n");

    // Sheet 1: Complete Frame Assembly Drawing (ANSI D landscape, inches + [mm] dual units)
    let _ = writeln!(
        main_py,
        r#"Drawing(
    result,
    standard="ANSI",
    sheet="D",
    orientation="landscape",
    dual_units="mm",
    views=("front", "top", "right", "iso"),
    bom=True,
    balloons=True,
    title={title},
    fields={{
        "number": "CS-FRAME-001",
        "drawn_by": "ColdSteel",
        "material": {mat_label},
        "tolerances": "TUBE +/-0.030 IN | BEND +/-0.5 DEG | PLATE +/-0.005 IN",
    }},
    revisions=[
        {{"rev": "A", "description": "Initial ColdSteel parametric release", "date": "2026-12-09", "by": "ColdSteel"}},
    ],
    notes={notes},
)
"#,
        title = py_str(&format!("{} — General Assembly", design.name)),
        mat_label = py_str(&design.material.label),
        notes = notes_py,
    );

    // Sheet 2: Main Chassis Weldment
    let _ = writeln!(
        main_py,
        r#"Drawing(
    main_chassis,
    standard="ANSI",
    sheet="D",
    orientation="landscape",
    dual_units="mm",
    views=("front", "top", "right", "iso"),
    title={title},
    fields={{
        "number": "CS-CHASSIS-002",
        "drawn_by": "ColdSteel",
        "material": {mat_spec},
        "tolerances": "TUBE +/-0.030 IN | BEND +/-0.5 DEG",
    }},
    notes=[
        "WELDMENT: MAIN CHASSIS. REFER TO COLDSTEEL OTSF/RFQ YBC TABLE FOR CNC BENDER PROGRAM.",
        "VERIFY DIAGONAL SQUARENESS WITHIN +/-0.060 IN BEFORE FINAL TIG/MIG WELD-OUT.",
    ],
)
"#,
        title = py_str(&format!("{} — Main Chassis Weldment", design.name)),
        mat_spec = py_str(&format!("{} ({})", design.material.tube_alloy, design.material.tube_spec)),
    );

    // Sheet 3: Removable Roll Cage Weldment
    if has_cage {
        let _ = writeln!(
            main_py,
            r#"Drawing(
    roll_cage,
    standard="ANSI",
    sheet="D",
    orientation="landscape",
    dual_units="mm",
    views=("front", "top", "right", "iso"),
    title={title},
    fields={{
        "number": "CS-CAGE-003",
        "drawn_by": "ColdSteel",
        "material": {mat_spec},
        "tolerances": "TUBE +/-0.030 IN | BEND +/-0.5 DEG",
    }},
    notes=[
        "WELDMENT: REMOVABLE 6-POINT ROLL CAGE. MATES TO MAIN CHASSIS VIA 6x 4-BOLT (5/16) FLANGES.",
        "TACK-WELD CAGE BOLTED TO CHASSIS FIXTURE FLANGES TO CONTROL WELD DISTORTION.",
    ],
)
"#,
            title = py_str(&format!("{} — Removable Roll Cage Weldment", design.name)),
            mat_spec = py_str(&format!("{} ({})", design.material.tube_alloy, design.material.tube_spec)),
        );
    }

    files.insert("main.py".into(), main_py);

    SteveProject {
        design_name: format!("{} (STEVEcad)", design.name),
        files,
    }
}

/// Export a self-contained single-file STEVEcad `Model` (`kind="part"`) + `Drawing` script.
pub fn export_steve_single_file(design: &FrameDesign, dfm: &DfmReport) -> String {
    let tube_mat = steve_tube_material_id(&design.material.key);
    let sheet_mat = steve_sheet_material_id(design.material.is_aluminum);
    let notes = drawing_notes_list(design, dfm);
    let notes_py = format_py_notes(&notes);
    let has_cage = design.config.include_roll_cage
        && design.fab_runs().iter().any(|r| r.weldment == WELDMENT_CAGE);
    let has_belly = !design.covers.is_empty();

    let mut out = String::with_capacity(48_000);
    let _ = writeln!(
        out,
        "\"\"\"{} — Single-file STEVEcad Parametric B-Rep Model & Engineering Drawing.\n\nGenerated by ColdSteel (forked from Sloth-Kart; CAM via camlib).\nPaste directly into a STEVEcad Part document (`kind=\"part\"`) to generate analytic STEP + PDF/SVG/DXF drawings.\n\"\"\"\n",
        design.name
    );
    let _ = writeln!(out, "from steve import Model");
    let _ = writeln!(out, "from steve.drawing import Drawing\n");
    out.push_str(&build_params_py(design));
    out.push('\n');
    out.push_str(&build_tube_builder_py());
    out.push('\n');
    out.push_str(&build_frame_data_py(design));
    out.push('\n');

    let _ = writeln!(out, "model = Model()");
    let _ = writeln!(
        out,
        "model.add(\"main_chassis\", build_compound([build_tube_solid(r) for r in MAIN_CHASSIS_TUBES]), name=\"Main Chassis Tubes\")"
    );
    if has_cage {
        let _ = writeln!(
            out,
            "model.add(\"roll_cage\", build_compound([build_tube_solid(r) for r in ROLL_CAGE_TUBES]), name=\"Removable Roll Cage Tubes\")"
        );
    }
    let _ = writeln!(
        out,
        "model.add(\"flanges\", build_compound([build_flange_solid(f) for f in FLANGE_INSTANCES]), name=\"Laser-Cut Mounting Flanges\")"
    );
    if has_belly {
        let _ = writeln!(
            out,
            "model.add(\"belly_pan\", build_compound([build_cover_solid(c) for c in COVERS]), name=\"Belly Pan Skid Plate\")"
        );
    }
    let _ = writeln!(
        out,
        "model.material({}, bodies=[\"main_chassis\"], finish=\"powder-coated\", color=\"#38bdf8\")",
        py_str(tube_mat),
    );
    if has_cage {
        let _ = writeln!(
            out,
            "model.material({}, bodies=[\"roll_cage\"], finish=\"powder-coated\", color=\"#f97316\")",
            py_str(tube_mat)
        );
    }
    let _ = writeln!(
        out,
        "model.material({}, bodies=[\"flanges\"{}], finish=\"mill\", color=\"#eab308\")",
        py_str(sheet_mat),
        if has_belly { ", \"belly_pan\"" } else { "" }
    );
    let _ = writeln!(out, "result = model.result()\n");

    let _ = writeln!(
        out,
        r#"Drawing(
    result,
    standard="ANSI",
    sheet="D",
    orientation="landscape",
    dual_units="mm",
    views=("front", "top", "right", "iso"),
    title={title},
    fields={{
        "number": "CS-FRAME-001",
        "drawn_by": "ColdSteel",
        "material": {mat_label},
        "tolerances": "TUBE +/-0.030 IN | BEND +/-0.5 DEG | PLATE +/-0.005 IN",
    }},
    revisions=[
        {{"rev": "A", "description": "Initial ColdSteel parametric release", "date": "2026-12-09", "by": "ColdSteel"}},
    ],
    notes={notes},
)
"#,
        title = py_str(&format!("{} — Fabrication Drawing", design.name)),
        mat_label = py_str(&design.material.label),
        notes = notes_py,
    );

    out
}

/// Package the multi-component STEVEcad `Design` project as a downloadable `.zip`.
pub fn export_steve_project_zip(design: &FrameDesign, dfm: &DfmReport) -> anyhow::Result<Vec<u8>> {
    let proj = export_steve_project(design, dfm);
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (rel_path, content) in &proj.files {
            zip.start_file(format!("stevecad/{rel_path}"), opts)
                .with_context(|| format!("zip entry stevecad/{rel_path}"))?;
            zip.write_all(content.as_bytes())?;
        }
        zip.finish()?;
    }
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FrameConfig;
    use crate::dfm::analyze_dfm;
    use crate::frame::build_frame;

    #[test]
    fn steve_project_has_design_layout_and_drawings() {
        let cfg = FrameConfig::default();
        let design = build_frame(&cfg).unwrap();
        let dfm = analyze_dfm(&design);
        let proj = export_steve_project(&design, &dfm);

        for required in [
            "main.py",
            "params.py",
            "tube_builder.py",
            "frame_data.py",
            "components/main_chassis.py",
            "components/roll_cage.py",
            "components/flanges.py",
        ] {
            assert!(proj.files.contains_key(required), "missing {required}");
        }
        assert!(!proj.files.contains_key("components/belly_pan.py"));

        let main_py = &proj.files["main.py"];
        assert!(main_py.contains("from steve import Design"));
        assert!(main_py.contains("from steve.drawing import Drawing"));
        assert!(main_py.contains("standard=\"ANSI\""));
        assert!(main_py.contains("dual_units=\"mm\""));
        assert!(main_py.contains("bom=True"));
        assert!(main_py.contains("balloons=True"));

        let data_py = &proj.files["frame_data.py"];
        assert!(data_py.contains("(\"arc\","));
        assert!(data_py.contains("(\"line\","));
        assert!(data_py.contains("FLANGE_INSTANCES = ["));
    }

    #[test]
    fn steve_project_tracks_no_cage_belly_pan_and_aluminum() {
        let cfg = FrameConfig {
            material: "6061_t6".into(),
            include_roll_cage: false,
            include_belly_pan: true,
            ..FrameConfig::default()
        };
        let design = build_frame(&cfg).unwrap();
        let dfm = analyze_dfm(&design);
        let proj = export_steve_project(&design, &dfm);

        assert!(!proj.files.contains_key("components/roll_cage.py"));
        assert!(proj.files.contains_key("components/belly_pan.py"));
        assert!(proj.files["components/main_chassis.py"].contains("aluminum-6061-t6"));
        assert!(proj.files["main.py"].contains("ALUMINUM 6061-T6 WARNING"));
    }

    #[test]
    fn steve_single_file_and_zip_are_complete() {
        let cfg = FrameConfig::default();
        let design = build_frame(&cfg).unwrap();
        let dfm = analyze_dfm(&design);

        let single = export_steve_single_file(&design, &dfm);
        assert!(single.contains("from steve import Model"));
        assert!(single.contains("result = model.result()"));
        assert!(single.contains("Drawing("));

        let bytes = export_steve_project_zip(&design, &dfm).unwrap();
        assert!(bytes.len() > 2000);
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        assert!(archive.by_name("stevecad/main.py").is_ok());
        assert!(archive.by_name("stevecad/frame_data.py").is_ok());
    }
}
