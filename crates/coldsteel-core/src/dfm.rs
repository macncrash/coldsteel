//! Local, zero-cloud Open DFM Analyzer.
//!
//! Validates bends, copes, tire clearance and basic tube sanity, and produces weights,
//! weldment breakdowns, deduplicated YBC bend schedules and a BOM.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::frame::{
    bolt_edge_distance_in, bolt_nominal_dia_in, plate_net_area_in2, point_segment_distance, BentRunDef,
    FrameDesign, AUTO_TAB_MAX_DEG, TUBE_BORE_CLEARANCE_IN,
};
use crate::geometry::{
    compute_bend_schedule, compute_run_path, schedule_signature, tire_ghosts, vadd, vdist, vdot, vscale, vsub,
    BendSchedule, RunPath, Vec3, ARC_SEGMENTS, MIN_BEND_ANGLE_DEG,
};
use crate::materials::{plate_weight_lb, tube_weight_lb};
use crate::rfq::{COPE_MAX_INCLUDED_DEG, COPE_MIN_INCLUDED_DEG};

/// Maximum bend angle a rotary-draw bender can form in one hit.
pub const MAX_BEND_ANGLE_DEG: f64 = 175.0;
/// Bends beyond this need extra springback / die clearance attention.
pub const WARN_BEND_ANGLE_DEG: f64 = 135.0;
/// AWS D1.1 prequalified tubular connections need a branch angle >= 30 deg (<= 60 deg from square).
pub const MAX_COPE_FROM_SQUARE_DEG: f64 = 60.0;
/// Required air gap between any tube surface and a tire envelope, inches.
pub const TIRE_CLEARANCE_MARGIN_IN: f64 = 1.0;
/// Front tire steering lock used for the swept envelope, degrees.
pub const STEER_SWEEP_DEG: f64 = 30.0;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DfmIssue {
    pub severity: Severity,
    /// Stable machine code, e.g. `"BEND_TANGENT_OVERLAP"`.
    pub code: String,
    pub message: String,
    pub part_id: Option<String>,
    pub joint_id: Option<String>,
    pub location: Option<Vec3>,
    pub value: Option<f64>,
    pub limit: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DfmCounts {
    pub error: usize,
    pub warning: usize,
    pub info: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct BoundsIn {
    pub min: Vec3,
    pub max: Vec3,
    pub size: Vec3,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WeldmentSummary {
    pub name: String,
    /// Physical tube parts.
    pub tube_count: usize,
    pub tube_segment_count: usize,
    pub bent_run_count: usize,
    pub flange_count: usize,
    pub cover_count: usize,
    pub stock_length_in: f64,
    pub tube_weight_lb: f64,
    pub plate_weight_lb: f64,
    pub weight_lb: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BomLine {
    pub line: usize,
    pub part_id: String,
    /// `"tube"`, `"bent_tube"`, `"flange"`, `"cover"` or `"hardware"`.
    pub category: String,
    pub weldment: String,
    pub description: String,
    pub material: String,
    pub spec: String,
    pub qty: u32,
    /// Cut (developed centerline) length per part, inches; 0 for plates and hardware.
    pub unit_length_in: f64,
    pub bends: usize,
    pub unit_weight_lb: f64,
    /// Extended weight (`qty * unit_weight_lb`).
    pub weight_lb: f64,
    /// Design ids (run / tube ids, flange joint ids, cover ids) covered by this line.
    pub member_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CopeSummary {
    pub total: usize,
    pub tab_eligible: usize,
    pub beyond_aws_prequalified: usize,
    pub max_angle_from_square_deg: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DfmReport {
    /// True when there are zero errors.
    pub ok: bool,
    pub counts: DfmCounts,
    /// Fabricated frame weight (tubes + flanges + covers), lb. Hardware excluded.
    pub total_weight_lb: f64,
    pub total_stock_length_in: f64,
    /// Physical tube parts (a continuous bent run counts once).
    pub tube_count: usize,
    pub tube_segment_count: usize,
    pub bent_run_count: usize,
    pub flange_count: usize,
    pub cover_count: usize,
    pub unique_bom_lines: usize,
    pub bounds_in: BoundsIn,
    pub min_tire_clearance_in: Option<f64>,
    pub copes: CopeSummary,
    pub weldments: Vec<WeldmentSummary>,
    /// Deduplicated YBC / LRA programs (`part_count` identical parts each).
    pub bend_schedules: Vec<BendSchedule>,
    pub bom_lines: Vec<BomLine>,
    pub issues: Vec<DfmIssue>,
    pub key_dimensions_in: BTreeMap<String, f64>,
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

struct Issues(Vec<DfmIssue>);

impl Issues {
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        severity: Severity,
        code: &str,
        message: String,
        part_id: Option<&str>,
        joint_id: Option<&str>,
        location: Option<Vec3>,
        value: Option<f64>,
        limit: Option<f64>,
    ) {
        self.0.push(DfmIssue {
            severity,
            code: code.to_string(),
            message,
            part_id: part_id.map(str::to_string),
            joint_id: joint_id.map(str::to_string),
            location,
            value: value.map(r3),
            limit,
        });
    }
}

/// Signed distance from a point to a finite cylinder whose axis is parallel to Y.
fn cylinder_distance(p: Vec3, center: Vec3, radius: f64, half_width: f64) -> f64 {
    let da = (p[1] - center[1]).abs() - half_width;
    let dr = ((p[0] - center[0]).powi(2) + (p[2] - center[2]).powi(2)).sqrt() - radius;
    if da <= 0.0 && dr <= 0.0 {
        da.max(dr)
    } else {
        (da.max(0.0).powi(2) + dr.max(0.0).powi(2)).sqrt()
    }
}

/// Closest approach between segments `p1-q1` and `p2-q2`: `(distance, s, t)`.
fn segment_segment(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (f64, f64, f64) {
    let d1 = vsub(q1, p1);
    let d2 = vsub(q2, p2);
    let r = vsub(p1, p2);
    let a = vdot(d1, d1);
    let e = vdot(d2, d2);
    let f = vdot(d2, r);
    let (mut s, mut t);
    if a <= 1e-12 && e <= 1e-12 {
        return (vdist(p1, p2), 0.0, 0.0);
    }
    if a <= 1e-12 {
        s = 0.0;
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = vdot(d1, r);
        if e <= 1e-12 {
            t = 0.0;
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = vdot(d1, d2);
            let denom = a * e - b * b;
            s = if denom > 1e-12 { ((b * f - c * e) / denom).clamp(0.0, 1.0) } else { 0.0 };
            t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
        }
    }
    let c1 = vadd(p1, vscale(d1, s));
    let c2 = vadd(p2, vscale(d2, t));
    (vdist(c1, c2), s, t)
}

fn common_name(names: &[&str]) -> String {
    let Some(first) = names.first() else { return String::new() };
    if names.len() == 1 {
        return first.to_string();
    }
    // Longest common prefix, cut back to a whole-word boundary.
    let mut len = first.len();
    for n in &names[1..] {
        len = len.min(first.bytes().zip(n.bytes()).take_while(|(a, b)| a == b).count());
    }
    while len > 0 && !first.is_char_boundary(len) {
        len -= 1;
    }
    let mut prefix = &first[..len];
    let mid_word = names.iter().any(|n| n.len() > len && !n[len..].starts_with(' ')) && !prefix.ends_with(' ');
    if mid_word {
        prefix = &prefix[..prefix.rfind(' ').unwrap_or(0)];
    }
    let cleaned = prefix.trim_end_matches([' ', '/', '-', '&']);
    if cleaned.len() >= 6 { cleaned.to_string() } else { format!("{first} (+{} same size)", names.len() - 1) }
}

struct RunInfo {
    run: BentRunDef,
    path: RunPath,
    weight_lb: f64,
}

/// Run the full local DFM analysis.
pub fn analyze_dfm(design: &FrameDesign) -> DfmReport {
    let mat = &design.material;
    let mut iss = Issues(Vec::new());

    for w in &design.warnings {
        iss.push(Severity::Warning, "DESIGN_NOTE", w.clone(), None, None, None, None, None);
    }

    let runs: Vec<RunInfo> = design
        .fab_runs()
        .into_iter()
        .map(|run| {
            let path = compute_run_path(&run.points, run.clr_in, ARC_SEGMENTS);
            let weight_lb = tube_weight_lb(run.od_in, run.wall_in, path.developed_length_in, mat.density_lb_in3);
            RunInfo { run, path, weight_lb }
        })
        .collect();

    // ---------------------------------------------------------------------------------
    // 1. Bends
    // ---------------------------------------------------------------------------------
    for info in &runs {
        let run = &info.run;
        let path = &info.path;
        let min_clr = match run.tier {
            crate::config::TubeTier::Primary => mat.primary_clr_in,
            crate::config::TubeTier::Secondary => mat.secondary_clr_in,
        };
        let interior = run.points.len().saturating_sub(2);
        if interior == 0 {
            continue;
        }
        if run.clr_in + 1e-9 < min_clr {
            iss.push(
                Severity::Error,
                "BEND_CLR_BELOW_MIN",
                format!(
                    "{}: bend CLR {:.3} in is tighter than the {:.3} in minimum for {:.3} in OD {}",
                    run.id, run.clr_in, min_clr, run.od_in, mat.key
                ),
                Some(&run.id),
                None,
                None,
                Some(run.clr_in),
                Some(min_clr),
            );
        }
        if run.clr_in < 2.0 * run.od_in - 1e-9 {
            iss.push(
                Severity::Warning,
                "BEND_CLR_TIGHT",
                format!(
                    "{}: CLR {:.2} in is below 2x OD ({:.2} in); expect wall thinning / wrinkling without a mandrel",
                    run.id,
                    run.clr_in,
                    2.0 * run.od_in
                ),
                Some(&run.id),
                None,
                None,
                Some(run.clr_in),
                Some(2.0 * run.od_in),
            );
        }
        // Collinear interior vertices are not bends.
        for i in 1..run.points.len() - 1 {
            if !path.bends.iter().any(|b| b.vertex_index == i) {
                iss.push(
                    Severity::Error,
                    "BEND_ZERO_ANGLE",
                    format!(
                        "{}: vertex {} is collinear (bend angle < {MIN_BEND_ANGLE_DEG} deg); remove the redundant vertex",
                        run.id, i
                    ),
                    Some(&run.id),
                    run.joint_ids.get(i).map(String::as_str),
                    Some(run.points[i]),
                    Some(0.0),
                    Some(MIN_BEND_ANGLE_DEG),
                );
            }
        }
        for b in &path.bends {
            let jid = run.joint_ids.get(b.vertex_index).map(String::as_str);
            if b.angle_deg >= MAX_BEND_ANGLE_DEG {
                iss.push(
                    Severity::Error,
                    "BEND_ANGLE_TOO_LARGE",
                    format!("{}: bend {} is {:.1} deg (max {MAX_BEND_ANGLE_DEG} deg)", run.id, b.vertex_index, b.angle_deg),
                    Some(&run.id),
                    jid,
                    Some(b.vertex),
                    Some(b.angle_deg),
                    Some(MAX_BEND_ANGLE_DEG),
                );
            } else if b.angle_deg > WARN_BEND_ANGLE_DEG {
                iss.push(
                    Severity::Warning,
                    "BEND_ANGLE_LARGE",
                    format!(
                        "{}: bend {} is {:.1} deg; confirm die clearance and springback with the bender",
                        run.id, b.vertex_index, b.angle_deg
                    ),
                    Some(&run.id),
                    jid,
                    Some(b.vertex),
                    Some(b.angle_deg),
                    Some(WARN_BEND_ANGLE_DEG),
                );
            }
        }
        // Tangent setbacks must fit inside each segment with a clamp-length straight left over.
        for (s, seg_len) in path.segment_lengths_in.iter().enumerate() {
            let sb_prev = path.bends.iter().find(|b| b.vertex_index == s).map(|b| b.setback_in).unwrap_or(0.0);
            let sb_next = path.bends.iter().find(|b| b.vertex_index == s + 1).map(|b| b.setback_in).unwrap_or(0.0);
            if sb_prev == 0.0 && sb_next == 0.0 {
                continue;
            }
            let tid = run.tube_ids.get(s).map(String::as_str).unwrap_or(&run.id);
            let mid = vscale(vadd(run.points[s], run.points[s + 1]), 0.5);
            let straight = seg_len - sb_prev - sb_next;
            if straight < 0.0 {
                iss.push(
                    Severity::Error,
                    "BEND_TANGENT_OVERLAP",
                    format!(
                        "{tid}: segment is {seg_len:.3} in but adjacent bend tangents need {:.3} in; bends overlap",
                        sb_prev + sb_next
                    ),
                    Some(tid),
                    None,
                    Some(mid),
                    Some(*seg_len),
                    Some(r3(sb_prev + sb_next)),
                );
            } else if straight <= run.min_straight_in {
                iss.push(
                    Severity::Error,
                    "BEND_MIN_STRAIGHT",
                    format!(
                        "{tid}: only {straight:.3} in of straight remains between bend tangents (needs > {:.3} in clamp length)",
                        run.min_straight_in
                    ),
                    Some(tid),
                    None,
                    Some(mid),
                    Some(straight),
                    Some(run.min_straight_in),
                );
            }
        }
    }

    // ---------------------------------------------------------------------------------
    // 2. Cope joints
    // ---------------------------------------------------------------------------------
    let mut copes = CopeSummary { total: 0, tab_eligible: 0, beyond_aws_prequalified: 0, max_angle_from_square_deg: 0.0 };
    for j in design.joints.values() {
        let Some(c) = &j.cope else { continue };
        copes.total += 1;
        let Some((h0, h1)) = design.tube_endpoints(&c.host_tube_id) else {
            iss.push(
                Severity::Error,
                "COPE_HOST_MISSING",
                format!("joint {}: cope host tube {:?} does not exist", j.id, c.host_tube_id),
                None,
                Some(&j.id),
                Some(j.position),
                None,
                None,
            );
            continue;
        };
        let off = point_segment_distance(c.point, h0, h1);
        if off > 0.3 {
            iss.push(
                Severity::Warning,
                "COPE_OFF_HOST",
                format!("joint {}: cope point is {off:.3} in off the centerline of host {}", j.id, c.host_tube_id),
                None,
                Some(&j.id),
                Some(j.position),
                Some(off),
                Some(0.3),
            );
        }
        // A fishmouth template only exists for a branch no larger than its host, at an
        // included angle the intersection formula can express.
        if let (Some(host), Some(branch)) = (design.tubes.get(&c.host_tube_id), design.attached_tubes(&j.id).first()) {
            if branch.od_in > host.od_in + 1e-9 {
                iss.push(
                    Severity::Warning,
                    "COPE_BRANCH_OVERSIZE",
                    format!(
                        "joint {}: branch {} ({:.3} in OD) is larger than its cope host {} ({:.3} in OD); the branch wraps \
                         past the host, so the exported wrap template is flagged clamped_or_oversize and must not be cut from",
                        j.id, branch.id, branch.od_in, host.id, host.od_in
                    ),
                    Some(&branch.id),
                    Some(&j.id),
                    Some(j.position),
                    Some(branch.od_in),
                    Some(host.od_in),
                );
            }
            if let Some(inc) = j.cope_included_angle_deg
                && !(COPE_MIN_INCLUDED_DEG..=COPE_MAX_INCLUDED_DEG).contains(&inc)
            {
                iss.push(
                    Severity::Warning,
                    "COPE_ANGLE_OUT_OF_RANGE",
                    format!(
                        "joint {}: included cope angle {inc:.1} deg is outside {COPE_MIN_INCLUDED_DEG}..{COPE_MAX_INCLUDED_DEG} deg; \
                         the exported wrap template is drawn at the limit, flagged clamped_or_oversize and must not be cut from",
                        j.id
                    ),
                    Some(&branch.id),
                    Some(&j.id),
                    Some(j.position),
                    Some(inc),
                    None,
                );
            }
        }
        let Some(ang) = j.cope_angle_from_square_deg else { continue };
        copes.max_angle_from_square_deg = copes.max_angle_from_square_deg.max(r3(ang));
        if ang <= AUTO_TAB_MAX_DEG {
            copes.tab_eligible += 1;
        }
        if ang > MAX_COPE_FROM_SQUARE_DEG {
            copes.beyond_aws_prequalified += 1;
            let branch = design.attached_tubes(&j.id).first().map(|t| t.id.clone());
            iss.push(
                Severity::Warning,
                "COPE_ACUTE",
                format!(
                    "joint {}: cope is {ang:.1} deg from square ({:.1} deg included angle); beyond the AWS D1.1 \
                     prequalified 30 deg minimum, weld access is poor",
                    j.id,
                    90.0 - ang
                ),
                branch.as_deref(),
                Some(&j.id),
                Some(j.position),
                Some(ang),
                Some(MAX_COPE_FROM_SQUARE_DEG),
            );
        }
    }
    if copes.total > 0 {
        iss.push(
            Severity::Info,
            "COPE_TAB_ELIGIBILITY",
            format!(
                "{} of {} cope joints are within {AUTO_TAB_MAX_DEG} deg of square. No tab or slot geometry is designed \
                 or drawn: every cope is a standard fishmouth, notched from the wrap templates",
                copes.tab_eligible, copes.total
            ),
            None,
            None,
            None,
            Some(copes.tab_eligible as f64),
            None,
        );
    }

    // ---------------------------------------------------------------------------------
    // 3. Tire clearance (front tires use a steering-sweep envelope)
    // ---------------------------------------------------------------------------------
    let ghosts = tire_ghosts(design);
    let (ss, sc) = STEER_SWEEP_DEG.to_radians().sin_cos();
    let mut min_tire_clear: Option<f64> = None;
    for info in &runs {
        let run = &info.run;
        let mut worst: Option<(f64, Vec3, String)> = None;
        for g in &ghosts {
            let r = g.od_in / 2.0;
            let hw = g.width_in / 2.0;
            let (radius, half_width) = if g.steered { (r * sc + hw * ss, hw * sc + r * ss) } else { (r, hw) };
            for w in info.path.polyline.windows(2) {
                let len = vdist(w[0], w[1]);
                let steps = (len / 1.0).ceil().max(1.0) as usize;
                for k in 0..=steps {
                    let p = vadd(w[0], vscale(vsub(w[1], w[0]), k as f64 / steps as f64));
                    let d = cylinder_distance(p, g.center, radius, half_width) - run.od_in / 2.0;
                    if worst.as_ref().is_none_or(|(wd, _, _)| d < *wd) {
                        worst = Some((d, p, g.id.clone()));
                    }
                }
            }
        }
        let Some((d, p, tire)) = worst else { continue };
        if min_tire_clear.is_none_or(|m| d < m) {
            min_tire_clear = Some(d);
        }
        if d < 0.0 {
            iss.push(
                Severity::Error,
                "TIRE_INTERFERENCE",
                format!("{}: tube passes {:.2} in inside the {tire} envelope", run.id, -d),
                Some(&run.id),
                None,
                Some(p),
                Some(d),
                Some(TIRE_CLEARANCE_MARGIN_IN),
            );
        } else if d < TIRE_CLEARANCE_MARGIN_IN {
            iss.push(
                Severity::Warning,
                "TIRE_CLEARANCE",
                format!(
                    "{}: only {d:.2} in clear of the {tire} envelope (wants >= {TIRE_CLEARANCE_MARGIN_IN} in)",
                    run.id
                ),
                Some(&run.id),
                None,
                Some(p),
                Some(d),
                Some(TIRE_CLEARANCE_MARGIN_IN),
            );
        }
    }
    let instances = design.flange_instances();
    for inst in &instances {
        for g in &ghosts {
            let r = g.od_in / 2.0;
            let hw = g.width_in / 2.0;
            let (radius, half_width) = if g.steered { (r * sc + hw * ss, hw * sc + r * ss) } else { (r, hw) };
            let d = cylinder_distance(inst.center, g.center, radius, half_width) - inst.size_in * 0.5;
            if d < 0.0 {
                iss.push(
                    Severity::Error,
                    "TIRE_INTERFERENCE",
                    format!("flange {:?} ({}) sits inside the {} envelope", inst.name, inst.joint_id, g.id),
                    Some(&inst.id),
                    Some(&inst.joint_id),
                    Some(inst.center),
                    Some(d),
                    Some(0.0),
                );
            }
        }
    }

    // ---------------------------------------------------------------------------------
    // 4. Tube sanity: length, duplicates, open ends, interference
    // ---------------------------------------------------------------------------------
    let segs: Vec<(&str, Vec3, Vec3, f64)> = design
        .tube_order
        .iter()
        .filter_map(|id| {
            let t = design.tubes.get(id)?;
            let (a, b) = design.tube_endpoints(id)?;
            Some((t.id.as_str(), a, b, t.od_in))
        })
        .collect();
    for (id, a, b, od) in &segs {
        let len = vdist(*a, *b);
        let min_len = (1.5 * od).max(1.5);
        if len < 0.25 {
            iss.push(
                Severity::Error,
                "TUBE_ZERO_LENGTH",
                format!("{id}: tube is {len:.3} in long"),
                Some(id),
                None,
                Some(*a),
                Some(len),
                Some(0.25),
            );
        } else if len < min_len {
            iss.push(
                Severity::Warning,
                "TUBE_TOO_SHORT",
                format!("{id}: tube is only {len:.3} in long (under {min_len:.2} in is hard to fixture and cope)"),
                Some(id),
                None,
                Some(*a),
                Some(len),
                Some(min_len),
            );
        }
    }
    for i in 0..segs.len() {
        for k in i + 1..segs.len() {
            let (ia, a0, a1, od_a) = segs[i];
            let (ib, b0, b1, od_b) = segs[k];
            let same = (vdist(a0, b0) < 0.01 && vdist(a1, b1) < 0.01) || (vdist(a0, b1) < 0.01 && vdist(a1, b0) < 0.01);
            if same {
                iss.push(
                    Severity::Error,
                    "TUBE_DUPLICATE",
                    format!("{ia} and {ib} occupy the same centerline"),
                    Some(ia),
                    None,
                    Some(a0),
                    None,
                    None,
                );
                continue;
            }
            let ta = &design.tubes[ia];
            let tb = &design.tubes[ib];
            if ta.start == tb.start || ta.start == tb.end || ta.end == tb.start || ta.end == tb.end {
                continue;
            }
            let (d, s, t) = segment_segment(a0, a1, b0, b1);
            let touch = (od_a + od_b) / 2.0;
            if d >= touch - 0.05 {
                continue;
            }
            // Node clusters (ends meeting hosts or each other) are normal truss joints; only
            // flag tubes whose mid-spans pass through each other.
            let la = vdist(a0, a1);
            let lb = vdist(b0, b1);
            let end_zone = touch + 0.5;
            let mid_a = s * la > end_zone && (1.0 - s) * la > end_zone;
            let mid_b = t * lb > end_zone && (1.0 - t) * lb > end_zone;
            if mid_a && mid_b {
                iss.push(
                    Severity::Warning,
                    "TUBE_INTERFERENCE",
                    format!(
                        "{ia} and {ib} pass through each other mid-span (centerlines {d:.2} in apart, need {touch:.2} in)"
                    ),
                    Some(ia),
                    None,
                    Some(vadd(a0, vscale(vsub(a1, a0), s))),
                    Some(d),
                    Some(touch),
                );
            }
        }
    }
    for j in design.joints.values() {
        if j.cope.is_none() && j.flange.is_none() && j.mode == crate::frame::JointMode::Node {
            let attached = design.attached_tubes(&j.id);
            if attached.len() == 1 {
                iss.push(
                    Severity::Warning,
                    "TUBE_OPEN_END",
                    format!(
                        "joint {}: end of {} is not coped, flanged or joined to another tube (free end)",
                        j.id, attached[0].id
                    ),
                    Some(&attached[0].id),
                    Some(&j.id),
                    Some(j.position),
                    None,
                    None,
                );
            }
        }
    }

    // ---------------------------------------------------------------------------------
    // 5. Flange plate geometry
    // ---------------------------------------------------------------------------------
    let plates = design.flat_plates();
    for inst in &instances {
        let nominal = bolt_nominal_dia_in(&inst.bolt).unwrap_or(0.3125);
        let edge = bolt_edge_distance_in(&inst.bolt);
        let hole_r = inst.bolt_hole_dia_in / 2.0;
        let bore_r = (inst.tube_od_in + TUBE_BORE_CLEARANCE_IN) / 2.0 / inst.tilt_deg.to_radians().cos().max(0.2);
        let hole_center_r = inst.bolt_offset_in * std::f64::consts::SQRT_2;
        let ligament = hole_center_r - hole_r - bore_r;
        if inst.bolt_offset_in <= 0.0 || ligament < nominal * 0.75 || edge < 1.5 * nominal - 1e-9 {
            iss.push(
                Severity::Warning,
                "FLANGE_GEOMETRY",
                format!(
                    "flange {:?} ({}): {:.2} in plate leaves only {ligament:.3} in between bolt holes and the tube bore",
                    inst.name, inst.joint_id, inst.size_in
                ),
                Some(&inst.id),
                Some(&inst.joint_id),
                Some(inst.center),
                Some(ligament),
                Some(nominal * 0.75),
            );
        }
    }

    // 6061 in the T6 temper cracks on rotary-draw bends: a local "pass" must not hide that.
    if mat.key == "6061_t6" {
        let runs = design.fab_runs();
        let bent: Vec<&crate::frame::BentRunDef> = runs.iter().filter(|r| r.bend_count() > 0).collect();
        let bends: usize = bent.iter().map(|r| r.bend_count()).sum();
        if bends > 0 {
            let tightest = bent.iter().map(|r| r.clr_in / r.od_in).fold(f64::INFINITY, f64::min);
            iss.push(
                Severity::Warning,
                "BEND_TEMPER_T6",
                format!(
                    "{} bent tube(s) with {} bend(s) are specified in 6061-T6 (tightest CLR {:.1} x OD). 6061-T6 cracks or \
                     orange-peels on tight rotary-draw bends: form the tube in the T4 or O temper and heat-treat (solution \
                     treat and age) to T6 after bending, or have the bender prove the radius on T6 stock first. Welding \
                     also drops the heat-affected zone to roughly T4 strength (about 40% below T6) unless the weldment is \
                     re-heat-treated: size joints for HAZ properties",
                    bent.len(),
                    bends,
                    tightest
                ),
                bent.first().map(|r| r.id.as_str()),
                None,
                None,
                Some(bends as f64),
                None,
            );
        }
    }
    if mat.is_aluminum {
        iss.push(
            Severity::Info,
            "MATERIAL_NOTE",
            format!("{}: {}", mat.tube_alloy, mat.fab_note),
            None,
            None,
            None,
            None,
            None,
        );
    }

    // ---------------------------------------------------------------------------------
    // 6. Weights, weldments, bend schedules, BOM
    // ---------------------------------------------------------------------------------
    let tube_spec = mat.tube_material_spec();
    let mut weldments: Vec<WeldmentSummary> = design
        .weldment_names()
        .into_iter()
        .map(|name| WeldmentSummary {
            name,
            tube_count: 0,
            tube_segment_count: 0,
            bent_run_count: 0,
            flange_count: 0,
            cover_count: 0,
            stock_length_in: 0.0,
            tube_weight_lb: 0.0,
            plate_weight_lb: 0.0,
            weight_lb: 0.0,
        })
        .collect();
    fn weld<'a>(ws: &'a mut Vec<WeldmentSummary>, name: &str) -> &'a mut WeldmentSummary {
        if let Some(i) = ws.iter().position(|w| w.name == name) {
            return &mut ws[i];
        }
        ws.push(WeldmentSummary {
            name: name.to_string(),
            tube_count: 0,
            tube_segment_count: 0,
            bent_run_count: 0,
            flange_count: 0,
            cover_count: 0,
            stock_length_in: 0.0,
            tube_weight_lb: 0.0,
            plate_weight_lb: 0.0,
            weight_lb: 0.0,
        });
        ws.last_mut().unwrap()
    }

    let mut total_stock = 0.0;
    let mut total_weight = 0.0;
    let mut bent_run_count = 0;
    for info in &runs {
        let w = weld(&mut weldments, &info.run.weldment);
        w.tube_count += 1;
        w.tube_segment_count += info.run.tube_ids.len();
        if !info.path.bends.is_empty() {
            w.bent_run_count += 1;
            bent_run_count += 1;
        }
        w.stock_length_in += info.path.developed_length_in;
        w.tube_weight_lb += info.weight_lb;
        total_stock += info.path.developed_length_in;
        total_weight += info.weight_lb;
    }

    // Bend schedules, deduplicated across identical parts (within a weldment).
    let mut schedules: Vec<BendSchedule> = Vec::new();
    let mut sched_keys: Vec<String> = Vec::new();
    for info in runs.iter().filter(|r| !r.path.bends.is_empty()) {
        let s = compute_bend_schedule(&info.run, &tube_spec);
        let key = format!("{}|{}", info.run.weldment, schedule_signature(&s));
        match sched_keys.iter().position(|k| k == &key) {
            Some(i) => {
                schedules[i].part_count += 1;
                schedules[i].member_ids.push(info.run.id.clone());
            }
            None => {
                sched_keys.push(key);
                schedules.push(s);
            }
        }
    }
    for (i, s) in schedules.iter_mut().enumerate() {
        s.part_id = format!("B-{:02}", i + 1);
        let names: Vec<&str> = s
            .member_ids
            .iter()
            .filter_map(|m| runs.iter().find(|r| &r.run.id == m).map(|r| r.run.name.as_str()))
            .collect();
        s.name = common_name(&names);
    }

    let mut bom: Vec<BomLine> = Vec::new();
    for s in &schedules {
        let unit = tube_weight_lb(s.od_in, s.wall_in, s.developed_length_in, mat.density_lb_in3);
        bom.push(BomLine {
            line: 0,
            part_id: s.part_id.clone(),
            category: "bent_tube".into(),
            weldment: s.weldment.clone(),
            description: format!("{} (CNC bent, {} bends, CLR {:.2})", s.name, s.bend_count, s.clr_in),
            material: mat.tube_alloy.clone(),
            spec: format!("{:.3} OD x {:.3} wall, {}", s.od_in, s.wall_in, mat.tube_spec),
            qty: s.part_count,
            unit_length_in: s.developed_length_in,
            bends: s.bend_count,
            unit_weight_lb: r3(unit),
            weight_lb: r3(unit * s.part_count as f64),
            member_ids: s.member_ids.clone(),
        });
    }
    // Straight tubes grouped by weldment + stock + cut length.
    let mut straight_groups: Vec<(String, Vec<&RunInfo>)> = Vec::new();
    for info in runs.iter().filter(|r| r.path.bends.is_empty()) {
        let key = format!(
            "{}|{:.3}x{:.3}|{:.2}",
            info.run.weldment, info.run.od_in, info.run.wall_in, info.path.developed_length_in
        );
        match straight_groups.iter().position(|(k, _)| k == &key) {
            Some(i) => straight_groups[i].1.push(info),
            None => straight_groups.push((key, vec![info])),
        }
    }
    for (i, (_, members)) in straight_groups.iter().enumerate() {
        let first = members[0];
        let len = r3(first.path.developed_length_in);
        let unit = tube_weight_lb(first.run.od_in, first.run.wall_in, len, mat.density_lb_in3);
        let names: Vec<&str> = members.iter().map(|m| m.run.name.as_str()).collect();
        bom.push(BomLine {
            line: 0,
            part_id: format!("T-{:02}", i + 1),
            category: "tube".into(),
            weldment: first.run.weldment.clone(),
            description: common_name(&names),
            material: mat.tube_alloy.clone(),
            spec: format!("{:.3} OD x {:.3} wall, {}", first.run.od_in, first.run.wall_in, mat.tube_spec),
            qty: members.len() as u32,
            unit_length_in: len,
            bends: 0,
            unit_weight_lb: r3(unit),
            weight_lb: r3(unit * members.len() as f64),
            member_ids: members.iter().map(|m| m.run.id.clone()).collect(),
        });
    }
    // Flat plates (flanges + covers).
    let mut flange_count = 0;
    for p in &plates {
        let is_cover = design.covers.contains_key(&p.id);
        let unit = plate_weight_lb(plate_net_area_in2(p), p.thickness_in, mat.sheet_density_lb_in3);
        let ext = unit * p.quantity as f64;
        let w = weld(&mut weldments, &p.weldment);
        if is_cover {
            w.cover_count += p.quantity as usize;
        } else {
            w.flange_count += p.quantity as usize;
            flange_count += p.quantity as usize;
        }
        w.plate_weight_lb += ext;
        total_weight += ext;
        let members: Vec<String> = if is_cover {
            vec![p.id.clone()]
        } else {
            instances.iter().filter(|i| i.plate_id == p.id).map(|i| i.id.clone()).collect()
        };
        bom.push(BomLine {
            line: 0,
            part_id: p.id.clone(),
            category: if is_cover { "cover" } else { "flange" }.into(),
            weldment: p.weldment.clone(),
            description: p.name.clone(),
            material: mat.sheet_alloy.clone(),
            spec: format!("{:.3} in sheet, {}", p.thickness_in, mat.sheet_spec),
            qty: p.quantity,
            unit_length_in: 0.0,
            bends: 0,
            unit_weight_lb: r3(unit),
            weight_lb: r3(ext),
            member_ids: members,
        });
    }
    // Hardware: 4 fasteners per flange joint (bolt-on pairs share one set).
    let mut hw: BTreeMap<String, (u32, Vec<String>, f64)> = BTreeMap::new();
    for (jid, j) in &design.joints {
        let Some(f) = &j.flange else { continue };
        if !instances.iter().any(|i| &i.joint_id == jid) {
            continue;
        }
        let pair = instances.iter().filter(|i| &i.joint_id == jid).count() > 1;
        let grip = if pair { 2.0 * f.thickness_in } else { f.thickness_in + 0.25 };
        let e = hw.entry(f.bolt.clone()).or_insert((0, Vec::new(), 0.0));
        e.0 += 4;
        e.1.push(jid.clone());
        e.2 = e.2.max(grip);
    }
    for (i, (bolt, (qty, joints, grip))) in hw.iter().enumerate() {
        let thread = match bolt.as_str() {
            "1/4" => "1/4-20",
            "5/16" => "5/16-18",
            "3/8" => "3/8-16",
            "1/2" => "1/2-13",
            other => other,
        };
        let nominal = bolt_nominal_dia_in(bolt).unwrap_or(0.3125);
        // Grip + nut + washers, rounded up to the next 1/4".
        let length = ((grip + nominal * 1.6 + 0.15) * 4.0).ceil() / 4.0;
        for (k, (desc, per)) in [
            (format!("Hex cap screw {thread} x {length:.2} in, SAE Grade 8, zinc"), 1u32),
            (format!("Nylon-insert lock nut {thread}, Grade 8, zinc"), 1),
            (format!("Flat washer {bolt} SAE, hardened"), 2),
        ]
        .into_iter()
        .enumerate()
        {
            bom.push(BomLine {
                line: 0,
                part_id: format!("HW-{:02}{}", i + 1, ["A", "B", "C"][k]),
                category: "hardware".into(),
                weldment: "Hardware".into(),
                description: desc,
                material: "Alloy steel, zinc plated".into(),
                spec: format!("{bolt} in fastener, {} clearance holes", crate::frame::bolt_clearance_dia_in(bolt).unwrap_or(0.0)),
                qty: qty * per,
                unit_length_in: if k == 0 { length } else { 0.0 },
                bends: 0,
                unit_weight_lb: 0.0,
                weight_lb: 0.0,
                member_ids: joints.clone(),
            });
        }
    }
    for (i, l) in bom.iter_mut().enumerate() {
        l.line = i + 1;
    }

    for w in &mut weldments {
        w.weight_lb = r3(w.tube_weight_lb + w.plate_weight_lb);
        w.tube_weight_lb = r3(w.tube_weight_lb);
        w.plate_weight_lb = r3(w.plate_weight_lb);
        w.stock_length_in = r3(w.stock_length_in);
    }

    // Bounds from tube centerlines (+ radius), flange plates and covers.
    let mut bmin = [f64::INFINITY; 3];
    let mut bmax = [f64::NEG_INFINITY; 3];
    let mut grow = |p: Vec3, pad: f64| {
        for a in 0..3 {
            bmin[a] = bmin[a].min(p[a] - pad);
            bmax[a] = bmax[a].max(p[a] + pad);
        }
    };
    for info in &runs {
        for p in &info.path.polyline {
            grow(*p, info.run.od_in / 2.0);
        }
    }
    for inst in &instances {
        for c in &inst.outline_in {
            for off in [inst.offset_lo, inst.offset_hi] {
                let p = vadd(
                    inst.center,
                    vadd(vadd(vscale(inst.u, c[0]), vscale(inst.v, c[1])), vscale(inst.normal, off)),
                );
                grow(p, 0.0);
            }
        }
    }
    for c in design.covers.values() {
        for p in &c.polygon_in {
            grow([p[0], p[1], c.z_top_in], 0.0);
            grow([p[0], p[1], c.z_top_in - c.thickness_in], 0.0);
        }
    }
    if !bmin[0].is_finite() {
        bmin = [0.0; 3];
        bmax = [0.0; 3];
    }
    let bounds_in = BoundsIn {
        min: bmin.map(r3),
        max: bmax.map(r3),
        size: [r3(bmax[0] - bmin[0]), r3(bmax[1] - bmin[1]), r3(bmax[2] - bmin[2])],
    };

    let issues = iss.0;
    let counts = DfmCounts {
        error: issues.iter().filter(|i| i.severity == Severity::Error).count(),
        warning: issues.iter().filter(|i| i.severity == Severity::Warning).count(),
        info: issues.iter().filter(|i| i.severity == Severity::Info).count(),
    };

    DfmReport {
        ok: counts.error == 0,
        counts,
        total_weight_lb: r3(total_weight),
        total_stock_length_in: r3(total_stock),
        tube_count: runs.len(),
        tube_segment_count: design.tubes.len(),
        bent_run_count,
        flange_count,
        cover_count: design.covers.len(),
        unique_bom_lines: bom.len(),
        bounds_in,
        min_tire_clearance_in: min_tire_clear.map(r3),
        copes,
        weldments,
        bend_schedules: schedules,
        bom_lines: bom,
        issues,
        key_dimensions_in: design.key_dimensions_in.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigPatch, CustomTube, FrameConfig, TubeTier};
    use crate::frame::{build_frame, WELDMENT_CAGE, WELDMENT_MAIN};

    fn report(cfg: &FrameConfig) -> DfmReport {
        analyze_dfm(&build_frame(cfg).unwrap())
    }

    fn errors(r: &DfmReport) -> Vec<String> {
        r.issues.iter().filter(|i| i.severity == Severity::Error).map(|i| i.message.clone()).collect()
    }

    #[test]
    fn default_build_matches_sloth_kart_and_passes() {
        let r = report(&FrameConfig::default());
        assert!(r.ok, "errors: {:#?}", errors(&r));
        assert_eq!(r.counts.error, 0);
        assert_eq!(r.counts.warning, 0, "{:#?}", r.issues);
        assert_eq!(r.tube_count, 91);
        assert_eq!(r.tube_segment_count, 113);
        assert_eq!(r.bent_run_count, 12);
        assert_eq!(r.flange_count, 31);
        assert_eq!(r.cover_count, 0);
        assert_eq!(r.weldments.len(), 2);
        assert_eq!(r.weldments[0].name, WELDMENT_MAIN);
        assert_eq!(r.weldments[1].name, WELDMENT_CAGE);
        assert!(
            (110.0..=140.0).contains(&r.total_weight_lb),
            "total weight {} lb should be ~125 lb",
            r.total_weight_lb
        );
        let sum: f64 = r.weldments.iter().map(|w| w.weight_lb).sum();
        assert!((sum - r.total_weight_lb).abs() < 0.05);
        let bom_sum: f64 = r.bom_lines.iter().map(|l| l.weight_lb).sum();
        assert!((bom_sum - r.total_weight_lb).abs() < 0.2, "{bom_sum} vs {}", r.total_weight_lb);
        assert!(r.total_stock_length_in > 1000.0 && r.total_stock_length_in < 2200.0);
        assert_eq!(r.key_dimensions_in["wheelbase_length"], 64.0);
        assert!(r.min_tire_clearance_in.unwrap() >= TIRE_CLEARANCE_MARGIN_IN);
        assert_eq!(r.bounds_in.size[0], 81.75);
        assert_eq!(r.unique_bom_lines, r.bom_lines.len());
    }

    #[test]
    fn bom_deduplicates_identical_parts() {
        let r = report(&FrameConfig::default());
        // Left/right planar bent rails share one program each.
        assert_eq!(r.bend_schedules.len(), 7, "{:#?}", r.bend_schedules.iter().map(|s| (&s.name, s.part_count)).collect::<Vec<_>>());
        assert_eq!(r.bend_schedules.iter().map(|s| s.part_count).sum::<u32>(), 12);
        let low = r.bend_schedules.iter().find(|s| s.member_ids.contains(&"main_low_L".to_string())).unwrap();
        assert_eq!(low.part_count, 2);
        assert_eq!(low.bend_count, 2);
        assert_eq!(low.rows[1].rotation_deg, 180.0);
        assert!((low.rows[0].angle_deg - 9.46).abs() < 0.01);
        assert!((low.developed_length_in - 80.66).abs() < 0.05, "{}", low.developed_length_in);
        // All six cage stubs are one line; the four cockpit V-braces are one line.
        let line = |id: &str| r.bom_lines.iter().find(|l| l.member_ids.iter().any(|m| m == id)).unwrap();
        assert_eq!(line("cage_main_stub_L").qty, 6);
        assert_eq!(line("diag_cockpit_r_L").qty, 4);
        assert_eq!(line("diag_rear_a_L").qty, 4);
        assert_eq!(line("seat_stub_r_L").unit_length_in, 2.75);
        let tubes: u32 = r.bom_lines.iter().filter(|l| l.category == "tube" || l.category == "bent_tube").map(|l| l.qty).sum();
        assert_eq!(tubes, 91);
        let hw: Vec<&BomLine> = r.bom_lines.iter().filter(|l| l.category == "hardware").collect();
        assert_eq!(hw.len(), 6);
        // 21 5/16" flange joints x 4 bolts, 4 motor flanges x 4 3/8" bolts.
        assert!(hw.iter().any(|l| l.description.contains("5/16-18") && l.description.contains("cap screw") && l.qty == 84));
        assert!(hw.iter().any(|l| l.description.contains("3/8-16") && l.description.contains("cap screw") && l.qty == 16));
        for (i, l) in r.bom_lines.iter().enumerate() {
            assert_eq!(l.line, i + 1);
        }
    }

    #[test]
    fn parametric_variants_pass_dfm_cleanly() {
        let variants = [
            FrameConfig { wheelbase_length: 58.0, wheelbase_width: 44.0, ..Default::default() },
            FrameConfig { wheelbase_length: 72.0, wheelbase_width: 58.0, ..Default::default() },
            FrameConfig { wheelbase_length: 54.0, wheelbase_width: 40.0, ..Default::default() },
            FrameConfig { wheelbase_length: 80.0, wheelbase_width: 64.0, ..Default::default() },
            FrameConfig { include_roll_cage: false, ..Default::default() },
            FrameConfig { include_sidepods: false, ..Default::default() },
            FrameConfig { include_belly_pan: true, ..Default::default() },
            FrameConfig { material: "1020_dom".into(), ..Default::default() },
            FrameConfig { material: "a513".into(), ..Default::default() },
            FrameConfig { material: "6061_t6".into(), ..Default::default() },
            FrameConfig { wheelbase_length: 58.0, wheelbase_width: 44.0, material: "6061_t6".into(), include_belly_pan: true, ..Default::default() },
        ];
        for cfg in variants {
            let r = report(&cfg);
            assert!(r.ok, "{cfg:?}\nerrors: {:#?}", errors(&r));
            assert_eq!(r.counts.error, 0, "{cfg:?}");
            if cfg.material == "6061_t6" {
                // Aluminum in T6 with bends is never "clean": exactly the temper warning.
                let codes: Vec<&str> =
                    r.issues.iter().filter(|i| i.severity == Severity::Warning).map(|i| i.code.as_str()).collect();
                assert_eq!(codes, ["BEND_TEMPER_T6"], "{cfg:?}\n{:#?}", r.issues);
            } else {
                assert_eq!(r.counts.warning, 0, "{cfg:?}\n{:#?}", r.issues);
                assert!(r.issues.iter().all(|i| i.code != "BEND_TEMPER_T6"));
            }
        }
        // The steels pass with zero errors and zero warnings.
        for key in ["4130", "1020_dom", "a513"] {
            let r = report(&FrameConfig { material: key.into(), ..Default::default() });
            assert_eq!((r.counts.error, r.counts.warning), (0, 0), "{key}: {:#?}", r.issues);
        }
        // 6061-T6: the bend-temper / HAZ warning IS present, at Warning severity.
        let t6 = report(&FrameConfig { material: "6061_t6".into(), ..Default::default() });
        let temper = t6.issues.iter().find(|i| i.code == "BEND_TEMPER_T6").expect("BEND_TEMPER_T6 on 6061-T6");
        assert_eq!(temper.severity, Severity::Warning);
        assert!(temper.message.contains("T4") && temper.message.contains("heat-affected zone"), "{}", temper.message);
        assert_eq!(t6.counts.warning, 1);
        assert!(t6.ok, "a warning does not fail the design, it is surfaced");
        let dom = report(&FrameConfig { material: "1020_dom".into(), ..Default::default() });
        let cm = report(&FrameConfig::default());
        let al = report(&FrameConfig { material: "6061_t6".into(), ..Default::default() });
        assert!(dom.total_weight_lb > cm.total_weight_lb + 20.0);
        assert!(al.total_weight_lb < cm.total_weight_lb * 0.6);
        assert!(al.issues.iter().any(|i| i.code == "MATERIAL_NOTE"));
        let pan = report(&FrameConfig { include_belly_pan: true, ..Default::default() });
        assert_eq!(pan.cover_count, 1);
        assert!(pan.total_weight_lb > cm.total_weight_lb + 30.0);
        assert!(pan.bom_lines.iter().any(|l| l.category == "cover" && l.part_id == "belly_pan"));
        let no_cage = report(&FrameConfig { include_roll_cage: false, ..Default::default() });
        assert_eq!(no_cage.weldments.len(), 1);
        assert_eq!(no_cage.flange_count, 25);
        assert!(no_cage.total_weight_lb < cm.total_weight_lb - 10.0);
    }

    #[test]
    fn override_envelope_has_no_errors() {
        for (cw, belt, dash, cage) in [(8.0, 9.0, 15.0, 32.0), (14.0, 15.0, 24.0, 44.0), (12.0, 13.0, 21.0, 41.0)] {
            let mut cfg = FrameConfig { wheelbase_width: 58.0, ..Default::default() };
            cfg.overrides.cockpit_half_width = Some(cw);
            cfg.overrides.beltline_height = Some(belt);
            cfg.overrides.dash_height = Some(dash);
            cfg.overrides.roll_cage_height = Some(cage);
            let r = report(&cfg);
            assert!(r.ok, "{cw} {belt} {dash} {cage}: {:#?}", errors(&r));
        }
    }

    #[test]
    fn custom_tube_add_remove_restore_updates_dfm() {
        let base = report(&FrameConfig::default());
        let mut cfg = FrameConfig::default();
        cfg.apply_patch(
            &serde_json::from_value::<ConfigPatch>(serde_json::json!({
                "add_custom_tubes": [{"id": "wing_stay", "name": "Wing Stay", "tier": "secondary",
                    "points": [[-10.5, 0.0, 11.5], [-14.0, 0.0, 20.0], [-14.0, 0.0, 30.0]],
                    "flange_end": {"bolt": "5/16"}}],
                "remove_tube_ids": ["cage_brow_bar"]
            }))
            .unwrap(),
        );
        let r = report(&cfg);
        assert!(r.ok, "{:#?}", errors(&r));
        assert_eq!(r.tube_count, 91);
        assert_eq!(r.bent_run_count, 13);
        assert_eq!(r.flange_count, 32);
        assert_eq!(r.weldments.len(), 3);
        let acc = r.weldments.iter().find(|w| w.name == "Custom Accessory").unwrap();
        assert_eq!((acc.tube_count, acc.flange_count), (1, 1));
        assert!(acc.weight_lb > 1.0);
        assert!(r.bend_schedules.iter().any(|s| s.member_ids == vec!["wing_stay".to_string()]));
        // The 3.0 in flange on the stay overhangs the tube by 1.0 in.
        assert!((r.bounds_in.min[0] + 15.5).abs() < 1e-6);

        cfg.apply_patch(&ConfigPatch {
            remove_tube_ids: vec!["wing_stay".into()],
            restore_tube_ids: vec!["cage_brow_bar".into()],
            ..Default::default()
        });
        assert_eq!(report(&cfg), base);
    }

    #[test]
    fn bad_geometry_is_caught() {
        let tube = |id: &str, pts: Vec<[f64; 3]>| CustomTube {
            id: id.into(),
            name: id.into(),
            points: pts,
            tier: TubeTier::Primary,
            weldment: "Custom Accessory".into(),
            flange_start: None,
            flange_end: None,
        };
        let mut cfg = FrameConfig::default();
        cfg.overrides.custom_tubes = vec![
            // Bends 2 in apart with CLR 3.75: tangents overlap.
            tube("zig", vec![[80.0, 0.0, 20.0], [85.0, 0.0, 20.0], [85.0, 2.0, 20.0], [90.0, 2.0, 20.0]]),
            // Collinear interior vertex.
            tube("line", vec![[80.0, 0.0, 30.0], [85.0, 0.0, 30.0], [90.0, 0.0, 30.0]]),
            // Straight through the front-left tire.
            tube("spear", vec![[64.0, 10.0, 7.5], [64.0, 30.0, 7.5]]),
            // Near-reversal hairpin.
            tube("hairpin", vec![[80.0, 0.0, 40.0], [100.0, 0.0, 40.0], [80.0, 0.5, 40.0]]),
            // Very acute cope onto the upper rail.
            tube("sliver", vec![[10.0, 10.0, 11.5], [30.0, 10.0, 14.0]]),
        ];
        let r = report(&cfg);
        assert!(!r.ok);
        let has = |code: &str, part: &str| {
            r.issues.iter().any(|i| i.code == code && i.part_id.as_deref().is_some_and(|p| p.starts_with(part)))
        };
        assert!(has("BEND_TANGENT_OVERLAP", "zig"), "{:#?}", r.issues);
        assert!(has("BEND_ZERO_ANGLE", "line"));
        assert!(has("TIRE_INTERFERENCE", "spear"));
        assert!(has("BEND_ANGLE_TOO_LARGE", "hairpin"));
        assert!(has("COPE_ACUTE", "sliver"));
        assert!(has("TUBE_OPEN_END", "spear") || has("TUBE_OPEN_END", "zig"));
        assert_eq!(r.counts.error, r.issues.iter().filter(|i| i.severity == Severity::Error).count());
    }

    #[test]
    fn report_serializes() {
        let r = report(&FrameConfig::default());
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["ok"], true);
        assert!(v["counts"]["error"].is_u64());
        assert!(v["bounds_in"]["size"].is_array());
        assert_eq!(v["issues"][0]["severity"], "info");
        let back: DfmReport = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
    }
}
