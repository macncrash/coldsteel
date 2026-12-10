//! Vendor-neutral multi-party bid & CAD exports.
//!
//! Everything here is derived from the same `FrameDesign` / `DfmReport` / `SceneCapture`
//! objects, so the BOM, DXF flat patterns, bend tables and 3D models always agree.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::dfm::{DfmReport, Severity};
use crate::frame::{slug, FrameDesign};
use crate::geometry::{vcross, vdot, vnorm, vsub, vunit, SceneCapture, Vec3};
use crate::plate::FlatPlateSpec;

pub const OTSF_VERSION: &str = "1.0";
const GENERATOR: &str = concat!("coldsteel-core ", env!("CARGO_PKG_VERSION"));

/// Compact decimal formatting (up to 4 places, trailing zeros trimmed).
fn num(v: f64) -> String {
    let s = format!("{:.4}", if v.abs() < 5e-5 { 0.0 } else { v });
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" { "0".to_string() } else { s.to_string() }
}

fn today() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

// ---------------------------------------------------------------------------------------
// Cope joints
// ---------------------------------------------------------------------------------------

/// Included angles outside this range are drawn at the limit and flagged
/// (`clamped_or_oversize`): the fishmouth formula divides by `sin(included angle)`.
pub const COPE_MIN_INCLUDED_DEG: f64 = 5.0;
pub const COPE_MAX_INCLUDED_DEG: f64 = 175.0;

/// The statement every vendor-neutral export carries about tab-and-slot features.
pub const TAB_SLOT_NOTE: &str = "No tab-and-slot geometry is designed or drawn anywhere in this vendor-neutral \
package: every tube-to-tube joint is a standard fishmouth cope (see the cope schedule and wrap templates). \
`tabs_drawn` is therefore always false. `oshcut_auto_tab_eligible` only records that a cope is within the \
auto-tab angle limit of square; tab-and-slot cuts are generated solely by the OSH Cut Tube Designer backend when \
the design is exported through the optional OSH Cut adapter (`oshcut.json`), and by nothing in this package.";

/// One coped (fish-mouthed) tube end.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CopeJoint {
    pub joint_id: String,
    pub branch_tube_id: String,
    pub host_tube_id: String,
    pub branch_od_in: f64,
    pub branch_wall_in: f64,
    /// Branch inside diameter, `OD - 2 * wall`.
    pub branch_id_in: f64,
    pub host_od_in: f64,
    /// Unsigned degrees from perpendicular, `|90 - included_angle_deg|` (AWS D1.1 check).
    pub angle_from_square_deg: f64,
    /// True included angle, 0..180 deg, between the branch axis pointing away from this joint
    /// and the host axis running `host_start_joint_id -> host_end_joint_id`. Below 90 the
    /// branch leans toward the host's end joint; above 90 toward its start joint.
    pub included_angle_deg: f64,
    pub host_start_joint_id: String,
    pub host_end_joint_id: String,
    /// Unit vector (design XYZ) from the branch axis toward the template's `s = 0` seam line:
    /// perpendicular to the branch, in the plane of both axes, facing the host's start joint.
    pub seam_zero_dir_xyz: Vec3,
    /// Always false: no tab or slot geometry exists in the vendor-neutral package.
    pub tabs_drawn: bool,
    /// Within the OSH Cut auto-tab angle limit (only meaningful for the optional adapter).
    pub oshcut_auto_tab_eligible: bool,
    pub point: Vec3,
    /// Id of the printable wrap template for this cope (see [`export_cope_wraps_svg`]).
    pub wrap_template_id: String,
    /// Included angle the wrap template is drawn at (binned to 0.5 deg, clamped to
    /// [`COPE_MIN_INCLUDED_DEG`]..[`COPE_MAX_INCLUDED_DEG`]).
    pub template_included_angle_deg: f64,
    /// Distance along the branch axis from the cut end of the developed (centerline) length,
    /// which is the host CENTERLINE, back into the tube to template `z = 0`. Template zero is
    /// this far SHORT of the cut end; it is not the cut end.
    pub notch_datum_offset_in: f64,
    /// Template height from `z = 0` to the shallowest point of the notch.
    pub notch_depth_in: f64,
    /// Template `z` on the `s = 0` seam line (theta = 0, facing the host's start joint).
    pub heel_z_in: f64,
    /// Template `z` on the 180 deg line (theta = pi, facing the host's end joint).
    pub toe_z_in: f64,
    /// The template is not the true intersection (branch OD larger than host OD, or the
    /// included angle was clamped). Do not cut from it.
    pub clamped_or_oversize: bool,
}

/// One unrolled fishmouth template: the OD scribe curve, the inner-wall curve, and where
/// its zero sits relative to the tube's cut end.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CopeWrapTemplate {
    pub branch_od_in: f64,
    pub branch_wall_in: f64,
    /// `OD - 2 * wall` (0 when no usable wall was given).
    pub branch_id_in: f64,
    pub host_od_in: f64,
    /// Included angle the curve was computed at (after clamping).
    pub included_angle_deg: f64,
    /// `(s, z)`: `s` around the branch OD (`0 ..= pi * OD`), `z` along the branch axis from
    /// the deepest reach of the notch (`z = 0`), growing into the tube body.
    pub curve: Vec<(f64, f64)>,
    /// Where the branch's INSIDE wall (radius `ID / 2`) meets the host OD, at the same
    /// angular stations and on the same `z` datum, plotted against the OD wrap distance `s`.
    /// Empty when no usable wall was given.
    pub id_curve: Vec<(f64, f64)>,
    /// Raw (pre-shift) minimum of the intersection height: the distance along the branch
    /// axis from the host centerline (the cut end of the developed length) to `z = 0`.
    pub notch_datum_offset_in: f64,
    pub notch_depth_in: f64,
    /// `z` at theta = 0 (`s = 0`).
    pub heel_z_in: f64,
    /// `z` at theta = pi (`s = pi * OD / 2`).
    pub toe_z_in: f64,
    /// Largest amount by which the inner-wall curve stands above the OD curve: how far the
    /// ID wall stays proud of the host if the notch is cut square through on the OD line.
    pub id_relief_max_in: f64,
    /// An input was outside the formula's range and was flattened to produce a drawable
    /// curve. The curve is NOT the true intersection.
    pub clamped_or_oversize: bool,
    /// Diagnostics and seating notes, printed on the template.
    pub notes: Vec<String>,
}

/// Fishmouth template for a branch tube coped onto a host tube at a true included angle.
///
/// Geometry (host along +X, branch axis `u = (cos a, 0, sin a)`, `a` = included angle):
/// a point on the branch surface at angular station `theta` and axial distance `t` from the
/// host centerline is `t*u + r*(cos(theta)*e1 + sin(theta)*y)` with `e1 = (-sin a, 0, cos a)`,
/// the radial direction facing the host's START. It lies on the host OD when
///
/// `t(theta) = (sqrt(R^2 - r^2 sin^2(theta)) - r cos(theta) cos(a)) / sin(a)`
///
/// `a` is used as given, so `cos(a)` changes sign past 90 deg: the heel (theta = 0) is
/// `(R - r cos a) / sin a` and the toe (theta = pi) is `(R + r cos a) / sin a` for acute AND
/// obtuse joints. The template shifts `t` by its minimum so `z = 0` is the notch's deepest
/// reach; that minimum is reported as `notch_datum_offset_in`.
pub fn cope_wrap_template(
    branch_od_in: f64,
    branch_wall_in: f64,
    host_od_in: f64,
    included_angle_deg: f64,
    samples: usize,
) -> CopeWrapTemplate {
    let r = branch_od_in / 2.0;
    let big_r = host_od_in / 2.0;
    let mut notes: Vec<String> = Vec::new();
    let mut flagged = false;

    let angle_ok = included_angle_deg.is_finite()
        && (COPE_MIN_INCLUDED_DEG..=COPE_MAX_INCLUDED_DEG).contains(&included_angle_deg);
    let used_deg = if included_angle_deg.is_finite() {
        included_angle_deg.clamp(COPE_MIN_INCLUDED_DEG, COPE_MAX_INCLUDED_DEG)
    } else {
        90.0
    };
    if !angle_ok {
        flagged = true;
        notes.push(format!(
            "INVALID TEMPLATE - DO NOT CUT: included angle {} deg is outside {}..{} deg and was drawn at {} deg.",
            num(included_angle_deg),
            num(COPE_MIN_INCLUDED_DEG),
            num(COPE_MAX_INCLUDED_DEG),
            num(used_deg)
        ));
    }
    if branch_od_in > host_od_in + 1e-9 {
        flagged = true;
        notes.push(format!(
            "INVALID TEMPLATE - DO NOT CUT: branch OD {} in is larger than host OD {} in, so the branch wraps past the host and part of this curve is flattened, not a true intersection.",
            num(branch_od_in),
            num(host_od_in)
        ));
    }
    let (sa, ca) = used_deg.to_radians().sin_cos();
    let mut n = samples.max(8);
    n += n % 2; // even, so theta = pi is a sample
    let height = |radius: f64, th: f64| -> f64 {
        // `.max(0.0)` only bites when radius > R (flagged above).
        let under = (big_r * big_r - radius * radius * th.sin() * th.sin()).max(0.0);
        (under.sqrt() - radius * th.cos() * ca) / sa
    };
    let theta = |i: usize| std::f64::consts::TAU * i as f64 / n as f64;
    let raw: Vec<f64> = (0..=n).map(|i| height(r, theta(i))).collect();
    let min = raw.iter().cloned().fold(f64::INFINITY, f64::min);
    let s_at = |i: usize| std::f64::consts::PI * branch_od_in * i as f64 / n as f64;
    let curve: Vec<(f64, f64)> = raw.iter().enumerate().map(|(i, z)| (s_at(i), z - min)).collect();
    let depth = curve.iter().map(|p| p.1).fold(0.0, f64::max);

    let wall_ok = branch_wall_in.is_finite() && branch_wall_in > 0.0 && branch_wall_in < r;
    let ri = if wall_ok { r - branch_wall_in } else { 0.0 };
    let id_curve: Vec<(f64, f64)> = if wall_ok {
        (0..=n).map(|i| (s_at(i), height(ri, theta(i)) - min)).collect()
    } else {
        Vec::new()
    };
    let id_relief = id_curve.iter().zip(&curve).map(|(i, o)| i.1 - o.1).fold(0.0, f64::max);
    if wall_ok {
        notes.push(format!(
            "Seating: solid curve = branch OD {} in on host OD. Dashed curve = branch ID {} in (OD - 2 x {} wall) on host OD. A square-through cut on the OD line leaves the inner wall up to {} in proud: relieve the wall to the dashed curve, or notch with a host-OD hole saw / end mill on the joint angle.",
            num(branch_od_in),
            num(2.0 * ri),
            num(branch_wall_in),
            num((id_relief * 1000.0).round() / 1000.0)
        ));
    } else {
        notes.push("Seating: OD-on-OD curve only (no wall thickness given); the inner wall needs relief (ID = OD - 2 x wall).".to_string());
    }
    notes.push("Curves are the theoretical zero-gap intersection: no kerf or fit-up gap allowance is applied.".to_string());

    CopeWrapTemplate {
        branch_od_in,
        branch_wall_in: if wall_ok { branch_wall_in } else { 0.0 },
        branch_id_in: 2.0 * ri,
        host_od_in,
        included_angle_deg: used_deg,
        heel_z_in: curve[0].1,
        toe_z_in: curve[n / 2].1,
        curve,
        id_curve,
        notch_datum_offset_in: min,
        notch_depth_in: depth,
        id_relief_max_in: id_relief,
        clamped_or_oversize: flagged,
        notes,
    }
}

/// Unrolled OD fishmouth curve for a branch tube coped onto a host tube.
///
/// `included_angle_deg` is the TRUE included angle (0..180, 90 = square), not degrees from
/// square: see [`cope_wrap_template`], which also reports the datum offset and diagnostics.
/// Returns `(s, z)` pairs: `s` is the distance around the branch circumference
/// (`0 ..= pi * OD`), `z` the intersection height along the branch axis measured from the
/// deepest point of the notch. `s = 0` is the line in the plane of both tube axes that
/// faces the host's start joint.
pub fn cope_wrap_curve(branch_od_in: f64, host_od_in: f64, included_angle_deg: f64, samples: usize) -> Vec<(f64, f64)> {
    cope_wrap_template(branch_od_in, 0.0, host_od_in, included_angle_deg, samples).curve
}

/// Wrap templates are binned to the nearest 0.5 deg of included angle.
fn bin_included(deg: f64) -> f64 {
    (deg * 2.0).round() / 2.0
}

const WRAP_SAMPLES: usize = 96;

fn wrap_key(branch_od: f64, wall: f64, host_od: f64, included: f64) -> (i64, i64, i64, i64) {
    (
        (branch_od * 1000.0).round() as i64,
        (wall * 1000.0).round() as i64,
        (host_od * 1000.0).round() as i64,
        (bin_included(included) * 2.0).round() as i64,
    )
}

/// Every cope joint in the design with its branch/host geometry, true included angle and
/// the datum of its wrap template.
pub fn cope_joints(design: &FrameDesign) -> Vec<CopeJoint> {
    let mut out = Vec::new();
    let mut templates: Vec<(i64, i64, i64, i64)> = Vec::new();
    for (jid, j) in &design.joints {
        let Some(c) = &j.cope else { continue };
        let Some(host) = design.tubes.get(&c.host_tube_id) else { continue };
        let attached = design.attached_tubes(jid);
        let Some(branch) = attached.first() else { continue };
        let ang = j.cope_angle_from_square_deg.unwrap_or(0.0);
        // Directed axes: branch away from this joint, host start -> end.
        let axes = design.tube_endpoints(&branch.id).zip(design.tube_endpoints(&host.id)).map(|((b0, b1), (h0, h1))| {
            let away = if branch.start == *jid { vsub(b1, b0) } else { vsub(b0, b1) };
            (away, vsub(h1, h0))
        });
        let included = j
            .cope_included_angle_deg
            .or_else(|| axes.map(|(u, h)| crate::frame::included_angle_deg(u, h)))
            .unwrap_or(90.0 - ang);
        // Radial direction of the s = 0 line: the part of -host perpendicular to the branch.
        let seam = axes
            .map(|(u, h)| {
                let (u, h) = (vunit(u), vunit(h));
                let d = vdot(h, u);
                let e = [-(h[0] - d * u[0]), -(h[1] - d * u[1]), -(h[2] - d * u[2])];
                if vnorm(e) < 1e-9 { [0.0; 3] } else { vunit(e) }
            })
            .unwrap_or([0.0; 3]);
        let key = wrap_key(branch.od_in, branch.wall_in, host.od_in, included);
        let idx = match templates.iter().position(|k| *k == key) {
            Some(i) => i,
            None => {
                templates.push(key);
                templates.len() - 1
            }
        };
        let t = cope_wrap_template(branch.od_in, branch.wall_in, host.od_in, bin_included(included), WRAP_SAMPLES);
        let r4 = |v: f64| (v * 1e4).round() / 1e4;
        out.push(CopeJoint {
            joint_id: jid.clone(),
            branch_tube_id: branch.id.clone(),
            host_tube_id: host.id.clone(),
            branch_od_in: branch.od_in,
            branch_wall_in: branch.wall_in,
            branch_id_in: r4(branch.od_in - 2.0 * branch.wall_in),
            host_od_in: host.od_in,
            angle_from_square_deg: (ang * 100.0).round() / 100.0,
            included_angle_deg: (included * 100.0).round() / 100.0,
            host_start_joint_id: host.start.clone(),
            host_end_joint_id: host.end.clone(),
            seam_zero_dir_xyz: [r4(seam[0]), r4(seam[1]), r4(seam[2])],
            tabs_drawn: false,
            oshcut_auto_tab_eligible: j.tabs,
            point: c.point,
            wrap_template_id: format!("W-{:02}", idx + 1),
            template_included_angle_deg: t.included_angle_deg,
            notch_datum_offset_in: r4(t.notch_datum_offset_in),
            notch_depth_in: r4(t.notch_depth_in),
            heel_z_in: r4(t.heel_z_in),
            toe_z_in: r4(t.toe_z_in),
            clamped_or_oversize: t.clamped_or_oversize,
        });
    }
    out
}

// ---------------------------------------------------------------------------------------
// OTSF JSON
// ---------------------------------------------------------------------------------------

fn end_condition(design: &FrameDesign, joint_id: &str) -> Value {
    let Some(j) = design.joints.get(joint_id) else { return json!({"type": "free"}) };
    if let Some(c) = &j.cope {
        json!({
            "type": "cope",
            "joint_id": joint_id,
            "host_tube_id": c.host_tube_id,
            "angle_from_square_deg": j.cope_angle_from_square_deg.map(|a| (a * 100.0).round() / 100.0),
            "included_angle_deg": j.cope_included_angle_deg.map(|a| (a * 100.0).round() / 100.0),
            "tabs_drawn": false,
            "oshcut_auto_tab_eligible": j.tabs,
        })
    } else if let Some(f) = &j.flange {
        json!({
            "type": "flange", "joint_id": joint_id, "flange_name": f.name, "bolt": f.bolt,
            "tabs_drawn": false, "oshcut_auto_tab_eligible": j.tabs,
        })
    } else if design.attached_tubes(joint_id).len() > 1 {
        json!({"type": "node", "joint_id": joint_id})
    } else {
        json!({"type": "free", "joint_id": joint_id})
    }
}

/// What the STEP / STL / OBJ files are, stated the same way in every export.
pub const VISUAL_MODEL_NOTE: &str = "Cut flat plates from DXF; bend & cope tubes from YBC schedule + cope wrap templates; STEP/STL are visual reference geometry.";

const YBC_LOAD: &str = "Load the tube with its start end at `Start XYZ` (`xyz_in[0]`). The tube feeds along +L: from `xyz_in[0]` toward `xyz_in[1]`, bend by bend, finishing at `End XYZ` (the last `xyz_in` point). Loading from the other end builds the mirror-order part.";
const YBC_B: &str = "Positive B is a right-hand-rule rotation about the incoming feed direction (+L, the tube axis pointing from Start XYZ toward End XYZ on the straight entering the bend): it is the rotation that carries the previous bend's plane normal onto this bend's plane normal, where a bend's plane normal is (incoming direction) x (outgoing direction). B of the first bend is 0 by definition. If your bender's B axis counts the other way, negate every B; check the first part against the XYZ points, which are authoritative.";
const YBC_C: &str = "C is the FINISHED geometric bend angle of the part (after springback), not a machine setpoint. The bender / shop MUST apply its own alloy-, wall- and tooling-specific springback overbend compensation (typically 3-6 deg of overbend on 4130 rotary-draw bends) so the released part measures C.";
const YBC_Y: &str = "Y (L) is the straight feed between bend tangent points (setbacks already removed); the row marked `end` is the straight left after the last bend.";

/// One bend program as exported: the schedule plus its explicit start / end coordinates.
fn bend_program_json(sch: &crate::geometry::BendSchedule) -> Value {
    let mut v = serde_json::to_value(sch).unwrap_or_else(|_| json!({}));
    if let Some(map) = v.as_object_mut() {
        map.insert("start_xyz_in".into(), json!(sch.xyz_in.first()));
        map.insert("end_xyz_in".into(), json!(sch.xyz_in.last()));
        map.insert("load_end".into(), json!("start_xyz_in (xyz_in[0])"));
        map.insert("feed_direction".into(), json!("+L: from xyz_in[0] toward xyz_in[1], ending at end_xyz_in"));
        map.insert("c_is_finished_angle".into(), json!(true));
        map.insert("springback_compensation_applied".into(), json!(false));
    }
    v
}

fn xyz_text(p: Option<&Vec3>) -> String {
    match p {
        Some(p) => format!("({:.3}, {:.3}, {:.3})", p[0], p[1], p[2]),
        None => "(n/a)".to_string(),
    }
}

/// Open Tube & Sheet Frame (OTSF v1.0) JSON: the complete vendor-neutral fabrication model.
pub fn export_otsf_json(design: &FrameDesign, dfm: &DfmReport) -> String {
    let mat = &design.material;
    let part_of = |member: &str| -> Option<&str> {
        dfm.bom_lines
            .iter()
            .find(|l| (l.category == "tube" || l.category == "bent_tube") && l.member_ids.iter().any(|m| m == member))
            .map(|l| l.part_id.as_str())
    };
    let tubes: Vec<Value> = design
        .fab_runs()
        .iter()
        .map(|run| {
            let path = crate::geometry::compute_run_path(&run.points, run.clr_in, crate::geometry::ARC_SEGMENTS);
            json!({
                "id": run.id,
                "bom_part_id": part_of(&run.id),
                "name": run.name,
                "weldment": run.weldment,
                "category": run.category,
                "tier": run.tier.as_str(),
                "od_in": run.od_in,
                "wall_in": run.wall_in,
                "clr_in": run.clr_in,
                "cut_length_in": (path.developed_length_in * 1000.0).round() / 1000.0,
                "bend_count": path.bends.len(),
                "centerline_xyz_in": run.points,
                "segment_ids": run.tube_ids,
                "start": end_condition(design, run.joint_ids.first().map(String::as_str).unwrap_or("")),
                "end": end_condition(design, run.joint_ids.last().map(String::as_str).unwrap_or("")),
                "is_custom": run.is_custom,
            })
        })
        .collect();
    let hardware: Vec<&crate::dfm::BomLine> = dfm.bom_lines.iter().filter(|l| l.category == "hardware").collect();
    let bend_programs: Vec<Value> = dfm.bend_schedules.iter().map(bend_program_json).collect();
    let doc = json!({
        "format": "OTSF",
        "format_name": "Open Tube & Sheet Frame",
        "version": OTSF_VERSION,
        "generator": GENERATOR,
        "generated": today(),
        "units": {"length": "in", "angle": "deg", "weight": "lb", "density": "lb/in^3", "strength": "ksi"},
        "coordinate_system": {
            "handedness": "right",
            "x": "forward (X = 0 rear axle centerline)",
            "y": "driver's left (Y = 0 chassis centerline)",
            "z": "up (Z = 0 bottom of lower main rails)",
        },
        "design": {
            "name": design.name,
            "config": design.config,
            "key_dimensions_in": design.key_dimensions_in,
            "attribution": "Derived from Sloth-Kart (slothworks-studio/sloth-kart)",
        },
        "materials": {
            "tube": {
                "key": mat.key,
                "alloy": mat.tube_alloy,
                "spec": mat.tube_spec,
                "density_lb_in3": mat.density_lb_in3,
                "yield_ksi": mat.yield_ksi,
                "tensile_ksi": mat.tensile_ksi,
                "primary": {
                    "od_in": mat.primary_od_in, "wall_in": mat.primary_wall_in,
                    "clr_in": mat.primary_clr_in, "min_straight_in": mat.primary_min_straight_in,
                },
                "secondary": {
                    "od_in": mat.secondary_od_in, "wall_in": mat.secondary_wall_in,
                    "clr_in": mat.secondary_clr_in, "min_straight_in": mat.secondary_min_straight_in,
                },
                "fabrication_note": mat.fab_note,
            },
            "sheet": {
                "alloy": mat.sheet_alloy,
                "spec": mat.sheet_spec,
                "density_lb_in3": mat.sheet_density_lb_in3,
                "yield_ksi": mat.sheet_yield_ksi,
                "flange_thickness_in": mat.flange_thickness_in,
                "light_flange_thickness_in": mat.light_flange_thickness_in,
                "cover_thickness_in": mat.cover_thickness_in,
            },
        },
        "fabrication_data_sources": {
            "note": VISUAL_MODEL_NOTE,
            "flat_plates": "flat_patterns.dxf (R12 DXF, inches, 1:1) and `flat_plates` below",
            "tube_bending": "`bend_schedules` below (YBC / LRA) with `centerline_xyz_in` as the authority",
            "tube_coping": "`copes` below and cope_wraps.svg (1:1 wrap templates)",
            "visual_reference_only": ["frame.step", "frame.stl", "frame.obj"],
        },
        "tab_and_slot": {
            "tabs_drawn": false,
            "note": TAB_SLOT_NOTE,
        },
        "tubes": tubes,
        "bend_tables": bend_programs,
        "bend_schedules": {
            "convention": {
                "start_end": YBC_LOAD,
                "y_feed": YBC_Y,
                "b_rotation_sign": YBC_B,
                "c_angle": YBC_C,
                "springback_compensation_applied": false,
                "typical_springback_overbend_deg_4130": [3.0, 6.0],
                "tolerance_applies_to": "the finished part: C +/- 0.5 deg and B +/- 1.0 deg after springback",
            },
            "programs": bend_programs,
        },
        "cope_convention": {
            "cut_length": "Tube cut lengths are developed centerline lengths, joint center to joint center: a coped end's cut end is the point where the branch centerline meets the HOST CENTERLINE.",
            "template_zero": "Wrap template z = 0 is the deepest reach of the finished notch. It lies `notch_datum_offset_in` back from the cut end, toward the tube body. It is NOT the cut end unless the offset is 0.",
            "z_direction": "z grows from z = 0 along the branch axis into the tube body.",
            "seam": "s = 0 is the generator in the plane of both tube axes that faces the host tube's start joint (`host_start_joint_id`; world direction `seam_zero_dir_xyz`). `heel_z_in` is z on that line, `toe_z_in` is z on the opposite (180 deg) line.",
            "included_angle": "`included_angle_deg` is the true angle (0-180) between the branch axis pointing away from the joint and the host axis from `host_start_joint_id` to `host_end_joint_id`; `angle_from_square_deg` = |90 - included| is kept for the AWS D1.1 perpendicularity check only.",
            "seating": "Templates are OD-on-OD with the branch ID curve (ID = OD - 2 * wall) drawn dashed; no kerf or fit-up gap allowance is applied.",
            "invalid": "`clamped_or_oversize: true` marks a template that is not a true intersection (branch OD > host OD, or included angle outside 5-175 deg). Do not cut from it.",
        },
        "copes": cope_joints(design),
        "flat_plates": design.flat_plates(),
        "flange_placements": design.flange_instances(),
        "covers": design.covers,
        "weldments": dfm.weldments,
        "hardware": hardware,
        "bom": dfm.bom_lines,
        "summary": {
            "dfm_ok": dfm.ok,
            "dfm_counts": dfm.counts,
            "total_weight_lb": dfm.total_weight_lb,
            "total_stock_length_in": dfm.total_stock_length_in,
            "tube_count": dfm.tube_count,
            "bent_run_count": dfm.bent_run_count,
            "flange_count": dfm.flange_count,
            "cover_count": dfm.cover_count,
            "bounds_in": dfm.bounds_in,
        },
        "dfm_issues": dfm.issues,
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
}

// ---------------------------------------------------------------------------------------
// BOM CSV
// ---------------------------------------------------------------------------------------

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Clean RFQ BOM CSV.
pub fn export_bom_csv(design: &FrameDesign, dfm: &DfmReport) -> String {
    let _ = design;
    let mut out = String::from("Line,PartID,Category,Weldment,Description,Material,Spec,Qty,UnitLength_in,Bends,Weight_lb\r\n");
    for l in &dfm.bom_lines {
        let fields = [
            l.line.to_string(),
            csv_field(&l.part_id),
            csv_field(&l.category),
            csv_field(&l.weldment),
            csv_field(&l.description),
            csv_field(&l.material),
            csv_field(&l.spec),
            l.qty.to_string(),
            format!("{:.3}", l.unit_length_in),
            l.bends.to_string(),
            format!("{:.3}", l.weight_lb),
        ];
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    }
    out
}

// ---------------------------------------------------------------------------------------
// RFQ Markdown
// ---------------------------------------------------------------------------------------

/// Ready-to-email multi-vendor Request for Quote sheet.
pub fn export_rfq_markdown(design: &FrameDesign, dfm: &DfmReport) -> String {
    let mat = &design.material;
    let mut s = String::new();
    let w = &mut s;
    let _ = writeln!(w, "# Request for Quote: {}", design.name);
    let _ = writeln!(w);
    let _ = writeln!(w, "- **Date:** {}", today());
    let _ = writeln!(w, "- **Package:** Open Tube & Sheet Frame (OTSF v{OTSF_VERSION}), generated by {GENERATOR}");
    let _ = writeln!(w, "- **Scope:** CNC-bent and coped tube kit, laser/plasma-cut sheet parts, and (optionally) welded assembly");
    let _ = writeln!(
        w,
        "- **Local DFM check:** {} ({} errors, {} warnings)",
        if dfm.ok { "PASS" } else { "FAIL" },
        dfm.counts.error,
        dfm.counts.warning
    );
    let _ = writeln!(w);
    let _ = writeln!(w, "This RFQ is vendor-neutral. Every dimension is in **inches**; the files in this package (OTSF JSON, DXF, SVG, CSV) carry the same data in open formats. Please quote any of the lots below, in whole or in part.");
    let _ = writeln!(w);
    let _ = writeln!(w, "> **What to cut from.** {VISUAL_MODEL_NOTE} `frame.step`, `frame.stl` and `frame.obj` are **visual / reference faceted meshes** (open triangle/quad shells, no solids, no analytic tube surfaces, no cope cut features): do not program tube or plate cuts from them.");
    let _ = writeln!(w);

    let _ = writeln!(w, "## 1. Summary");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Item | Value |");
    let _ = writeln!(w, "|---|---|");
    let _ = writeln!(w, "| Wheelbase x track | {} x {} in |", num(design.config.wheelbase_length), num(design.config.wheelbase_width));
    let _ = writeln!(w, "| Overall frame envelope (L x W x H) | {} x {} x {} in |", num(dfm.bounds_in.size[0]), num(dfm.bounds_in.size[1]), num(dfm.bounds_in.size[2]));
    let _ = writeln!(w, "| Tube parts | {} ({} CNC-bent, {} straight) |", dfm.tube_count, dfm.bent_run_count, dfm.tube_count - dfm.bent_run_count);
    let _ = writeln!(w, "| Total tube stock | {:.1} in ({:.1} ft) |", dfm.total_stock_length_in, dfm.total_stock_length_in / 12.0);
    let _ = writeln!(w, "| Coped tube ends | {} (standard fishmouth copes; no tab/slot features are drawn) |", dfm.copes.total);
    let _ = writeln!(w, "| Flange plates / covers | {} / {} |", dfm.flange_count, dfm.cover_count);
    let _ = writeln!(w, "| Fabricated weight | {:.1} lb |", dfm.total_weight_lb);
    let _ = writeln!(w, "| Weldments | {} |", dfm.weldments.iter().map(|x| x.name.as_str()).collect::<Vec<_>>().join(", "));
    let _ = writeln!(w);

    let _ = writeln!(w, "## 2. Material Specifications");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Use | Material | Specification | Size | Min yield |");
    let _ = writeln!(w, "|---|---|---|---|---|");
    let _ = writeln!(w, "| Primary tube | {} | {} | {:.3} OD x {:.3} wall | {} ksi |", mat.tube_alloy, mat.tube_spec, mat.primary_od_in, mat.primary_wall_in, num(mat.yield_ksi));
    let _ = writeln!(w, "| Secondary tube | {} | {} | {:.3} OD x {:.3} wall | {} ksi |", mat.tube_alloy, mat.tube_spec, mat.secondary_od_in, mat.secondary_wall_in, num(mat.yield_ksi));
    let _ = writeln!(w, "| Flange plate | {} | {} | {:.3} thick | {} ksi |", mat.sheet_alloy, mat.sheet_spec, mat.flange_thickness_in, num(mat.sheet_yield_ksi));
    if !design.covers.is_empty() {
        let _ = writeln!(w, "| Cover sheet | {} | {} | {:.3} thick | {} ksi |", mat.sheet_alloy, mat.sheet_spec, mat.cover_thickness_in, num(mat.sheet_yield_ksi));
    }
    let _ = writeln!(w);
    let _ = writeln!(w, "- Mill test reports / material certifications (EN 10204 3.1 or equivalent) are required for all tube and sheet.");
    let _ = writeln!(w, "- Equivalent grades may be proposed; state the substitution explicitly in the quote.");
    let _ = writeln!(w, "- Welding: {}", mat.fab_note);
    let _ = writeln!(w);

    let _ = writeln!(w, "## 3. Tolerances & Workmanship");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Feature | Tolerance |");
    let _ = writeln!(w, "|---|---|");
    let _ = writeln!(w, "| Tube cut length | +/- 0.030 in |");
    let _ = writeln!(w, "| Bend angle (C), finished part after springback | +/- 0.5 deg |");
    let _ = writeln!(w, "| Plane rotation (B), finished part | +/- 1.0 deg |");
    let _ = writeln!(w, "| Feed between bends (Y) | +/- 0.030 in |");
    let _ = writeln!(w, "| Bend ovality | <= 8% of OD, no wrinkles on the inside radius |");
    let _ = writeln!(w, "| Cope fit-up gap | <= 0.030 in before welding |");
    let _ = writeln!(w, "| Sheet profile & hole position | +/- 0.005 in (laser) / +/- 0.020 in (plasma, holes reamed to size) |");
    let _ = writeln!(w, "| Bolt-on flange faces (same datum plane) | flat and coplanar within 0.030 in after welding |");
    let _ = writeln!(w, "| Welded assembly, overall | +/- 0.060 in |");
    let _ = writeln!(w);
    let _ = writeln!(w, "Structural welds per AWS D1.1 (steel) / D1.2 (aluminum) or equivalent; full-perimeter fillet welds at every coped joint and flange. Deburr all cut edges.");
    let _ = writeln!(w);

    let _ = writeln!(w, "## 4. Lot A: Tube Cut List");
    let _ = writeln!(w);
    let _ = writeln!(w, "**Cut length datum.** Every cut length below is a developed centerline length, joint center to joint center. At a coped end, the end of that length is the point where the branch centerline meets the **host tube's centerline** (inside the host), not the host's surface and not the start of the notch.");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Line | Part | Weldment | Description | Size | Qty | Cut length (in) | Bends | Ext. weight (lb) |");
    let _ = writeln!(w, "|---|---|---|---|---|---|---|---|---|");
    for l in dfm.bom_lines.iter().filter(|l| l.category == "tube" || l.category == "bent_tube") {
        let size = l.spec.split(',').next().unwrap_or("");
        let _ = writeln!(
            w,
            "| {} | {} | {} | {} | {} | {} | {:.3} | {} | {:.2} |",
            l.line, l.part_id, l.weldment, l.description, size, l.qty, l.unit_length_in, l.bends, l.weight_lb
        );
    }
    let _ = writeln!(w);

    let copes = cope_joints(design);
    let _ = writeln!(w, "### 4a. Coped ends: where the notch template sits on the cut length");
    let _ = writeln!(w);
    let _ = writeln!(w, "`cope_wraps.svg` holds one 1:1 fishmouth wrap template per distinct cope (branch OD x wall, host OD, included angle binned to 0.5 deg). Align it as follows:");
    let _ = writeln!(w);
    let _ = writeln!(w, "1. Saw the tube square to the listed cut length. That saw-cut end is the **cut end datum** (the host centerline).");
    let _ = writeln!(w, "2. Each template is drawn with a `CUT END` datum line below the notch curve. Wrap the template around the branch tube with that line on the saw-cut end.");
    let _ = writeln!(w, "3. Template `z = 0` (the deepest reach of the finished notch, its long point) then lies **`notch_datum_offset_in` back from the cut end, toward the tube body**. `z` grows from there into the tube. Do **not** lay `z = 0` on the cut end unless the offset in the table is 0.000: on the stock 1.00 in branch square onto a 1.25 in host the offset is 0.375 in, and putting zero on the cut end makes the tube 0.375 in short at that joint.");
    let _ = writeln!(w, "4. Everything between the cut end and the curve is removed. Equivalently, a shop may saw the tube to (cut length - the datum offsets of its coped ends) and lay `z = 0` on that shortened end.");
    let _ = writeln!(w, "5. Clocking: the template's `0` line is the generator in the plane of both tube axes that faces the host tube's **start joint** (column `0 line faces`; its world direction is `seam_zero_dir_xyz` in the OTSF `copes` list). `z @ 0` and `z @ 180` are the template heights on that line and on the opposite line, so the long side cannot be mirrored: the lower of the two is the long point.");
    let _ = writeln!(w);
    let _ = writeln!(w, "`Included` is the true angle (0-180 deg) between the branch axis pointing away from the joint and the host axis from its start joint to its end joint; an obtuse joint is **not** drawn as its acute mirror. `From square` = |90 - included| is listed for the AWS D1.1 perpendicularity check only. Templates are OD-on-OD with the branch ID (`ID = OD - 2 x wall`) curve drawn dashed for wall relief; no kerf or fit-up gap allowance is applied. All tube-to-tube joints in this package are standard fishmouth copes: **no tab or slot features are designed or drawn**.");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Joint | Branch tube | Host tube | Branch OD x wall (ID) | Host OD | Included (deg) | From square (deg) | Template | Notch datum offset from cut end (in) | Notch depth (in) | z @ 0 (in) | z @ 180 (in) | 0 line faces | Flag |");
    let _ = writeln!(w, "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for c in &copes {
        let _ = writeln!(
            w,
            "| {} | {} | {} | {:.3} x {:.3} ({:.3}) | {:.3} | {:.2} | {:.2} | {} | {:.3} | {:.3} | {:.3} | {:.3} | {} | {} |",
            c.joint_id,
            c.branch_tube_id,
            c.host_tube_id,
            c.branch_od_in,
            c.branch_wall_in,
            c.branch_id_in,
            c.host_od_in,
            c.included_angle_deg,
            c.angle_from_square_deg,
            c.wrap_template_id,
            c.notch_datum_offset_in,
            c.notch_depth_in,
            c.heel_z_in,
            c.toe_z_in,
            c.host_start_joint_id,
            if c.clamped_or_oversize { "**INVALID TEMPLATE: DO NOT CUT**" } else { "" }
        );
    }
    let _ = writeln!(w);

    let _ = writeln!(w, "## 5. Lot A: CNC Bend Schedule (YBC / LRA)");
    let _ = writeln!(w);
    let _ = writeln!(w, "Rotary-draw bending at the listed centerline radius (CLR). Read every program with these conventions:");
    let _ = writeln!(w);
    let _ = writeln!(w, "- **Start end and feed direction.** {YBC_LOAD}");
    let _ = writeln!(w, "- **Y (L).** {YBC_Y}");
    let _ = writeln!(w, "- **B (R) sign.** {YBC_B}");
    let _ = writeln!(w, "- **C (A) and springback.** {YBC_C} The +/- 0.5 deg tolerance in section 3 applies to that finished angle.");
    let _ = writeln!(w, "- `Start XYZ` / `End XYZ` are design coordinates in inches (X forward, Y driver's left, Z up) of the tube's two centerline end points. Where several identical parts share a program, the coordinates are those of the first part listed.");
    let _ = writeln!(w);
    for sch in &dfm.bend_schedules {
        let _ = writeln!(
            w,
            "### {}: {} (qty {}, {})",
            sch.part_id, sch.name, sch.part_count, sch.weldment
        );
        let _ = writeln!(w);
        let _ = writeln!(
            w,
            "{:.3} OD x {:.3} wall, CLR {:.3} in, cut length **{:.3} in**. Parts: {}.",
            sch.od_in,
            sch.wall_in,
            sch.clr_in,
            sch.developed_length_in,
            sch.member_ids.join(", ")
        );
        let _ = writeln!(w);
        let _ = writeln!(
            w,
            "- **Start XYZ** (load this end, `xyz_in[0]`): {} in\n- **End XYZ** (last point fed): {} in\n- Feed +L from Start XYZ toward {} in; +B right-hand about +L; C = finished angle, shop adds springback overbend.",
            xyz_text(sch.xyz_in.first()),
            xyz_text(sch.xyz_in.last()),
            xyz_text(sch.xyz_in.get(1)),
        );
        let _ = writeln!(w);
        let _ = writeln!(w, "| Bend | Y feed (in) | B rotation (deg) | C angle (deg) | Arc length (in) |");
        let _ = writeln!(w, "|---|---|---|---|---|");
        for r in &sch.rows {
            let _ = writeln!(w, "| {} | {:.3} | {:.2} | {:.2} | {:.3} |", r.bend, r.feed_in, r.rotation_deg, r.angle_deg, r.arc_length_in);
        }
        let _ = writeln!(w, "| end | {:.3} | | | |", sch.final_straight_in);
        let _ = writeln!(w);
    }

    let _ = writeln!(w, "## 6. Lot B: Laser / Plasma Sheet Parts");
    let _ = writeln!(w);
    let _ = writeln!(w, "Flat patterns are in `flat_patterns.dxf` (strict R12 / AC1009 ASCII DXF; layers `OUTER`, `HOLES`, `ANNOT`; **inches, 1:1**). R12 has no units header, so the drawing carries a `UNITS: INCHES` stamp and a 1.000 in calibration bar on layer `ANNOT`: measure that bar after import and rescale if your CAM read the file as millimetres. Cut plates from this DXF, not from the STEP/STL.");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Part | Weldment | Description | Material | Thickness (in) | Qty | Envelope (in) | Holes |");
    let _ = writeln!(w, "|---|---|---|---|---|---|---|---|");
    for p in design.flat_plates() {
        let (minx, miny, maxx, maxy) = plate_bbox(&p);
        let _ = writeln!(
            w,
            "| {} | {} | {} | {} | {:.3} | {} | {} x {} | {} |",
            p.id,
            p.weldment,
            p.name.replace('|', "/"),
            mat.sheet_alloy,
            p.thickness_in,
            p.quantity,
            num(maxx - minx),
            num(maxy - miny),
            p.holes.len() + p.inner_polygons_in.len()
        );
    }
    let _ = writeln!(w);

    let _ = writeln!(w, "## 7. Lot C: Fasteners");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Part | Description | Qty |");
    let _ = writeln!(w, "|---|---|---|");
    for l in dfm.bom_lines.iter().filter(|l| l.category == "hardware") {
        let _ = writeln!(w, "| {} | {} | {} |", l.part_id, l.description, l.qty);
    }
    let _ = writeln!(w);

    let _ = writeln!(w, "## 8. Lot D: Weldments (optional welded assembly)");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Weldment | Tube parts | Bent | Flanges | Covers | Tube stock (in) | Weight (lb) |");
    let _ = writeln!(w, "|---|---|---|---|---|---|---|");
    for x in &dfm.weldments {
        let _ = writeln!(
            w,
            "| {} | {} | {} | {} | {} | {:.1} | {:.1} |",
            x.name, x.tube_count, x.bent_run_count, x.flange_count, x.cover_count, x.stock_length_in, x.weight_lb
        );
    }
    let _ = writeln!(w);
    let _ = writeln!(w, "- Each weldment is welded as a separate assembly. Weldments join through matched bolt-on flange pairs; tack and weld mating flanges bolted together so the hole patterns stay aligned.");
    let _ = writeln!(w, "- Flange plates slip over the tube end (locating bore or slot) and are fillet welded all around on the tube side.");
    let _ = writeln!(w, "- Tube-to-tube joints are standard fishmouth copes, notched to the wrap templates and cope schedule in section 4a. No tab-and-slot or other self-fixturing features are designed or drawn in this package; fixture the weldment conventionally.");
    if !design.covers.is_empty() {
        let _ = writeln!(w, "- Covers are bolt-on parts fastened to the listed perimeter tubes; they are not welded.");
    }
    let _ = writeln!(w);

    let notable: Vec<_> = dfm.issues.iter().filter(|i| i.severity != Severity::Info).collect();
    let _ = writeln!(w, "## 9. DFM Notes");
    let _ = writeln!(w);
    if notable.is_empty() {
        let _ = writeln!(w, "No open errors or warnings from the local DFM check (bend tangents, clamp lengths, cope angles, tire clearance, tube interference). See the material and fabrication notes below: they apply even when this list is empty.");
    } else {
        for i in notable {
            let sev = if i.severity == Severity::Error { "ERROR" } else { "Warning" };
            let _ = writeln!(w, "- **{sev}** `{}`: {}", i.code, i.message);
        }
    }
    let _ = writeln!(w);
    let _ = writeln!(w, "### Material & Fabrication Notes");
    let _ = writeln!(w);
    let _ = writeln!(w, "- **Tube material:** {} ({}). {}", mat.tube_alloy, mat.tube_spec, mat.fab_note);
    for i in dfm.issues.iter().filter(|i| i.severity == Severity::Info) {
        let _ = writeln!(w, "- **Note** `{}`: {}", i.code, i.message);
    }
    let _ = writeln!(w, "- **Bending:** C angles are finished angles; springback compensation is the bender's (section 5).");
    let _ = writeln!(w, "- **Coping:** template zero is offset from the cut end by the listed notch datum offset (section 4a).");
    let _ = writeln!(w);

    let _ = writeln!(w, "## 10. Package Contents");
    let _ = writeln!(w);
    let _ = writeln!(w, "| File | Contents |");
    let _ = writeln!(w, "|---|---|");
    let _ = writeln!(w, "| `frame.otsf.json` | **Fabrication data.** Complete machine-readable model: materials, tubes, bend schedules (with start/end XYZ and sign convention), copes (with notch datum offsets), flat plates, weldments, BOM |");
    let _ = writeln!(w, "| `bom.csv` | Bill of materials |");
    let _ = writeln!(w, "| `flat_patterns.dxf` | **Fabrication data.** 2D flat patterns for all sheet parts (strict R12 DXF, inches 1:1, with units stamp and 1.000 in calibration bar) |");
    let _ = writeln!(w, "| `cope_wraps.svg` | **Fabrication data.** 1:1 printable tube-notching wrap templates with cut-end datum lines |");
    let _ = writeln!(w, "| `frame.step` | **Visual / reference only.** STEP AP214 faceted mesh (open shells of planar facets, not solids) plus a centerline polyline wireframe, inches |");
    let _ = writeln!(w, "| `frame.stl`, `frame.obj` | **Visual / reference only.** Triangle meshes, inches |");
    let _ = writeln!(w);
    let _ = writeln!(w, "{VISUAL_MODEL_NOTE}");
    let _ = writeln!(w);

    let _ = writeln!(w, "## 11. Please Include in Your Quote");
    let _ = writeln!(w);
    let _ = writeln!(w, "| Lot | Unit price | Lead time | Notes / exceptions |");
    let _ = writeln!(w, "|---|---|---|---|");
    let _ = writeln!(w, "| A: Tube kit (cut, bent, coped) | | | |");
    let _ = writeln!(w, "| B: Sheet parts | | | |");
    let _ = writeln!(w, "| C: Fasteners | | | |");
    let _ = writeln!(w, "| D: Welded assembly | | | |");
    let _ = writeln!(w);
    let _ = writeln!(w, "Also state: minimum CLR and tooling available for each tube size, any bends or copes you would change, material substitutions, and quote validity.");
    s
}

// ---------------------------------------------------------------------------------------
// DXF flat patterns
// ---------------------------------------------------------------------------------------

fn plate_bbox(p: &FlatPlateSpec) -> (f64, f64, f64, f64) {
    let mut b = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for v in &p.outer_polygon_in {
        b.0 = b.0.min(v[0]);
        b.1 = b.1.min(v[1]);
        b.2 = b.2.max(v[0]);
        b.3 = b.3.max(v[1]);
    }
    if !b.0.is_finite() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    b
}

struct Dxf(String);

impl Dxf {
    fn pair(&mut self, code: i32, value: &str) {
        let _ = write!(self.0, "{code}\n{value}\n");
    }
    fn real(&mut self, code: i32, value: f64) {
        let v = if value.abs() < 5e-7 { 0.0 } else { value };
        let _ = write!(self.0, "{code}\n{v:.6}\n");
    }
    fn polyline(&mut self, layer: &str, pts: &[[f64; 2]]) {
        self.pair(0, "POLYLINE");
        self.pair(8, layer);
        self.pair(66, "1");
        self.real(10, 0.0);
        self.real(20, 0.0);
        self.real(30, 0.0);
        self.pair(70, "1");
        for p in pts {
            self.pair(0, "VERTEX");
            self.pair(8, layer);
            self.real(10, p[0]);
            self.real(20, p[1]);
            self.real(30, 0.0);
        }
        self.pair(0, "SEQEND");
        self.pair(8, layer);
    }
    fn circle(&mut self, layer: &str, x: f64, y: f64, r: f64) {
        self.pair(0, "CIRCLE");
        self.pair(8, layer);
        self.real(10, x);
        self.real(20, y);
        self.real(30, 0.0);
        self.real(40, r);
    }
    fn line(&mut self, layer: &str, a: [f64; 2], b: [f64; 2]) {
        self.pair(0, "LINE");
        self.pair(8, layer);
        self.real(10, a[0]);
        self.real(20, a[1]);
        self.real(30, 0.0);
        self.real(11, b[0]);
        self.real(21, b[1]);
        self.real(31, 0.0);
    }
    fn text(&mut self, layer: &str, x: f64, y: f64, h: f64, s: &str) {
        let clean: String = s.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '?' }).collect();
        self.pair(0, "TEXT");
        self.pair(8, layer);
        self.real(10, x);
        self.real(20, y);
        self.real(30, 0.0);
        self.real(40, h);
        self.pair(1, &clean);
        self.pair(7, "STANDARD");
    }
}

/// The units stamp written in model space on layer `ANNOT` of the flat-pattern DXF.
pub const DXF_UNITS_STAMP: &str = "UNITS: INCHES (1:1 SCALE) - VERIFY 1.000 IN CALIBRATION BAR";

/// Strict ASCII DXF (AC1009 / R12) laying out every unique flat plate once on layers
/// `OUTER`, `HOLES` and `ANNOT`, with labels and quantities. Units: inches, 1:1.
///
/// R12 defines no drawing-units header variable, so none is written (`$INSUNITS` belongs to
/// AC1015 and later). The unit is instead stamped in model space on layer `ANNOT`
/// ([`DXF_UNITS_STAMP`]) next to a 1.000 in calibration bar a reader can measure.
pub fn export_flanges_dxf(design: &FrameDesign) -> String {
    let plates = design.flat_plates();
    const GAP: f64 = 1.5;
    const ROW_WIDTH: f64 = 60.0;
    const TEXT_H: f64 = 0.18;
    const LABEL_BAND: f64 = 0.9;

    // Row layout.
    let mut placed: Vec<(usize, f64, f64)> = Vec::new();
    let (mut cx, mut cy, mut row_h) = (0.0_f64, 0.0_f64, 0.0_f64);
    let mut ext_max = (1.0_f64, 1.0_f64);
    for (i, p) in plates.iter().enumerate() {
        let (minx, miny, maxx, maxy) = plate_bbox(p);
        let (w, h) = (maxx - minx, maxy - miny);
        // Labels are wider than small flanges; reserve room for them.
        let cell_w = w.max(6.5);
        if cx > 0.0 && cx + cell_w > ROW_WIDTH {
            cx = 0.0;
            cy += row_h + GAP + LABEL_BAND;
            row_h = 0.0;
        }
        placed.push((i, cx - minx, cy + LABEL_BAND - miny));
        ext_max.0 = ext_max.0.max(cx + cell_w);
        ext_max.1 = ext_max.1.max(cy + LABEL_BAND + h);
        cx += cell_w + GAP;
        row_h = row_h.max(h);
    }

    let mut d = Dxf(String::new());
    d.pair(999, "ColdSteel flat patterns - UNITS: INCHES, 1:1 - strict R12, no units header - layers OUTER / HOLES / ANNOT");
    d.pair(0, "SECTION");
    d.pair(2, "HEADER");
    d.pair(9, "$ACADVER");
    d.pair(1, "AC1009");
    d.pair(9, "$INSBASE");
    d.real(10, 0.0);
    d.real(20, 0.0);
    d.real(30, 0.0);
    d.pair(9, "$EXTMIN");
    d.real(10, 0.0);
    d.real(20, 0.0);
    d.real(30, 0.0);
    d.pair(9, "$EXTMAX");
    d.real(10, ext_max.0);
    d.real(20, ext_max.1 + 2.0);
    d.real(30, 0.0);
    d.pair(0, "ENDSEC");

    d.pair(0, "SECTION");
    d.pair(2, "TABLES");
    d.pair(0, "TABLE");
    d.pair(2, "LTYPE");
    d.pair(70, "1");
    d.pair(0, "LTYPE");
    d.pair(2, "CONTINUOUS");
    d.pair(70, "0");
    d.pair(3, "Solid line");
    d.pair(72, "65");
    d.pair(73, "0");
    d.real(40, 0.0);
    d.pair(0, "ENDTAB");
    d.pair(0, "TABLE");
    d.pair(2, "LAYER");
    d.pair(70, "4");
    for (name, color) in [("0", "7"), ("OUTER", "7"), ("HOLES", "1"), ("ANNOT", "3")] {
        d.pair(0, "LAYER");
        d.pair(2, name);
        d.pair(70, "0");
        d.pair(62, color);
        d.pair(6, "CONTINUOUS");
    }
    d.pair(0, "ENDTAB");
    d.pair(0, "TABLE");
    d.pair(2, "STYLE");
    d.pair(70, "1");
    d.pair(0, "STYLE");
    d.pair(2, "STANDARD");
    d.pair(70, "0");
    d.real(40, 0.0);
    d.real(41, 1.0);
    d.real(50, 0.0);
    d.pair(71, "0");
    d.real(42, 0.2);
    d.pair(3, "txt");
    d.pair(4, "");
    d.pair(0, "ENDTAB");
    d.pair(0, "ENDSEC");

    d.pair(0, "SECTION");
    d.pair(2, "BLOCKS");
    d.pair(0, "ENDSEC");

    d.pair(0, "SECTION");
    d.pair(2, "ENTITIES");
    for (i, ox, oy) in &placed {
        let p = &plates[*i];
        let shift = |v: &[f64; 2]| [v[0] + ox, v[1] + oy];
        let outer: Vec<[f64; 2]> = p.outer_polygon_in.iter().map(shift).collect();
        d.polyline("OUTER", &outer);
        for h in &p.holes {
            d.circle("HOLES", h.x_in + ox, h.y_in + oy, h.diameter_in / 2.0);
        }
        for inner in &p.inner_polygons_in {
            let pts: Vec<[f64; 2]> = inner.iter().map(shift).collect();
            d.polyline("HOLES", &pts);
        }
        let (minx, miny, _, _) = plate_bbox(p);
        let (lx, ly) = (minx + ox, miny + oy);
        d.text("ANNOT", lx, ly - 0.30, TEXT_H, &format!("{}  QTY {}  {:.3} IN  {}", p.id, p.quantity, p.thickness_in, p.sheet_group));
        d.text("ANNOT", lx, ly - 0.58, TEXT_H * 0.75, &p.name.replace('"', " IN"));
        d.text("ANNOT", lx, ly - 0.80, TEXT_H * 0.75, &format!("{} / {}", p.weldment, p.material_spec));
    }
    d.text(
        "ANNOT",
        0.0,
        ext_max.1 + 0.4,
        0.25,
        &format!("{} - FLAT PATTERNS - UNITS INCHES - SCALE 1:1 - {} UNIQUE PARTS", design.name, plates.len()),
    );
    // Units stamp and a 1.000 in calibration bar (with end ticks) a reader can measure.
    let bar_y = ext_max.1 + 1.45;
    d.text("ANNOT", 0.0, ext_max.1 + 0.95, 0.25, DXF_UNITS_STAMP);
    d.line("ANNOT", [0.0, bar_y], [1.0, bar_y]);
    d.line("ANNOT", [0.0, bar_y - 0.1], [0.0, bar_y + 0.1]);
    d.line("ANNOT", [1.0, bar_y - 0.1], [1.0, bar_y + 0.1]);
    d.text("ANNOT", 1.15, bar_y - 0.06, TEXT_H, "1.000 IN CALIBRATION BAR (THIS LINE IS EXACTLY ONE INCH LONG)");
    d.pair(0, "ENDSEC");
    d.pair(0, "EOF");
    d.0
}

// ---------------------------------------------------------------------------------------
// Cope wrap SVG
// ---------------------------------------------------------------------------------------

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Label shown on every wrap template for the distance from the cut end to template zero.
fn datum_label(offset_in: f64) -> String {
    format!("DATUM OFFSET FROM CUT END: {offset_in:.3} in")
}

/// Printable 1:1 tube-notching fishmouth wrap templates (print at 100% scale, cut out, wrap
/// around the branch tube with the `CUT END` datum line on the saw-cut end and the seam on
/// the marked line, scribe and notch).
///
/// Every template draws the cut-end datum (the end of the developed centerline length, i.e.
/// the host centerline) below the curve and dimensions the distance from it to template
/// `z = 0`. The page is as wide as the widest template needs
/// (`max(10.5, widest wrap + 1.5)` in), so a large-OD wrap is never clipped by the `viewBox`.
pub fn export_cope_wraps_svg(design: &FrameDesign) -> String {
    struct Template {
        id: String,
        t: CopeWrapTemplate,
        from_square: f64,
        joints: Vec<String>,
    }
    let mut templates: Vec<Template> = Vec::new();
    for c in cope_joints(design) {
        match templates.iter_mut().find(|t| t.id == c.wrap_template_id) {
            Some(t) => t.joints.push(c.joint_id),
            None => templates.push(Template {
                id: c.wrap_template_id,
                // Templates are binned to the nearest 0.5 deg of included angle.
                t: cope_wrap_template(c.branch_od_in, c.branch_wall_in, c.host_od_in, c.template_included_angle_deg, WRAP_SAMPLES),
                from_square: (90.0 - c.template_included_angle_deg).abs(),
                joints: vec![c.joint_id],
            }),
        }
    }

    const MIN_PAGE_W: f64 = 10.5;
    const MARGIN: f64 = 0.4;
    const GAP: f64 = 0.45;
    const HEADER_H: f64 = 1.75; // Title, instructions and calibration bar.
    const TAIL: f64 = 0.75; // Straight tube shown beyond the highest point of the notch.
    const DATUM_PAD: f64 = 0.14; // Room for the datum label under the cut-end line.
    const MIN_CELL_W: f64 = 4.4; // Label text needs this much even under a narrow strip.
    const TEXT_LINE: f64 = 0.125;
    const NOTE_CHARS: usize = 100;

    // The page grows with the widest wrap so nothing is drawn past the viewBox.
    let widest = templates.iter().map(|t| std::f64::consts::PI * t.t.branch_od_in).fold(0.0, f64::max);
    let page_w = MIN_PAGE_W.max(widest + 1.5);

    // Layout pass.
    struct Cell {
        x: f64,
        y: f64,
        w: f64,
        notes: Vec<String>,
    }
    let mut cells: Vec<Cell> = Vec::new();
    let (mut cx, mut cy, mut row_h) = (MARGIN, MARGIN + HEADER_H, 0.0_f64);
    for t in &templates {
        let w = std::f64::consts::PI * t.t.branch_od_in;
        let cell_w = w.max(MIN_CELL_W);
        let notes: Vec<String> = t.t.notes.iter().flat_map(|n| wrap_text(n, NOTE_CHARS.max((cell_w / 0.04) as usize))).collect();
        let h = TAIL + t.t.notch_depth_in + t.t.notch_datum_offset_in.max(0.0) + DATUM_PAD + TEXT_LINE * (5.0 + notes.len() as f64) + 0.1;
        if cx > MARGIN && cx + cell_w > page_w - MARGIN {
            cx = MARGIN;
            cy += row_h + GAP;
            row_h = 0.0;
        }
        cells.push(Cell { x: cx, y: cy, w, notes });
        cx += cell_w + GAP;
        row_h = row_h.max(h);
    }
    let page_h = (cy + row_h + MARGIN).max(3.0);

    let mut s = String::new();
    let _ = writeln!(s, r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}in" height="{h}in" viewBox="0 0 {w} {h}" font-family="Helvetica, Arial, sans-serif">"#,
        w = num(page_w),
        h = num(page_h)
    );
    let _ = writeln!(s, r#"<title>{} - cope wrap templates</title>"#, xml_escape(&design.name));
    let _ = writeln!(s, r##"<rect x="0" y="0" width="{}" height="{}" fill="#ffffff"/>"##, num(page_w), num(page_h));
    let _ = writeln!(
        s,
        r##"<text x="{}" y="{}" font-size="0.16" fill="#000">{} - tube notching wrap templates (1:1, inches)</text>"##,
        num(MARGIN),
        num(MARGIN + 0.12),
        xml_escape(&design.name)
    );
    let instructions = [
        "Print at 100% scale and check the 1 in bar. Saw the tube square to its cut length (developed centerline length = host CENTERLINE).",
        "Wrap the template around the branch tube OD with the dash-dot CUT END line on the saw-cut end and both strip ends on the seam.",
        "Template z = 0 (deepest reach of the notch) is NOT the cut end: it sits the dimensioned DATUM OFFSET back from the cut end, into the tube.",
        "Scribe the solid red curve and remove everything between it and the cut end. Dashed blue = branch ID (OD - 2 x wall) relief line.",
        "0 line = generator in the plane of both tube axes that faces the host tube's START joint (see RFQ.md section 4a for each joint).",
        "Standard fishmouth copes only: no tab or slot features are drawn.",
    ];
    for (i, line) in instructions.iter().enumerate() {
        let _ = writeln!(
            s,
            r##"<text x="{}" y="{}" font-size="0.1" fill="#333">{}</text>"##,
            num(MARGIN),
            num(MARGIN + 0.32 + 0.14 * i as f64),
            xml_escape(line)
        );
    }
    // 1 inch calibration bar.
    let (bx, by) = (MARGIN, MARGIN + 0.32 + 0.14 * instructions.len() as f64 + 0.12);
    let _ = writeln!(
        s,
        r##"<g stroke="#000" stroke-width="0.012" fill="none"><line x1="{x0}" y1="{y}" x2="{x1}" y2="{y}"/><line x1="{x0}" y1="{ya}" x2="{x0}" y2="{yb}"/><line x1="{x1}" y1="{ya}" x2="{x1}" y2="{yb}"/></g>"##,
        x0 = num(bx),
        x1 = num(bx + 1.0),
        y = num(by),
        ya = num(by - 0.06),
        yb = num(by + 0.06)
    );
    let _ = writeln!(s, r##"<text x="{}" y="{}" font-size="0.1" fill="#000">1.000 in calibration bar</text>"##, num(bx + 1.1), num(by + 0.035));

    for (t, c) in templates.iter().zip(&cells) {
        let tpl = &t.t;
        // The notch curve is drawn with the tube body above it: y grows downward in SVG, so the
        // tube end is at the bottom of the strip and the uncut tube runs to the top.
        let top = c.y;
        let base = c.y + TAIL + tpl.notch_depth_in; // deepest notch line (z = 0)
        let offset = tpl.notch_datum_offset_in.max(0.0);
        let datum = base + offset; // cut end of the developed length (host centerline)
        let poly = |curve: &[(f64, f64)]| -> String {
            let mut path = String::new();
            for (i, (sx, z)) in curve.iter().enumerate() {
                let _ = write!(path, "{}{} {} ", if i == 0 { "M" } else { "L" }, num(c.x + sx), num(base - z));
            }
            path.trim_end().to_string()
        };
        let _ = writeln!(s, r#"<g id="{}">"#, xml_escape(&t.id));
        // Strip outline: the paper runs from the cut-end datum line up to the top edge.
        let _ = writeln!(
            s,
            r##"<path d="M{x0} {yd} L{x0} {yt} L{x1} {yt} L{x1} {yd}" stroke="#000" stroke-width="0.008" fill="none"/>"##,
            x0 = num(c.x),
            x1 = num(c.x + c.w),
            yt = num(top),
            yd = num(datum),
        );
        if !tpl.id_curve.is_empty() {
            let _ = writeln!(
                s,
                r##"<path class="id-curve" d="{}" stroke="#1040c0" stroke-width="0.008" stroke-dasharray="0.06 0.04" fill="none"/>"##,
                poly(&tpl.id_curve)
            );
        }
        let _ = writeln!(s, r##"<path class="od-curve" d="{}" stroke="#c00000" stroke-width="0.012" fill="none"/>"##, poly(&tpl.curve));
        // z = 0 reference line.
        let _ = writeln!(
            s,
            r##"<line class="z-zero" x1="{x0}" y1="{y}" x2="{x1}" y2="{y}" stroke="#888" stroke-width="0.005" stroke-dasharray="0.03 0.03"/>"##,
            x0 = num(c.x),
            x1 = num(c.x + c.w),
            y = num(base)
        );
        // Cut-end datum line (dash-dot) and the dimension from it to z = 0.
        let _ = writeln!(
            s,
            r##"<line class="cut-end-datum" x1="{x0}" y1="{y}" x2="{x1}" y2="{y}" stroke="#000" stroke-width="0.012" stroke-dasharray="0.12 0.04 0.02 0.04"/>"##,
            x0 = num(c.x),
            x1 = num(c.x + c.w),
            y = num(datum)
        );
        let dim_x = c.x + c.w * 0.5;
        let _ = writeln!(
            s,
            r##"<g class="datum-dimension" stroke="#006000" stroke-width="0.008" fill="none"><line x1="{x}" y1="{y0}" x2="{x}" y2="{y1}"/><line x1="{xa}" y1="{y0}" x2="{xb}" y2="{y0}"/><line x1="{xa}" y1="{y1}" x2="{xb}" y2="{y1}"/></g>"##,
            x = num(dim_x),
            xa = num(dim_x - 0.06),
            xb = num(dim_x + 0.06),
            y0 = num(base),
            y1 = num(datum)
        );
        let _ = writeln!(
            s,
            r##"<text x="{}" y="{}" font-size="0.07" fill="#555">z = 0</text>"##,
            num(c.x + 0.03),
            num(base - 0.03)
        );
        // Quadrant lines at 0 / 90 / 180 / 270 deg.
        for (q, label) in [(0.0, "0"), (0.25, "90"), (0.5, "180"), (0.75, "270")] {
            let x = c.x + c.w * q;
            let _ = writeln!(
                s,
                r##"<line x1="{x}" y1="{y0}" x2="{x}" y2="{y1}" stroke="#888" stroke-width="0.005" stroke-dasharray="0.05 0.05"/>"##,
                x = num(x),
                y0 = num(top),
                y1 = num(top + TAIL * 0.6)
            );
            let _ = writeln!(s, r##"<text x="{}" y="{}" font-size="0.08" fill="#555">{}</text>"##, num(x + 0.03), num(top + 0.1), label);
        }
        let mut ly = datum + DATUM_PAD;
        let mut text = |s: &mut String, size: &str, fill: &str, weight: &str, body: &str| {
            let _ = writeln!(
                s,
                r##"<text x="{}" y="{}" font-size="{size}" fill="{fill}"{weight}>{}</text>"##,
                num(c.x),
                num(ly),
                xml_escape(body)
            );
            ly += TEXT_LINE;
        };
        text(
            &mut s,
            "0.09",
            "#006000",
            r#" font-weight="bold""#,
            &format!("CUT END (end of cut length = host centerline). {}", datum_label(tpl.notch_datum_offset_in)),
        );
        text(
            &mut s,
            "0.09",
            "#000",
            "",
            &format!(
                "{}: {} OD x {} wall (ID {}) onto {} OD, included {} deg ({} deg from square), qty {}",
                t.id,
                num(tpl.branch_od_in),
                num(tpl.branch_wall_in),
                num(tpl.branch_id_in),
                num(tpl.host_od_in),
                num(tpl.included_angle_deg),
                num(t.from_square),
                t.joints.len()
            ),
        );
        text(
            &mut s,
            "0.07",
            "#444",
            "",
            &format!(
                "wrap width {} in = pi x OD, notch depth {} in, z at 0 line {} in, z at 180 line {} in",
                num(c.w),
                num(tpl.notch_depth_in),
                num(tpl.heel_z_in),
                num(tpl.toe_z_in)
            ),
        );
        if tpl.clamped_or_oversize {
            text(&mut s, "0.1", "#c00000", r#" font-weight="bold""#, "clamped_or_oversize: true - INVALID TEMPLATE, DO NOT CUT");
        }
        let mut joints = t.joints.join(", ");
        let max_chars = ((c.w.max(MIN_CELL_W) / 0.04) as usize).max(40);
        if joints.len() > max_chars {
            joints.truncate(max_chars.saturating_sub(3));
            joints.push_str("...");
        }
        text(&mut s, "0.07", "#444", "", &joints);
        for n in &c.notes {
            let fill = if n.starts_with("INVALID") { "#c00000" } else { "#444" };
            text(&mut s, "0.07", fill, "", n);
        }
        let _ = writeln!(s, "</g>");
    }
    let _ = writeln!(s, "</svg>");
    s
}

/// Greedy word wrap to at most `width` characters a line.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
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

// ---------------------------------------------------------------------------------------
// Mesh exports: STL, OBJ
// ---------------------------------------------------------------------------------------

fn mesh_pos(m: &crate::geometry::RenderMesh, i: u32) -> Vec3 {
    let k = i as usize * 3;
    [m.positions[k] as f64, m.positions[k + 1] as f64, m.positions[k + 2] as f64]
}

/// ASCII STL of the fabricated frame (tubes, flanges, covers), inches. Tire ghosts and
/// bolt-hole markers are excluded. A visual / reference faceted mesh only (STL has no
/// comment syntax, so the label lives in the RFQ, the ZIP README and the OTSF JSON).
pub fn export_stl_ascii(scene: &SceneCapture) -> String {
    let mut s = String::with_capacity(scene.triangle_count * 200);
    s.push_str("solid coldsteel_frame\n");
    for m in scene.meshes.iter().filter(|m| !m.is_decoration()) {
        for t in m.indices.chunks_exact(3) {
            let (a, b, c) = (mesh_pos(m, t[0]), mesh_pos(m, t[1]), mesh_pos(m, t[2]));
            let n = vunit(vcross(vsub(b, a), vsub(c, a)));
            let _ = write!(
                s,
                " facet normal {:.5} {:.5} {:.5}\n  outer loop\n   vertex {:.4} {:.4} {:.4}\n   vertex {:.4} {:.4} {:.4}\n   vertex {:.4} {:.4} {:.4}\n  endloop\n endfacet\n",
                n[0], n[1], n[2], a[0], a[1], a[2], b[0], b[1], b[2], c[0], c[1], c[2]
            );
        }
    }
    s.push_str("endsolid coldsteel_frame\n");
    s
}

/// Wavefront OBJ of the fabricated frame, one object per part, inches, Z-up.
pub fn export_obj(scene: &SceneCapture) -> String {
    let mut s = String::with_capacity(scene.triangle_count * 120);
    s.push_str("# ColdSteel tube frame - units: inches - Z up\n");
    s.push_str("# VISUAL / REFERENCE FACETED MESH ONLY - not manufacturing geometry.\n");
    let _ = writeln!(s, "# {VISUAL_MODEL_NOTE}");
    let mut offset: u32 = 1;
    for m in scene.meshes.iter().filter(|m| !m.is_decoration()) {
        let _ = writeln!(s, "o {}", m.id);
        let _ = writeln!(s, "g {}", slug(&m.weldment));
        for p in m.positions.chunks_exact(3) {
            let _ = writeln!(s, "v {} {} {}", num(p[0] as f64), num(p[1] as f64), num(p[2] as f64));
        }
        for n in m.normals.chunks_exact(3) {
            let _ = writeln!(s, "vn {} {} {}", num(n[0] as f64), num(n[1] as f64), num(n[2] as f64));
        }
        for t in m.indices.chunks_exact(3) {
            let (a, b, c) = (t[0] + offset, t[1] + offset, t[2] + offset);
            let _ = writeln!(s, "f {a}//{a} {b}//{b} {c}//{c}");
        }
        offset += (m.positions.len() / 3) as u32;
    }
    s
}

// ---------------------------------------------------------------------------------------
// STEP AP214
// ---------------------------------------------------------------------------------------

struct StepWriter {
    body: String,
    next: usize,
}

impl StepWriter {
    fn add(&mut self, entity: &str) -> usize {
        let id = self.next;
        self.next += 1;
        let _ = writeln!(self.body, "#{id}={entity};");
        id
    }
}

fn step_real(v: f64) -> String {
    let v = if v.abs() < 5e-6 { 0.0 } else { v };
    let s = format!("{v:.5}");
    let s = s.trim_end_matches('0');
    // STEP reals always carry a decimal point ("1." is valid).
    s.to_string()
}

fn step_str(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control())
        .collect::<String>()
        .replace('\\', "/")
        .replace('\'', "''")
}

fn step_triple(v: Vec3) -> String {
    format!("({},{},{})", step_real(v[0]), step_real(v[1]), step_real(v[2]))
}

/// ISO 10303-21 STEP AP214 file, a VISUAL / REFERENCE faceted mesh (labelled as such in
/// `FILE_DESCRIPTION` and the product description): a `MANIFOLD_SURFACE_SHAPE_REPRESENTATION` holding one
/// `SHELL_BASED_SURFACE_MODEL` (faceted planar faces) per part, plus a
/// `GEOMETRICALLY_BOUNDED_WIREFRAME_SHAPE_REPRESENTATION` with the exact bend centerlines.
/// Units: inches.
pub fn export_step_ap214(design: &FrameDesign, scene: &SceneCapture) -> String {
    let mut w = StepWriter { body: String::with_capacity(scene.triangle_count * 320), next: 1 };
    let name = step_str(&design.name);

    let app = w.add("APPLICATION_CONTEXT('core data for automotive mechanical design processes')");
    w.add(&format!("APPLICATION_PROTOCOL_DEFINITION('international standard','automotive_design',2000,#{app})"));
    let pctx = w.add(&format!("PRODUCT_CONTEXT('',#{app},'mechanical')"));
    let product = w.add(&format!(
        "PRODUCT('{}','{name}','ColdSteel parametric tube frame - VISUAL REFERENCE FACETED MESH, not for manufacturing',(#{pctx}))",
        slug(&design.name)
    ));
    let pdf = w.add(&format!("PRODUCT_DEFINITION_FORMATION('','',#{product})"));
    let pdc = w.add(&format!("PRODUCT_DEFINITION_CONTEXT('part definition',#{app},'design')"));
    let pd = w.add(&format!("PRODUCT_DEFINITION('design','',#{pdf},#{pdc})"));
    let pds = w.add(&format!("PRODUCT_DEFINITION_SHAPE('','',#{pd})"));
    w.add(&format!("PRODUCT_RELATED_PRODUCT_CATEGORY('part',$,(#{product}))"));

    let mm = w.add("(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT(.MILLI.,.METRE.))");
    let conv = w.add(&format!("LENGTH_MEASURE_WITH_UNIT(LENGTH_MEASURE(25.4),#{mm})"));
    let dims = w.add("DIMENSIONAL_EXPONENTS(1.,0.,0.,0.,0.,0.,0.)");
    let inch = w.add(&format!("(CONVERSION_BASED_UNIT('INCH',#{conv})LENGTH_UNIT()NAMED_UNIT(#{dims}))"));
    let rad = w.add("(NAMED_UNIT(*)PLANE_ANGLE_UNIT()SI_UNIT($,.RADIAN.))");
    let sr = w.add("(NAMED_UNIT(*)SI_UNIT($,.STERADIAN.)SOLID_ANGLE_UNIT())");
    let unc = w.add(&format!("UNCERTAINTY_MEASURE_WITH_UNIT(LENGTH_MEASURE(1.E-4),#{inch},'distance_accuracy_value','confusion accuracy')"));
    let ctx = w.add(&format!(
        "(GEOMETRIC_REPRESENTATION_CONTEXT(3)GLOBAL_UNCERTAINTY_ASSIGNED_CONTEXT((#{unc}))GLOBAL_UNIT_ASSIGNED_CONTEXT((#{inch},#{rad},#{sr}))REPRESENTATION_CONTEXT('ColdSteel','3D'))"
    ));

    let origin = w.add("CARTESIAN_POINT('',(0.,0.,0.))");
    let dz = w.add("DIRECTION('',(0.,0.,1.))");
    let dx = w.add("DIRECTION('',(1.,0.,0.))");
    let axis = w.add(&format!("AXIS2_PLACEMENT_3D('',#{origin},#{dz},#{dx})"));

    // ---- Faceted surface models, one open shell per part ----
    let mut models: Vec<usize> = Vec::new();
    for m in scene.meshes.iter().filter(|m| !m.is_decoration()) {
        let mut points: HashMap<(i64, i64, i64), usize> = HashMap::new();
        let mut point_id = |w: &mut StepWriter, p: Vec3| -> usize {
            let key = ((p[0] * 1e4).round() as i64, (p[1] * 1e4).round() as i64, (p[2] * 1e4).round() as i64);
            *points.entry(key).or_insert_with(|| w.add(&format!("CARTESIAN_POINT('',{})", step_triple(p))))
        };
        let tris: Vec<[u32; 3]> = m.indices.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect();
        let mut faces: Vec<usize> = Vec::new();
        let mut i = 0;
        while i < tris.len() {
            let t1 = tris[i];
            let (a, b, c) = (mesh_pos(m, t1[0]), mesh_pos(m, t1[1]), mesh_pos(m, t1[2]));
            let cr = vcross(vsub(b, a), vsub(c, a));
            if vnorm(cr) < 1e-9 {
                i += 1;
                continue;
            }
            let n = vunit(cr);
            let mut loop_pts: Vec<Vec3> = vec![a, b, c];
            let mut used = 1;
            // Merge with the next triangle into one planar quad when they share the diagonal.
            if i + 1 < tris.len() {
                let t2 = tris[i + 1];
                let quad: Option<[u32; 4]> = if t2[0] == t1[0] && t2[1] == t1[2] {
                    Some([t1[0], t1[1], t1[2], t2[2]])
                } else if t2[0] == t1[0] && t2[2] == t1[1] {
                    Some([t1[0], t2[1], t1[1], t1[2]])
                } else {
                    None
                };
                if let Some(q) = quad {
                    let extra = mesh_pos(m, if t2[1] == t1[2] { t2[2] } else { t2[1] });
                    let (p0, p1, p2) = (mesh_pos(m, t2[0]), mesh_pos(m, t2[1]), mesh_pos(m, t2[2]));
                    let n2 = vcross(vsub(p1, p0), vsub(p2, p0));
                    let planar = vdot(vsub(extra, a), n).abs() < 5e-5;
                    if planar && vnorm(n2) > 1e-9 && vdot(vunit(n2), n) > 0.99999 {
                        loop_pts = q.iter().map(|k| mesh_pos(m, *k)).collect();
                        used = 2;
                    }
                }
            }
            let ids: Vec<usize> = loop_pts.iter().map(|p| point_id(&mut w, *p)).collect();
            // Skip faces that collapse after point merging.
            let mut uniq = ids.clone();
            uniq.dedup();
            if uniq.len() >= 3 && uniq.first() != uniq.last() {
                let refs = uniq.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(",");
                let lp = w.add(&format!("POLY_LOOP('',({refs}))"));
                let bound = w.add(&format!("FACE_OUTER_BOUND('',#{lp},.T.)"));
                let dn = w.add(&format!("DIRECTION('',{})", step_triple(n)));
                let dr = w.add(&format!("DIRECTION('',{})", step_triple(vunit(vsub(b, a)))));
                let ax = w.add(&format!("AXIS2_PLACEMENT_3D('',#{},#{dn},#{dr})", uniq[0]));
                let plane = w.add(&format!("PLANE('',#{ax})"));
                faces.push(w.add(&format!("FACE_SURFACE('',(#{bound}),#{plane},.T.)")));
            }
            i += used;
        }
        if faces.is_empty() {
            continue;
        }
        let refs = faces.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(",");
        let shell = w.add(&format!("OPEN_SHELL('{}',({refs}))", step_str(&m.id)));
        models.push(w.add(&format!("SHELL_BASED_SURFACE_MODEL('{}',(#{shell}))", step_str(&m.name))));
    }
    let model_refs = std::iter::once(axis).chain(models.iter().copied()).map(|id| format!("#{id}")).collect::<Vec<_>>().join(",");
    let surf_rep = w.add(&format!("MANIFOLD_SURFACE_SHAPE_REPRESENTATION('{name}',({model_refs}),#{ctx})"));
    w.add(&format!("SHAPE_DEFINITION_REPRESENTATION(#{pds},#{surf_rep})"));

    // ---- Exact centerline wireframe ----
    let mut curves: Vec<usize> = Vec::new();
    for c in &scene.centerlines {
        if c.points.len() < 2 {
            continue;
        }
        let ids: Vec<String> = c
            .points
            .iter()
            .map(|p| format!("#{}", w.add(&format!("CARTESIAN_POINT('',{})", step_triple(*p)))))
            .collect();
        curves.push(w.add(&format!("POLYLINE('{}',({}))", step_str(&c.id), ids.join(","))));
    }
    if !curves.is_empty() {
        let refs = curves.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(",");
        let set = w.add(&format!("GEOMETRIC_CURVE_SET('tube centerlines',({refs}))"));
        let wire_rep = w.add(&format!(
            "GEOMETRICALLY_BOUNDED_WIREFRAME_SHAPE_REPRESENTATION('{name} centerlines',(#{set}),#{ctx})"
        ));
        w.add(&format!("SHAPE_REPRESENTATION_RELATIONSHIP('centerlines','exact tube centerlines',#{surf_rep},#{wire_rep})"));
    }

    let stamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let mut out = String::with_capacity(w.body.len() + 600);
    out.push_str("ISO-10303-21;\nHEADER;\n");
    let _ = writeln!(
        out,
        "FILE_DESCRIPTION(('VISUAL / REFERENCE FACETED MESH ONLY - NOT A MANUFACTURING SOLID','ColdSteel tube frame: open shells of planar facets and a centerline polyline wireframe, inches. No solids, no analytic tube surfaces, no cope cut features.','{}'),'2;1');",
        step_str(VISUAL_MODEL_NOTE).replace(';', ",")
    );
    let _ = writeln!(out, "FILE_NAME('{}.step','{stamp}',('ColdSteel'),('ColdSteel'),'{GENERATOR}','{GENERATOR}','');", slug(&design.name));
    let _ = writeln!(out, "FILE_SCHEMA(('AUTOMOTIVE_DESIGN {{ 1 0 10303 214 1 1 1 1 }}'));");
    out.push_str("ENDSEC;\nDATA;\n");
    out.push_str(&w.body);
    out.push_str("ENDSEC;\nEND-ISO-10303-21;\n");
    out
}

// ---------------------------------------------------------------------------------------
// OSH Cut shorthand JSON (optional adapter)
// ---------------------------------------------------------------------------------------

/// Faithful OSH Cut Tube Designer shorthand JSON (`name`, `joints`, `tubes`, optional `covers`),
/// matching Sloth-Kart's generator output. Purely optional: materials without OSH Cut catalog
/// ids produce `null` profiles and a `_coldsteel_note`.
pub fn export_oshcut_json(design: &FrameDesign) -> Value {
    let mut joints = Map::new();
    for (jid, j) in &design.joints {
        let mut e = Map::new();
        if let Some(c) = &j.cope {
            e.insert("cope".into(), json!({"hostTubeId": c.host_tube_id, "point": c.point}));
        } else {
            e.insert("position".into(), json!(j.position));
        }
        if j.mode == crate::frame::JointMode::Bend {
            e.insert("mode".into(), json!("bend"));
            e.insert("bendRadius".into(), json!(j.bend_radius));
        }
        if let Some(f) = &j.flange {
            let mut fl = Map::new();
            fl.insert("name".into(), json!(f.name));
            fl.insert("sheet".into(), json!(f.oshcut_sheet_id));
            fl.insert("bolt".into(), json!(f.bolt));
            if let Some(p) = &f.plane {
                fl.insert("plane".into(), json!(p));
            }
            e.insert("flange".into(), Value::Object(fl));
        }
        if j.tabs {
            e.insert("tabs".into(), json!(true));
        }
        joints.insert(jid.clone(), Value::Object(e));
    }
    let mut tubes = Map::new();
    for (tid, t) in &design.tubes {
        tubes.insert(
            tid.clone(),
            json!({
                "name": t.name,
                "start": t.start,
                "end": t.end,
                "profile": t.oshcut_profile_id,
                "weldment": t.weldment,
            }),
        );
    }
    let mut out = Map::new();
    out.insert("name".into(), json!(design.name));
    out.insert("joints".into(), Value::Object(joints));
    out.insert("tubes".into(), Value::Object(tubes));
    if !design.covers.is_empty() {
        let mut covers = Map::new();
        for (cid, c) in &design.covers {
            covers.insert(
                cid.clone(),
                json!({
                    "name": c.name,
                    "tubeIds": c.tube_ids,
                    "sheet": c.oshcut_sheet_id,
                    "side": c.side,
                    "jointMargin": c.joint_margin_in,
                }),
            );
        }
        out.insert("covers".into(), Value::Object(covers));
    }
    if design.material.oshcut_ids.is_none() {
        out.insert(
            "_coldsteel_note".into(),
            json!(format!(
                "Material {:?} has no verified OSH Cut catalog ids; profile and sheet ids are null and must be chosen in the OSH Cut catalog.",
                design.material.key
            )),
        );
    }
    Value::Object(out)
}

// ---------------------------------------------------------------------------------------
// ZIP bundle
// ---------------------------------------------------------------------------------------

/// Safety readme shipped next to any G-code in the bundle.
pub const GCODE_SAFETY_README: &str = "\
G-CODE SAFETY NOTICE
====================

The G-code in this folder was generated and replay-verified in software by camlib against a
GENERIC machine model. It has NOT been proven on your machine.

GRBL files are POST-EDITED AFTER that verification: camlib's one 'G43 H1' block is commented
out, because GRBL 1.1h has no tool-length registers. The file header says so. Simulate the
exact file you are about to run.

Z DATUM: G54 Z0 is the UNDERSIDE of the sheet (the table / spoilboard surface), NOT the top
of the sheet. Touch off the tip of the MOUNTED tool, not the spindle nose. The first comment
lines of every program repeat this. Mill programs stop 0.15 mm above Z0 (a protective skin)
unless the job was run with cut_through_spoilboard = true.

Before cutting:
  1. Confirm the controller dialect, units (G20/G21), work offset and sheet origin match your machine.
  2. Confirm feed rate, pierce delay, pierce height and cut height (or spindle speed and tool) for
     your material, thickness and consumables. The values in the header are starting points only.
  3. Confirm kerf / tool diameter compensation and that part spacing clears your kerf.
  4. Run the program as a dry run (torch/laser/spindle off, or raised) and watch the full path.
  5. Keep the feed hold and E-stop within reach, wear eye protection rated for the process, and
     never leave a running thermal cutter unattended.

Flat patterns in flat_patterns.dxf are the authoritative geometry; regenerate toolpaths in your
own CAM if anything above does not match your machine. Use at your own risk.
";

/// Package every export into a single `.zip`: OTSF JSON, BOM CSV, RFQ Markdown, DXF flat
/// patterns, cope wrap SVG, STL, OBJ, STEP, the optional OSH Cut JSON (when the material has
/// catalog ids) and optional verified G-code with its safety readme.
pub fn export_rfq_bundle_zip(
    design: &FrameDesign,
    dfm: &DfmReport,
    scene: &SceneCapture,
    gcode_opt: Option<&str>,
) -> anyhow::Result<Vec<u8>> {
    let mut root = slug(&design.name);
    if root.is_empty() {
        root = "coldsteel_frame".into();
    }
    root.truncate(60);
    let root = format!("{root}_rfq");

    let mut files: Vec<(String, Vec<u8>)> = vec![
        ("RFQ.md".into(), export_rfq_markdown(design, dfm).into_bytes()),
        ("frame.otsf.json".into(), export_otsf_json(design, dfm).into_bytes()),
        ("bom.csv".into(), export_bom_csv(design, dfm).into_bytes()),
        ("flat_patterns.dxf".into(), export_flanges_dxf(design).into_bytes()),
        ("cope_wraps.svg".into(), export_cope_wraps_svg(design).into_bytes()),
        ("frame.step".into(), export_step_ap214(design, scene).into_bytes()),
        ("frame.stl".into(), export_stl_ascii(scene).into_bytes()),
        ("frame.obj".into(), export_obj(scene).into_bytes()),
    ];
    if design.material.oshcut_ids.is_some() {
        files.push((
            "optional/oshcut_design.json".into(),
            serde_json::to_vec_pretty(&export_oshcut_json(design))?,
        ));
    }
    if let Some(g) = gcode_opt {
        files.push(("gcode/flat_parts.nc".into(), g.as_bytes().to_vec()));
        files.push(("gcode/GCODE_SAFETY_README.txt".into(), GCODE_SAFETY_README.as_bytes().to_vec()));
    }
    let steve_proj = crate::steve::export_steve_project(design, dfm);
    for (rel_path, content) in steve_proj.files {
        files.push((format!("stevecad/{rel_path}"), content.into_bytes()));
    }
    let mut readme = String::new();
    let _ = writeln!(readme, "{}", design.name);
    let _ = writeln!(readme, "Open fabrication & RFQ package generated by {GENERATOR} on {}", today());
    let _ = writeln!(readme);
    let _ = writeln!(readme, "All files are open formats in INCHES (Z up, +X forward, +Y driver's left).");
    let _ = writeln!(readme);
    let _ = writeln!(readme, "WHAT TO CUT FROM: {VISUAL_MODEL_NOTE}");
    let _ = writeln!(readme, "  frame.step / frame.stl / frame.obj are VISUAL / REFERENCE FACETED MESHES (no solids, no cope");
    let _ = writeln!(readme, "  features). flat_patterns.dxf is strict R12 with no units header: it is INCHES 1:1; measure the");
    let _ = writeln!(readme, "  1.000 in calibration bar on layer ANNOT after import. Tube joints are standard fishmouth copes;");
    let _ = writeln!(readme, "  no tab-and-slot features are drawn. Cope template zero is offset from the tube's cut end: see");
    let _ = writeln!(readme, "  RFQ.md section 4a. Bend C angles are finished angles: the bender adds springback (section 5).");
    let _ = writeln!(readme);
    let _ = writeln!(readme, "Start with RFQ.md. Contents:");
    for (name, data) in &files {
        let _ = writeln!(readme, "  {name:<34} {:>9} bytes", data.len());
    }
    let _ = writeln!(readme);
    let _ = writeln!(
        readme,
        "Fabricated weight {:.1} lb, {} tube parts, {} flange plates, {} covers. Local DFM: {} errors, {} warnings.",
        dfm.total_weight_lb, dfm.tube_count, dfm.flange_count, dfm.cover_count, dfm.counts.error, dfm.counts.warning
    );
    let _ = writeln!(readme, "Frame design derived from Sloth-Kart (slothworks-studio/sloth-kart).");
    files.insert(0, ("README.txt".into(), readme.into_bytes()));

    let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in &files {
        zw.start_file(format!("{root}/{name}"), opts)?;
        zw.write_all(data)?;
    }
    Ok(zw.finish()?.into_inner())
}

/// Names of every file a bundle for this design contains (relative to the bundle root folder).
pub fn bundle_file_names(design: &FrameDesign, with_gcode: bool) -> Vec<String> {
    let mut v: Vec<String> = [
        "README.txt", "RFQ.md", "frame.otsf.json", "bom.csv", "flat_patterns.dxf", "cope_wraps.svg",
        "frame.step", "frame.stl", "frame.obj",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if design.material.oshcut_ids.is_some() {
        v.push("optional/oshcut_design.json".into());
    }
    if with_gcode {
        v.push("gcode/flat_parts.nc".into());
        v.push("gcode/GCODE_SAFETY_README.txt".into());
    }
    for rel_path in crate::steve::export_steve_project(design, &crate::dfm::analyze_dfm(design))
        .files
        .into_keys()
    {
        v.push(format!("stevecad/{rel_path}"));
    }
    v
}

/// Group the design's cope joints by wrap template id (template id -> joint ids).
pub fn cope_wrap_templates(design: &FrameDesign) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for c in cope_joints(design) {
        out.entry(c.wrap_template_id).or_default().push(c.joint_id);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FrameConfig;
    use crate::dfm::analyze_dfm;
    use crate::frame::build_frame;
    use crate::geometry::compile_scene;

    fn kit(cfg: &FrameConfig) -> (FrameDesign, DfmReport, SceneCapture) {
        let d = build_frame(cfg).unwrap();
        let r = analyze_dfm(&d);
        let s = compile_scene(&d);
        (d, r, s)
    }

    fn pan_cfg() -> FrameConfig {
        FrameConfig { include_belly_pan: true, ..Default::default() }
    }

    #[test]
    fn otsf_json_is_complete() {
        let (d, r, _) = kit(&pan_cfg());
        let v: Value = serde_json::from_str(&export_otsf_json(&d, &r)).unwrap();
        assert_eq!(v["format"], "OTSF");
        assert_eq!(v["version"], "1.0");
        assert_eq!(v["units"]["length"], "in");
        assert_eq!(v["tubes"].as_array().unwrap().len(), 91);
        assert_eq!(v["materials"]["tube"]["spec"], d.material.tube_spec);
        assert_eq!(v["bend_tables"].as_array().unwrap().len(), r.bend_schedules.len());
        assert!(v["bend_tables"][0]["rows"][0]["feed_in"].is_number());
        assert_eq!(v["copes"].as_array().unwrap().len(), r.copes.total);
        assert_eq!(v["flat_plates"].as_array().unwrap().len(), d.flat_plates().len());
        assert!(v["flat_plates"].as_array().unwrap().iter().any(|p| p["id"] == "belly_pan"));
        assert_eq!(v["weldments"].as_array().unwrap().len(), 2);
        assert_eq!(v["hardware"].as_array().unwrap().len(), 6);
        assert_eq!(v["summary"]["dfm_ok"], true);
        let hoop = v["tubes"].as_array().unwrap().iter().find(|t| t["id"] == "cage_hoop").unwrap();
        assert_eq!(hoop["bend_count"], 2);
        assert_eq!(hoop["start"]["type"], "flange");
        assert!(hoop["bom_part_id"].as_str().unwrap().starts_with("B-"));
        // No vendor catalog ids anywhere in the neutral tube list.
        let tubes = serde_json::to_string(&v["tubes"]).unwrap();
        assert!(!tubes.contains("oshcut_profile") && !tubes.contains("\"profile\"") && !tubes.contains("sheet_id"));
    }

    #[test]
    fn otsf_and_rfq_do_not_claim_tab_and_slot_geometry() {
        let (d, r, _) = kit(&pan_cfg());
        let text = export_otsf_json(&d, &r);
        let v: Value = serde_json::from_str(&text).unwrap();
        // FAB-04: no bare `"tabs"` key anywhere in the vendor-neutral model.
        assert!(!text.contains("\"tabs\":"), "OTSF still carries a bare tabs flag");
        assert_eq!(v["tab_and_slot"]["tabs_drawn"], false);
        assert!(v["tab_and_slot"]["note"].as_str().unwrap().contains("oshcut.json"));
        let copes = v["copes"].as_array().unwrap();
        assert!(copes.iter().all(|c| c["tabs_drawn"] == false && c["oshcut_auto_tab_eligible"].is_boolean()));
        assert_eq!(copes.iter().filter(|c| c["oshcut_auto_tab_eligible"] == true).count(), d.joints.values().filter(|j| j.tabs && j.cope.is_some()).count());
        let mut ends = 0;
        for t in v["tubes"].as_array().unwrap() {
            for end in [&t["start"], &t["end"]] {
                if end["type"] == "cope" || end["type"] == "flange" {
                    assert_eq!(end["tabs_drawn"], false, "{end}");
                    assert!(end["oshcut_auto_tab_eligible"].is_boolean());
                    ends += 1;
                }
            }
        }
        assert!(ends > 100);
        let md = export_rfq_markdown(&d, &r).to_lowercase();
        assert!(!md.contains("tab-and-slot eligible") && !md.contains("self-fixturing may be used"));
        assert!(!md.contains("tab-and-slot self-fixturing"));
        assert!(md.contains("no tab or slot features are designed or drawn"));
        assert!(md.contains("standard fishmouth copes"));
        // The OSH Cut adapter (whose backend generates the cuts) still carries its flag.
        assert_eq!(export_oshcut_json(&d)["joints"]["post_fw_lo_L"]["tabs"], true);
    }

    #[test]
    fn bend_schedules_state_start_end_sign_and_springback() {
        let (d, r, _) = kit(&FrameConfig::default());
        let md = export_rfq_markdown(&d, &r);
        for needle in [
            "Load the tube with its start end at `Start XYZ` (`xyz_in[0]`)",
            "from `xyz_in[0]` toward `xyz_in[1]`",
            "Positive B is a right-hand-rule rotation about the incoming feed direction (+L",
            "C is the FINISHED geometric bend angle",
            "springback overbend",
            "3-6 deg",
        ] {
            assert!(md.contains(needle), "RFQ section 5 is missing {needle:?}");
        }
        assert!(!r.bend_schedules.is_empty());
        assert_eq!(md.matches("- **Start XYZ** (load this end").count(), r.bend_schedules.len());
        assert_eq!(md.matches("- **End XYZ** (last point fed)").count(), r.bend_schedules.len());
        let first = &r.bend_schedules[0];
        let (a, b) = (first.xyz_in.first().unwrap(), first.xyz_in.last().unwrap());
        assert!(md.contains(&format!("({:.3}, {:.3}, {:.3}) in", a[0], a[1], a[2])));
        assert!(md.contains(&format!("({:.3}, {:.3}, {:.3}) in", b[0], b[1], b[2])));

        let v: Value = serde_json::from_str(&export_otsf_json(&d, &r)).unwrap();
        let conv = &v["bend_schedules"]["convention"];
        assert!(conv["start_end"].as_str().unwrap().contains("xyz_in[0]"));
        assert!(conv["b_rotation_sign"].as_str().unwrap().contains("right-hand-rule"));
        assert!(conv["c_angle"].as_str().unwrap().contains("springback"));
        assert_eq!(conv["springback_compensation_applied"], false);
        let programs = v["bend_schedules"]["programs"].as_array().unwrap();
        assert_eq!(programs.len(), r.bend_schedules.len());
        for (p, sch) in programs.iter().zip(&r.bend_schedules) {
            assert_eq!(p["start_xyz_in"], json!(sch.xyz_in.first().unwrap()));
            assert_eq!(p["end_xyz_in"], json!(sch.xyz_in.last().unwrap()));
            assert_eq!(p["start_xyz_in"], p["xyz_in"][0]);
            assert_eq!(p["c_is_finished_angle"], true);
        }
        assert_eq!(v["bend_tables"], v["bend_schedules"]["programs"]);
    }

    #[test]
    fn step_stl_are_labelled_visual_and_6061_notes_reach_the_rfq() {
        let (d, r, s) = kit(&FrameConfig { material: "6061_t6".into(), ..Default::default() });
        let md = export_rfq_markdown(&d, &r);
        assert!(md.contains(VISUAL_MODEL_NOTE));
        assert!(md.contains("**visual / reference faceted meshes**"));
        assert!(md.contains("| `frame.step` | **Visual / reference only.**"));
        // DFM-01: the temper warning and the Info HAZ note are both printed.
        assert!(md.contains("### Material & Fabrication Notes"));
        assert!(md.contains("**Warning** `BEND_TEMPER_T6`"));
        assert!(md.contains("**Note** `MATERIAL_NOTE`"));
        assert!(md.contains("heat-affected zone"));
        assert!(!md.contains("No open errors or warnings"));
        // Steel: the subsection is still there, with the welding note, and no temper warning.
        let (ds, rs, _) = kit(&FrameConfig::default());
        let steel = export_rfq_markdown(&ds, &rs);
        assert!(steel.contains("### Material & Fabrication Notes") && steel.contains(&ds.material.fab_note));
        assert!(!steel.contains("BEND_TEMPER_T6"));

        let step = export_step_ap214(&d, &s);
        let header = step.split("DATA;").next().unwrap();
        assert!(header.contains("FILE_DESCRIPTION(('VISUAL / REFERENCE FACETED MESH ONLY - NOT A MANUFACTURING SOLID'"));
        assert!(header.contains("Cut flat plates from DXF, bend & cope tubes from YBC schedule + cope wrap templates, STEP/STL are visual reference geometry."));
        // Header statements stay one statement each (no stray ';' inside the strings).
        assert_eq!(header.matches(";\n").count(), 6, "{header}");
        assert!(export_obj(&s).contains("# VISUAL / REFERENCE FACETED MESH ONLY"));

        let bytes = export_rfq_bundle_zip(&d, &r, &s, None).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let name = archive.file_names().find(|n| n.ends_with("/README.txt")).unwrap().to_string();
        let mut readme = String::new();
        std::io::Read::read_to_string(&mut archive.by_name(&name).unwrap(), &mut readme).unwrap();
        assert!(readme.contains(VISUAL_MODEL_NOTE) && readme.contains("VISUAL / REFERENCE FACETED MESHES"));
    }

    #[test]
    fn bom_csv_has_contract_columns() {
        let (d, r, _) = kit(&pan_cfg());
        let csv = export_bom_csv(&d, &r);
        let mut lines = csv.lines();
        assert_eq!(
            lines.next().unwrap(),
            "Line,PartID,Category,Weldment,Description,Material,Spec,Qty,UnitLength_in,Bends,Weight_lb"
        );
        let rows: Vec<&str> = lines.collect();
        assert_eq!(rows.len(), r.bom_lines.len());
        assert!(rows.iter().any(|l| l.contains(",bent_tube,")));
        assert!(rows.iter().any(|l| l.contains(",flange,")));
        assert!(rows.iter().any(|l| l.contains(",cover,")));
        assert!(rows.iter().any(|l| l.contains(",hardware,")));
        // Quoted fields keep the column count intact.
        for row in &rows {
            let mut cols = 0;
            let mut in_q = false;
            for ch in row.chars() {
                match ch {
                    '"' => in_q = !in_q,
                    ',' if !in_q => cols += 1,
                    _ => {}
                }
            }
            assert_eq!(cols, 10, "{row}");
        }
    }

    #[test]
    fn rfq_markdown_has_every_section() {
        let (d, r, _) = kit(&pan_cfg());
        let md = export_rfq_markdown(&d, &r);
        for needle in [
            "# Request for Quote",
            "Material Specifications",
            "ASTM A519",
            "Tolerances",
            "Tube Cut List",
            "CNC Bend Schedule (YBC / LRA)",
            "| Bend | Y feed (in) | B rotation (deg) | C angle (deg) |",
            "Laser / Plasma Sheet Parts",
            "belly_pan",
            "Fasteners",
            "5/16-18",
            "Weldments",
            "Removable Roll Cage",
            "Please Include in Your Quote",
        ] {
            assert!(md.contains(needle), "RFQ markdown is missing {needle:?}");
        }
        assert!(!md.to_lowercase().contains("osh cut") && !md.to_lowercase().contains("oshcut"));
        // FAB-01: section 4 states the datum and never says "notched from that length".
        assert!(!md.contains("notched from that length"));
        assert!(md.contains("meets the **host tube's centerline**"));
        assert!(md.contains("**`notch_datum_offset_in` back from the cut end, toward the tube body**"));
        assert!(md.contains("| Notch datum offset from cut end (in) |"));
        // One cope row per cope joint, each with its offset; the stock square 1.00-on-1.25
        // post reports 0.375 in.
        let rows: Vec<&str> = md.lines().filter(|l| l.starts_with("| ") && l.contains(" | W-")).collect();
        assert_eq!(rows.len(), r.copes.total);
        let post = rows.iter().find(|l| l.starts_with("| post_fw_lo_L |")).unwrap();
        let cols: Vec<&str> = post.split('|').map(str::trim).collect();
        assert_eq!((cols[6], cols[7], cols[9]), ("90.00", "0.00", "0.375"), "{post}");
        for row in &rows {
            let cols: Vec<&str> = row.split('|').map(str::trim).collect();
            let offset: f64 = cols[9].parse().unwrap_or_else(|_| panic!("no datum offset in {row}"));
            assert!(offset >= 0.0 && cols[14].is_empty(), "{row}");
        }
    }

    #[test]
    fn dxf_is_valid_r12() {
        let (d, _, _) = kit(&pan_cfg());
        let dxf = export_flanges_dxf(&d);
        let lines: Vec<&str> = dxf.lines().collect();
        assert_eq!(lines.len() % 2, 0, "DXF must be code/value pairs");
        let pairs: Vec<(i32, &str)> = lines.chunks(2).map(|c| (c[0].trim().parse().expect("group code"), c[1])).collect();
        assert!(pairs.contains(&(1, "AC1009")));
        assert_eq!(pairs.last().unwrap(), &(0, "EOF"));
        let count = |code: i32, val: &str| pairs.iter().filter(|p| p.0 == code && p.1 == val).count();
        assert_eq!(count(0, "SECTION"), count(0, "ENDSEC"));
        assert_eq!(count(0, "POLYLINE"), count(0, "SEQEND"));
        let plates = d.flat_plates();
        let slots: usize = plates.iter().map(|p| p.inner_polygons_in.len()).sum();
        let holes: usize = plates.iter().map(|p| p.holes.len()).sum();
        assert_eq!(count(0, "POLYLINE"), plates.len() + slots);
        assert_eq!(count(0, "CIRCLE"), holes);
        // Three labels a plate, the title, the units stamp and the calibration bar label.
        assert_eq!(count(0, "TEXT"), plates.len() * 3 + 3);
        // Strict R12: no drawing-units header variable (that is AC1015+), no other
        // post-R12 header variables or entity types.
        assert!(!dxf.contains("$INSUNITS") && !dxf.contains("$MEASUREMENT") && !dxf.contains("LWPOLYLINE"));
        let header_vars: Vec<&str> = pairs.iter().filter(|p| p.0 == 9).map(|p| p.1).collect();
        assert_eq!(header_vars, ["$ACADVER", "$INSBASE", "$EXTMIN", "$EXTMAX"]);
        // The unit is stamped in model space on ANNOT, with a measurable 1.000 in bar.
        assert_eq!(DXF_UNITS_STAMP, "UNITS: INCHES (1:1 SCALE) - VERIFY 1.000 IN CALIBRATION BAR");
        let stamp = pairs.iter().position(|p| p == &(1, DXF_UNITS_STAMP)).expect("units stamp");
        let text_start = pairs[..stamp].iter().rposition(|p| p == &(0, "TEXT")).unwrap();
        assert_eq!(pairs[text_start + 1], (8, "ANNOT"));
        assert_eq!(count(0, "LINE"), 3);
        let mut bar_lengths = vec![];
        for (i, p) in pairs.iter().enumerate().filter(|(_, p)| **p == (0, "LINE")) {
            let _ = p;
            assert_eq!(pairs[i + 1], (8, "ANNOT"));
            let val = |code: i32| -> f64 { pairs[i + 1..i + 8].iter().find(|q| q.0 == code).unwrap().1.parse().unwrap() };
            bar_lengths.push((val(11) - val(10)).hypot(val(21) - val(20)));
        }
        assert!((bar_lengths[0] - 1.0).abs() < 1e-9, "calibration bar is {} in", bar_lengths[0]);
        for layer in ["OUTER", "HOLES", "ANNOT"] {
            assert!(count(2, layer) == 1 && count(8, layer) > 0, "layer {layer}");
        }
        assert!(dxf.contains("FLG-01  QTY"));
        assert!(dxf.contains("belly_pan  QTY 1"));
    }

    #[test]
    fn cope_wrap_curve_is_true_cylinder_intersection() {
        // Square cope of equal tubes: depth = r, symmetric saddle with two lobes.
        let c = cope_wrap_curve(1.0, 1.0, 90.0, 360);
        assert!((c.last().unwrap().0 - std::f64::consts::PI).abs() < 1e-12);
        let depth = c.iter().map(|p| p.1).fold(0.0, f64::max);
        assert!((depth - 0.5).abs() < 1e-9, "{depth}");
        assert!((c[0].1 - 0.5).abs() < 1e-9 && c[90].1.abs() < 1e-9 && (c[180].1 - 0.5).abs() < 1e-9);
        // 1.0 onto 1.25 square: z(theta) = sqrt(R^2 - r^2 sin^2) -> depth R - sqrt(R^2 - r^2).
        let c = cope_wrap_curve(1.0, 1.25, 90.0, 360);
        let depth = c.iter().map(|p| p.1).fold(0.0, f64::max);
        assert!((depth - (0.625 - (0.625f64.powi(2) - 0.25).sqrt())).abs() < 1e-9);
        // Angled copes get deeper and lose the two-lobe symmetry.
        let a = cope_wrap_curve(1.0, 1.25, 45.0, 360);
        let depth45 = a.iter().map(|p| p.1).fold(0.0, f64::max);
        assert!(depth45 > 1.0 && (a[0].1 - a[180].1).abs() > 0.9);
    }

    /// FAB-01: template zero is not the cut end. The stock joint (1.00 in branch square on a
    /// 1.25 in host) has its zero exactly sqrt(0.625^2 - 0.5^2) = 0.375 in short of it.
    #[test]
    fn notch_datum_offset_is_the_pre_shift_minimum() {
        let exact = (0.625f64.powi(2) - 0.5f64.powi(2)).sqrt();
        assert!((exact - 0.375).abs() < 1e-12);
        let t = cope_wrap_template(1.0, 0.095, 1.25, 90.0, 360);
        assert!((t.notch_datum_offset_in - exact).abs() < 1e-12, "{}", t.notch_datum_offset_in);
        assert!((t.notch_depth_in - 0.25).abs() < 1e-12);
        assert!(!t.clamped_or_oversize);
        // Offset + template z is the true distance from the host centerline, everywhere:
        // at the heel/toe (theta = 0, pi) the branch meets the host at R = 0.625.
        assert!((t.notch_datum_offset_in + t.heel_z_in - 0.625).abs() < 1e-12);
        assert!((t.notch_datum_offset_in + t.toe_z_in - 0.625).abs() < 1e-12);
        // Equal square tubes are the one case with zero offset (which used to hide the bug).
        assert!(cope_wrap_template(1.0, 0.095, 1.0, 90.0, 360).notch_datum_offset_in.abs() < 1e-12);

        // Every cope row of the real design reports it, and the stock post matches.
        let (d, r, _) = kit(&FrameConfig::default());
        let copes = cope_joints(&d);
        assert_eq!(copes.len(), r.copes.total);
        let post = copes.iter().find(|c| c.joint_id == "post_fw_lo_L").unwrap();
        assert_eq!((post.branch_od_in, post.host_od_in), (1.0, 1.25));
        assert!((post.included_angle_deg - 90.0).abs() < 1e-9);
        assert!((post.notch_datum_offset_in - 0.375).abs() < 1e-4, "{}", post.notch_datum_offset_in);
        let v: Value = serde_json::from_str(&export_otsf_json(&d, &r)).unwrap();
        for c in v["copes"].as_array().unwrap() {
            assert!(c["notch_datum_offset_in"].as_f64().unwrap() >= 0.0, "{c}");
            assert!(c["included_angle_deg"].is_number() && c["wrap_template_id"].is_string());
            assert_eq!(c["clamped_or_oversize"], false);
        }
        let row = v["copes"].as_array().unwrap().iter().find(|c| c["joint_id"] == "post_fw_lo_L").unwrap();
        assert_eq!(row["notch_datum_offset_in"], 0.375);
        assert!(v["cope_convention"]["template_zero"].as_str().unwrap().contains("NOT the cut end"));
    }

    /// FAB-02: the heel (theta = 0) and toe (theta = pi) are analytically exact for acute AND
    /// obtuse joints, and an obtuse joint is not drawn as its acute mirror.
    #[test]
    fn obtuse_and_acute_copes_have_exact_heel_and_toe() {
        let (r, big_r) = (0.5_f64, 0.625_f64);
        let (s45, c45) = 45f64.to_radians().sin_cos();
        // Distances from the host centerline along the branch axis.
        let near = (big_r - r * c45) / s45; // 0.38388...
        let far = (big_r + r * c45) / s45; // 1.38388...
        assert!((near - 0.383_883_476_483_184_4).abs() < 1e-12 && (far - 1.383_883_476_483_184_4).abs() < 1e-12);

        let acute = cope_wrap_template(1.0, 0.095, 1.25, 45.0, 360);
        let obtuse = cope_wrap_template(1.0, 0.095, 1.25, 135.0, 360);
        // Acute (branch leans toward the host's end): theta = 0 faces the host's start, the
        // open side, and is the long point side; theta = pi is the short side.
        assert!((acute.notch_datum_offset_in + acute.heel_z_in - near).abs() < 1e-12);
        assert!((acute.notch_datum_offset_in + acute.toe_z_in - far).abs() < 1e-12);
        // Obtuse (branch leans toward the host's start): exactly the other way round.
        assert!((obtuse.notch_datum_offset_in + obtuse.heel_z_in - far).abs() < 1e-12);
        assert!((obtuse.notch_datum_offset_in + obtuse.toe_z_in - near).abs() < 1e-12);
        // In template coordinates: z(0) and z(pi) swap, by exactly 2 r cos(45) / sin(45) = 1.
        assert!((acute.toe_z_in - acute.heel_z_in - 1.0).abs() < 1e-12);
        assert!((obtuse.heel_z_in - obtuse.toe_z_in - 1.0).abs() < 1e-12);
        assert!((acute.heel_z_in - obtuse.toe_z_in).abs() < 1e-12);
        assert!((acute.toe_z_in - obtuse.heel_z_in).abs() < 1e-12);
        // The old fold drew 135 as 45: the two curves must differ by ~1 in on the 0 line.
        assert!((acute.curve[0].1 - obtuse.curve[0].1).abs() > 0.99);
        // The obtuse curve is the acute one clocked half a turn; same depth, same datum.
        for i in 0..=360 {
            assert!((obtuse.curve[i].1 - acute.curve[(i + 180) % 360].1).abs() < 1e-12, "station {i}");
        }
        assert!((acute.notch_datum_offset_in - obtuse.notch_datum_offset_in).abs() < 1e-12);
        assert!((acute.notch_depth_in - obtuse.notch_depth_in).abs() < 1e-12);
        // The deepest reach is near, but not on, the 0 line: the offset is a true minimum.
        assert!(acute.notch_datum_offset_in <= near && acute.notch_datum_offset_in > near - 0.01);

        // The design keeps the fold only for the AWS perpendicularity check.
        let (d, _, _) = kit(&FrameConfig::default());
        let copes = cope_joints(&d);
        assert!(copes.iter().any(|c| c.included_angle_deg > 90.5) && copes.iter().any(|c| c.included_angle_deg < 89.5));
        for c in &copes {
            assert!((c.angle_from_square_deg - (90.0 - c.included_angle_deg).abs()).abs() < 0.011, "{c:?}");
            // Rows of an obtuse joint have the long (low z) side on the 180 line.
            if c.included_angle_deg > 90.5 {
                assert!(c.heel_z_in > c.toe_z_in, "{c:?}");
            } else if c.included_angle_deg < 89.5 {
                assert!(c.heel_z_in < c.toe_z_in, "{c:?}");
            }
            // The 0 line direction is perpendicular to the branch and faces the host's start.
            let (b0, b1) = d.tube_endpoints(&c.branch_tube_id).unwrap();
            let (h0, h1) = d.tube_endpoints(&c.host_tube_id).unwrap();
            assert!(vdot(c.seam_zero_dir_xyz, vunit(vsub(b1, b0))).abs() < 1e-3, "{c:?}");
            assert!(vdot(c.seam_zero_dir_xyz, vsub(h1, h0)) < 0.0, "{c:?}");
        }
    }

    /// FAB-06: nothing is silently flattened.
    #[test]
    fn oversize_branch_and_out_of_range_angles_are_flagged_not_silently_clamped() {
        let good = cope_wrap_template(1.0, 0.095, 1.25, 60.0, 96);
        assert!(!good.clamped_or_oversize);
        assert!((good.branch_id_in - 0.81).abs() < 1e-12);
        assert!(good.notes.iter().any(|n| n.contains("ID 0.81 in (OD - 2 x 0.095 wall)")), "{:?}", good.notes);
        assert!(good.notes.iter().any(|n| n.contains("no kerf or fit-up gap allowance")));
        // The inner wall meets the host later than the OD does: it needs relief.
        assert_eq!(good.id_curve.len(), good.curve.len());
        assert!(good.id_relief_max_in > 0.01 && good.id_relief_max_in < 0.2, "{}", good.id_relief_max_in);

        let big = cope_wrap_template(1.25, 0.095, 1.0, 90.0, 96);
        assert!(big.clamped_or_oversize);
        assert!(big.notes.iter().any(|n| n.starts_with("INVALID TEMPLATE") && n.contains("larger than host OD")));
        for bad in [2.0, 178.0, f64::NAN] {
            let t = cope_wrap_template(1.0, 0.095, 1.25, bad, 96);
            assert!(t.clamped_or_oversize, "{bad}");
            assert!(t.curve.iter().all(|p| p.1.is_finite()));
            assert!(t.notes.iter().any(|n| n.starts_with("INVALID TEMPLATE")));
        }
        assert!(!cope_wrap_template(1.0, 0.095, 1.25, 5.0, 96).clamped_or_oversize);
        assert!(!cope_wrap_template(1.0, 0.095, 1.25, 175.0, 96).clamped_or_oversize);

        // In a design: a primary coped onto a secondary is flagged on the cope row, the
        // RFQ row, the SVG template and by DFM.
        let (mut d, _, _) = kit(&FrameConfig::default());
        let branch = cope_joints(&d).into_iter().find(|c| c.joint_id == "post_fw_lo_L").unwrap().branch_tube_id;
        d.tubes.get_mut(&branch).unwrap().od_in = 1.5;
        let r = analyze_dfm(&d);
        let row = cope_joints(&d).into_iter().find(|c| c.branch_tube_id == branch && c.host_od_in < 1.5).unwrap();
        assert!(row.clamped_or_oversize);
        assert!(r.issues.iter().any(|i| i.code == "COPE_BRANCH_OVERSIZE" && i.severity == Severity::Warning));
        assert!(export_cope_wraps_svg(&d).contains("clamped_or_oversize: true - INVALID TEMPLATE, DO NOT CUT"));
        assert!(export_rfq_markdown(&d, &r).contains("**INVALID TEMPLATE: DO NOT CUT**"));
    }

    /// Every x / y coordinate drawn in the SVG, with the viewBox size.
    fn svg_extent(svg: &str) -> ((f64, f64), Vec<f64>, Vec<f64>) {
        let vb = svg.split("viewBox=\"").nth(1).unwrap().split('"').next().unwrap();
        let v: Vec<f64> = vb.split(' ').map(|n| n.parse().unwrap()).collect();
        assert_eq!((v[0], v[1]), (0.0, 0.0));
        let (mut xs, mut ys) = (vec![], vec![]);
        for (attrs, out) in [(["x=\"", "x1=\"", "x2=\""], &mut xs), (["y=\"", "y1=\"", "y2=\""], &mut ys)] {
            for attr in attrs {
                for piece in svg.split(&format!(" {attr}")).skip(1) {
                    out.push(piece.split('"').next().unwrap().parse::<f64>().unwrap());
                }
            }
        }
        for d_attr in svg.split(" d=\"").skip(1) {
            let nums: Vec<f64> = d_attr
                .split('"')
                .next()
                .unwrap()
                .split([' ', 'M', 'L'])
                .filter(|t| !t.is_empty())
                .map(|t| t.parse().unwrap())
                .collect();
            assert_eq!(nums.len() % 2, 0);
            for pair in nums.chunks(2) {
                xs.push(pair[0]);
                ys.push(pair[1]);
            }
        }
        ((v[2], v[3]), xs, ys)
    }

    #[test]
    fn cope_wraps_svg_is_one_to_one() {
        let (d, r, _) = kit(&FrameConfig::default());
        let svg = export_cope_wraps_svg(&d);
        assert!(svg.starts_with("<?xml"));
        assert!(svg.contains(r#"width="10.5in""#) && svg.contains(r#"viewBox="0 0 10.5 "#));
        assert!(svg.trim_end().ends_with("</svg>"));
        let templates = cope_wrap_templates(&d);
        assert!(templates.len() >= 5 && templates.len() <= 40, "{} templates", templates.len());
        assert_eq!(templates.values().map(Vec::len).sum::<usize>(), r.copes.total);
        assert_eq!(svg.matches("<g id=\"W-").count(), templates.len());
        assert!(svg.contains("1 OD x 0.083 wall (ID 0.834) onto 1.25 OD, included 90 deg (0 deg from square)"));
        assert!(svg.contains("wrap width 3.1416 in"));
        assert_eq!(svg.matches("<g").count(), svg.matches("</g>").count());
        // FAB-01: every template draws the cut-end datum line and dimensions z = 0 from it.
        assert_eq!(svg.matches(r#"class="cut-end-datum""#).count(), templates.len());
        assert_eq!(svg.matches(r#"class="datum-dimension""#).count(), templates.len());
        assert_eq!(svg.matches("DATUM OFFSET FROM CUT END: ").count(), templates.len());
        assert!(svg.contains("DATUM OFFSET FROM CUT END: 0.375 in"));
        assert_eq!(svg.matches(r#"class="od-curve""#).count(), templates.len());
        assert_eq!(svg.matches(r#"class="id-curve""#).count(), templates.len());
        // The datum line sits below z = 0 by exactly the stated offset, at 1:1.
        let g = svg.split("<g id=\"W-").find(|g| g.contains("DATUM OFFSET FROM CUT END: 0.375 in")).unwrap();
        let y_of = |class: &str| -> f64 {
            let line = g.lines().find(|l| l.contains(&format!("class=\"{class}\""))).unwrap();
            line.split(" y1=\"").nth(1).unwrap().split('"').next().unwrap().parse().unwrap()
        };
        assert!((y_of("cut-end-datum") - y_of("z-zero") - 0.375).abs() < 2e-4);
        // Nothing is drawn outside the page.
        let ((w, h), xs, ys) = svg_extent(&svg);
        assert!(xs.iter().all(|x| (0.0..=w).contains(x)) && ys.iter().all(|y| (0.0..=h).contains(y)));
    }

    /// FAB-07: a 4 in OD tube (12.57 in wrap) does not fall off a 10.5 in page.
    #[test]
    fn wide_wraps_grow_the_page_instead_of_clipping() {
        let (mut d, _, _) = kit(&FrameConfig::default());
        let cope = cope_joints(&d).into_iter().find(|c| c.joint_id == "post_fw_lo_L").unwrap();
        d.tubes.get_mut(&cope.branch_tube_id).unwrap().od_in = 4.0;
        d.tubes.get_mut(&cope.branch_tube_id).unwrap().wall_in = 0.12;
        d.tubes.get_mut(&cope.host_tube_id).unwrap().od_in = 4.5;
        let wide: Vec<CopeJoint> = cope_joints(&d).into_iter().filter(|c| c.branch_od_in == 4.0).collect();
        assert!(!wide.is_empty());
        let svg = export_cope_wraps_svg(&d);
        let ((w, h), xs, ys) = svg_extent(&svg);
        let wrap = std::f64::consts::PI * 4.0;
        assert!((w - (wrap + 1.5)).abs() < 1e-3, "page width {w}");
        assert!(svg.contains(&format!(r#"width="{}in""#, num(w))));
        // The widest strip really is drawn (its right seam is a full wrap from its left)...
        let g = svg.split("<g id=\"").find(|g| g.contains("4 OD x 0.12 wall (ID 3.76) onto 4.5 OD")).expect("4 in template");
        let curve = g.split("class=\"od-curve\" d=\"").nth(1).unwrap().split('"').next().unwrap();
        let s: Vec<f64> = curve
            .split([' ', 'M', 'L'])
            .filter(|t| !t.is_empty())
            .map(|t| t.parse().unwrap())
            .step_by(2)
            .collect();
        assert_eq!(s.len(), WRAP_SAMPLES + 1);
        assert!((s.last().unwrap() - s[0] - wrap).abs() < 1e-3);
        // ...and every `s` coordinate of every template lies inside the viewBox.
        assert!(s.iter().all(|x| *x >= 0.0 && *x <= w), "4 in wrap clipped: {:?} vs width {w}", s.last());
        assert!(xs.iter().all(|x| (0.0..=w).contains(x)), "x outside the viewBox (width {w})");
        assert!(ys.iter().all(|y| (0.0..=h).contains(y)), "y outside the viewBox (height {h})");
        // The stock page is unchanged.
        let (stock, _, _) = kit(&FrameConfig::default());
        assert!(export_cope_wraps_svg(&stock).contains(r#"width="10.5in""#));
    }

    #[test]
    fn stl_and_obj_are_well_formed() {
        let (_, _, s) = kit(&pan_cfg());
        let solid_tris: usize = s.meshes.iter().filter(|m| !m.is_decoration()).map(|m| m.triangle_count()).sum();
        let stl = export_stl_ascii(&s);
        assert!(stl.starts_with("solid coldsteel_frame\n") && stl.ends_with("endsolid coldsteel_frame\n"));
        assert_eq!(stl.matches("facet normal").count(), solid_tris);
        assert_eq!(stl.matches("vertex").count(), solid_tris * 3);
        assert!(!stl.contains("NaN") && !stl.contains("inf"));

        let obj = export_obj(&s);
        let nv = obj.lines().filter(|l| l.starts_with("v ")).count();
        let nn = obj.lines().filter(|l| l.starts_with("vn ")).count();
        let nf = obj.lines().filter(|l| l.starts_with("f ")).count();
        assert_eq!(nv, nn);
        assert_eq!(nf, solid_tris);
        assert_eq!(obj.lines().filter(|l| l.starts_with("o ")).count(), s.meshes.iter().filter(|m| !m.is_decoration()).count());
        // Every face index is in range.
        for l in obj.lines().filter(|l| l.starts_with("f ")) {
            for tok in l[2..].split(' ') {
                let idx: usize = tok.split("//").next().unwrap().parse().unwrap();
                assert!(idx >= 1 && idx <= nv);
            }
        }
        assert!(!obj.contains("tire_"));
    }

    #[test]
    fn step_is_structurally_valid() {
        let (d, _, s) = kit(&pan_cfg());
        let step = export_step_ap214(&d, &s);
        assert!(step.starts_with("ISO-10303-21;\nHEADER;\n"));
        assert!(step.ends_with("ENDSEC;\nEND-ISO-10303-21;\n"));
        assert!(step.contains("FILE_SCHEMA(('AUTOMOTIVE_DESIGN { 1 0 10303 214 1 1 1 1 }'));"));
        for needle in [
            "MANIFOLD_SURFACE_SHAPE_REPRESENTATION",
            "SHELL_BASED_SURFACE_MODEL",
            "GEOMETRICALLY_BOUNDED_WIREFRAME_SHAPE_REPRESENTATION",
            "SHAPE_DEFINITION_REPRESENTATION",
            "CONVERSION_BASED_UNIT('INCH'",
            "FACE_SURFACE",
            "POLYLINE('cage_hoop'",
        ] {
            assert!(step.contains(needle), "STEP is missing {needle}");
        }
        // Every entity id is defined exactly once, in order, and every reference resolves.
        let data = step.split("DATA;\n").nth(1).unwrap();
        let mut defined = 0usize;
        let mut max_ref = 0usize;
        for line in data.lines().filter(|l| l.starts_with('#')) {
            assert!(line.ends_with(';'), "{line}");
            let (id, rest) = line[1..].split_once('=').unwrap();
            defined += 1;
            assert_eq!(id.parse::<usize>().unwrap(), defined);
            assert_eq!(rest.matches('(').count(), rest.matches(')').count(), "{line}");
            let bytes = rest.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'#' {
                    let mut j = i + 1;
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    max_ref = max_ref.max(rest[i + 1..j].parse::<usize>().unwrap());
                    i = j;
                } else {
                    i += 1;
                }
            }
        }
        assert!(defined > 10_000 && max_ref <= defined);
        assert_eq!(step.matches("SHELL_BASED_SURFACE_MODEL(").count(), s.meshes.iter().filter(|m| !m.is_decoration()).count());
        assert_eq!(step.matches("=POLYLINE(").count(), 91);
        assert!(step.len() < 16_000_000, "STEP is {} bytes", step.len());
    }

    #[test]
    fn oshcut_json_matches_shorthand_format() {
        let (d, _, _) = kit(&pan_cfg());
        let v = export_oshcut_json(&d);
        let obj = v.as_object().unwrap();
        assert_eq!(obj.keys().map(String::as_str).collect::<Vec<_>>(), vec!["covers", "joints", "name", "tubes"]);
        assert_eq!(v["tubes"].as_object().unwrap().len(), 113);
        assert_eq!(v["joints"].as_object().unwrap().len(), 190);
        assert_eq!(
            v["tubes"]["cage_downbar_L"],
            json!({"name": "Rear Cage Downbar L", "start": "cage_rear_flange_L", "end": "cage_down_top_L", "profile": 278, "weldment": "Removable Roll Cage"})
        );
        assert_eq!(v["joints"]["main_low_L_j1"], json!({"position": [42.0, 10.0, 0.625], "mode": "bend", "bendRadius": 3.75}));
        assert_eq!(
            v["joints"]["post_fw_lo_L"],
            json!({"cope": {"hostTubeId": "main_low_L_s0", "point": [9.0, 10.0, 0.625]}, "tabs": true})
        );
        assert_eq!(
            v["joints"]["cage_rear_flange_R"],
            json!({"position": [-8.0, -10.0, 14.5], "flange": {"name": "Roll Cage Rear Flange R", "sheet": 41, "bolt": "5/16", "plane": "cage_rear_stub_R"}})
        );
        assert_eq!(v["covers"]["belly_pan"]["sheet"], 4);
        assert_eq!(v["covers"]["belly_pan"]["jointMargin"], 0.125);
        // Aluminum has no catalog ids: still exports, flagged, never required.
        let (al, _, _) = kit(&FrameConfig { material: "6061_t6".into(), ..Default::default() });
        let v = export_oshcut_json(&al);
        assert!(v["tubes"]["fw_diag"]["profile"].is_null());
        assert!(v["_coldsteel_note"].is_string());
    }

    #[test]
    fn zip_bundle_contains_everything() {
        let (d, r, s) = kit(&pan_cfg());
        let bytes = export_rfq_bundle_zip(&d, &r, &s, Some("G21\nG90\nM2\n")).unwrap();
        assert_eq!(&bytes[..4], b"PK\x03\x04");
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let expected = bundle_file_names(&d, true);
        assert_eq!(archive.len(), expected.len());
        assert_eq!(expected.len(), 20);
        assert!(expected.iter().any(|n| n == "stevecad/main.py"));
        for name in &expected {
            let path = format!("sloth_kart_modular_frame_wb_64x50_in_rfq/{name}");
            let mut f = archive.by_name(&path).unwrap_or_else(|_| panic!("missing {path}"));
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut f, &mut buf).unwrap();
            assert!(!buf.is_empty(), "{name} is empty");
            if name == "gcode/flat_parts.nc" {
                assert_eq!(buf, b"G21\nG90\nM2\n");
            }
            if name == "frame.otsf.json" || name == "optional/oshcut_design.json" {
                serde_json::from_slice::<Value>(&buf).unwrap();
            }
        }
        // Without G-code and without OSH Cut ids the optional files are simply absent.
        let (d, r, s) = kit(&FrameConfig { material: "6061_t6".into(), ..Default::default() });
        let bytes = export_rfq_bundle_zip(&d, &r, &s, None).unwrap();
        let archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(archive.len(), 16);
        assert!(archive.file_names().any(|n| n.ends_with("stevecad/main.py")));
        assert!(archive.file_names().all(|n| !n.contains("oshcut") && !n.contains("gcode")));
    }

    #[test]
    fn exports_follow_custom_tubes() {
        let mut cfg = FrameConfig::default();
        cfg.apply_patch(
            &serde_json::from_value(json!({
                "add_custom_tubes": [{"id": "wing_stay", "name": "Wing Stay",
                    "points": [[-10.5, 0.0, 11.5], [-14.0, 0.0, 20.0], [-14.0, 0.0, 30.0]],
                    "flange_end": {"bolt": "3/8"}}]
            }))
            .unwrap(),
        );
        let (d, r, s) = kit(&cfg);
        let otsf: Value = serde_json::from_str(&export_otsf_json(&d, &r)).unwrap();
        let t = otsf["tubes"].as_array().unwrap().iter().find(|t| t["id"] == "wing_stay").unwrap();
        assert_eq!((t["bend_count"].as_u64(), t["start"]["type"].as_str(), t["end"]["type"].as_str()), (Some(1), Some("cope"), Some("flange")));
        assert!(export_bom_csv(&d, &r).contains("Wing Stay"));
        assert!(export_rfq_markdown(&d, &r).contains("Custom Accessory"));
        assert!(export_step_ap214(&d, &s).contains("POLYLINE('wing_stay'"));
        assert!(export_obj(&s).contains("o wing_stay\n"));
        assert!(export_oshcut_json(&d)["tubes"]["wing_stay_s0"].is_object());
    }
}
