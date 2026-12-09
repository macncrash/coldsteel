//! True 3D geometry: rotary-draw bend arcs, swept tube meshes, flange / cover plate meshes,
//! tire ghosts and YBC / LRA CNC bender tables.
//!
//! Everything is in inches, Z-up, matching `frame.rs`.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::frame::{BentRunDef, FrameDesign, plate_net_area_in2};
use crate::materials::{plate_weight_lb, tube_weight_lb};

pub type Vec3 = [f64; 3];

pub fn vadd(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub fn vsub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn vscale(a: Vec3, s: f64) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
pub fn vdot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn vcross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn vnorm(a: Vec3) -> f64 {
    vdot(a, a).sqrt()
}
/// Unit vector (returns the zero vector for degenerate input).
pub fn vunit(a: Vec3) -> Vec3 {
    let n = vnorm(a);
    if n < 1e-12 { [0.0, 0.0, 0.0] } else { vscale(a, 1.0 / n) }
}
pub fn vdist(a: Vec3, b: Vec3) -> f64 {
    vnorm(vsub(a, b))
}
/// Any unit vector perpendicular to `t`.
pub fn any_perpendicular(t: Vec3) -> Vec3 {
    let axis = if t[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    vunit(vcross(axis, t))
}

/// Dirt tire reference envelope: 19" OD x 9" wide, axle height 7.5".
pub const TIRE_OD_IN: f64 = 19.0;
pub const TIRE_WIDTH_IN: f64 = 9.0;
pub const TIRE_AXLE_Z_IN: f64 = 7.5;
/// Arc samples per bend and radial samples per tube ring.
pub const ARC_SEGMENTS: usize = 10;
pub const RADIAL_SEGMENTS: usize = 16;
/// Bends below this angle are treated as straight pass-throughs.
pub const MIN_BEND_ANGLE_DEG: f64 = 0.05;

// ---------------------------------------------------------------------------------------
// Bend path
// ---------------------------------------------------------------------------------------

/// One rotary-draw bend at an interior vertex of a run.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BendGeom {
    /// Index of the vertex in the run's point list.
    pub vertex_index: usize,
    pub vertex: Vec3,
    /// Bend (deflection) angle, degrees.
    pub angle_deg: f64,
    /// Nominal centerline radius, inches.
    pub clr_in: f64,
    /// Nominal tangent setback `CLR * tan(angle / 2)`, inches.
    pub setback_in: f64,
    /// Nominal arc length `CLR * angle`, inches.
    pub arc_length_in: f64,
    /// Radius actually used for the mesh (reduced only if the nominal bend does not fit).
    pub effective_clr_in: f64,
    pub tangent_start: Vec3,
    pub tangent_end: Vec3,
    pub center: Vec3,
    /// Unit normal of the bend plane (`d_in x d_out`).
    pub plane_normal: Vec3,
}

/// Fully resolved centerline of a run: trimmed straights, tangent arcs and a sampled polyline.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RunPath {
    /// Node-to-node segment lengths (untrimmed), one per segment.
    pub segment_lengths_in: Vec<f64>,
    /// Straight lengths after subtracting nominal tangent setbacks, one per segment.
    pub straight_lengths_in: Vec<f64>,
    pub bends: Vec<BendGeom>,
    /// Total developed centerline (cut) length, inches.
    pub developed_length_in: f64,
    /// Sampled centerline including bend arcs.
    pub polyline: Vec<Vec3>,
    /// Unit tangent at each polyline point.
    pub tangents: Vec<Vec3>,
}

/// Compute tangent setbacks `T = CLR * tan(theta / 2)`, trim the adjacent straights and insert
/// a circular arc tangent to both legs at every interior vertex.
pub fn compute_run_path(points: &[Vec3], clr_in: f64, arc_segments: usize) -> RunPath {
    let n = points.len();
    let mut path = RunPath {
        segment_lengths_in: Vec::new(),
        straight_lengths_in: Vec::new(),
        bends: Vec::new(),
        developed_length_in: 0.0,
        polyline: Vec::new(),
        tangents: Vec::new(),
    };
    if n < 2 {
        return path;
    }
    let dirs: Vec<Vec3> = points.windows(2).map(|w| vunit(vsub(w[1], w[0]))).collect();
    let lens: Vec<f64> = points.windows(2).map(|w| vdist(w[0], w[1])).collect();

    // Nominal bend data per interior vertex.
    struct Raw {
        idx: usize,
        theta: f64,
        setback: f64,
    }
    let mut raws: Vec<Raw> = Vec::new();
    for i in 1..n - 1 {
        let theta = vdot(dirs[i - 1], dirs[i]).clamp(-1.0, 1.0).acos();
        if theta.to_degrees() < MIN_BEND_ANGLE_DEG {
            continue;
        }
        // Cap the tangent for near-reversal bends so the math stays finite.
        let half = (theta / 2.0).min(89.0_f64.to_radians());
        raws.push(Raw { idx: i, theta, setback: clr_in * half.tan() });
    }

    // Setback consumed at the start / end of each segment (nominal and mesh-effective).
    let nseg = n - 1;
    let mut sb_start = vec![0.0; nseg];
    let mut sb_end = vec![0.0; nseg];
    for r in &raws {
        sb_end[r.idx - 1] = r.setback;
        sb_start[r.idx] = r.setback;
    }
    let straight: Vec<f64> = (0..nseg).map(|s| lens[s] - sb_start[s] - sb_end[s]).collect();
    // Effective setbacks: shrink bends that do not fit so the mesh never self-overlaps.
    let mut eff: Vec<f64> = raws.iter().map(|r| r.setback).collect();
    for s in 0..nseg {
        let total = sb_start[s] + sb_end[s];
        if total > lens[s] * 0.98 && total > 1e-9 {
            let k = lens[s] * 0.98 / total;
            for (ri, r) in raws.iter().enumerate() {
                if r.idx == s || r.idx == s + 1 {
                    eff[ri] = eff[ri].min(r.setback * k);
                }
            }
        }
    }

    let push = |path: &mut RunPath, p: Vec3, t: Vec3| {
        if let Some(last) = path.polyline.last()
            && vdist(*last, p) < 1e-6 {
                return;
            }
        path.polyline.push(p);
        path.tangents.push(t);
    };

    push(&mut path, points[0], dirs[0]);
    for (ri, r) in raws.iter().enumerate() {
        let p = points[r.idx];
        let d_in = dirs[r.idx - 1];
        let d_out = dirs[r.idx];
        let t_eff = eff[ri];
        let half_tan = (r.theta / 2.0).min(89.0_f64.to_radians()).tan();
        let r_eff = if half_tan > 1e-9 { t_eff / half_tan } else { clr_in };
        let a = vsub(p, vscale(d_in, t_eff));
        let e = vadd(p, vscale(d_out, t_eff));
        // Unit vector in the bend plane, perpendicular to d_in, pointing to the inside.
        let n_in = vunit(vsub(d_out, vscale(d_in, vdot(d_in, d_out))));
        let center = vadd(a, vscale(n_in, r_eff));
        let segs = arc_segments.max(1);
        for k in 0..=segs {
            let phi = r.theta * k as f64 / segs as f64;
            let (s, c) = phi.sin_cos();
            let pos = vadd(center, vadd(vscale(n_in, -r_eff * c), vscale(d_in, r_eff * s)));
            let tan = vunit(vadd(vscale(d_in, c), vscale(n_in, s)));
            push(&mut path, pos, tan);
        }
        path.bends.push(BendGeom {
            vertex_index: r.idx,
            vertex: p,
            angle_deg: r.theta.to_degrees(),
            clr_in,
            setback_in: r.setback,
            arc_length_in: clr_in * r.theta,
            effective_clr_in: r_eff,
            tangent_start: a,
            tangent_end: e,
            center,
            plane_normal: vunit(vcross(d_in, d_out)),
        });
    }
    push(&mut path, points[n - 1], dirs[nseg - 1]);

    path.developed_length_in =
        straight.iter().sum::<f64>() + path.bends.iter().map(|b| b.arc_length_in).sum::<f64>();
    path.segment_lengths_in = lens;
    path.straight_lengths_in = straight;
    path
}

// ---------------------------------------------------------------------------------------
// YBC / LRA bend schedule
// ---------------------------------------------------------------------------------------

/// One row of a YBC (LRA) table: feed, rotate, bend.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BendRow {
    /// 1-based bend number.
    pub bend: usize,
    /// Y / L: straight feed before this bend (tangent to tangent), inches.
    pub feed_in: f64,
    /// B / R: plane rotation about the tube axis relative to the previous bend, degrees.
    pub rotation_deg: f64,
    /// C / A: bend angle, degrees.
    pub angle_deg: f64,
    pub clr_in: f64,
    pub arc_length_in: f64,
    pub setback_in: f64,
}

/// CNC tube bender program for one physical bent tube.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BendSchedule {
    pub part_id: String,
    pub name: String,
    pub weldment: String,
    pub material: String,
    pub od_in: f64,
    pub wall_in: f64,
    pub clr_in: f64,
    pub rows: Vec<BendRow>,
    /// Straight after the last bend, inches.
    pub final_straight_in: f64,
    /// Total developed centerline (cut) length, inches.
    pub developed_length_in: f64,
    pub bend_count: usize,
    /// Number of identical parts sharing this program.
    pub part_count: u32,
    /// Run ids of every identical part.
    pub member_ids: Vec<String>,
    /// Tube segment ids of the first member.
    pub tube_ids: Vec<String>,
    /// Bend intersection (XYZ) points of the first member, inches.
    pub xyz_in: Vec<Vec3>,
}

/// Round to the nearest `step` (a decimal step such as 0.001), free of binary step fuzz.
fn round_to(v: f64, step: f64) -> f64 {
    let inv = (1.0 / step).round();
    let r = (v * inv).round() / inv;
    if r == 0.0 { 0.0 } else { r }
}

/// Compute the YBC / LRA table for a run from its bend-intersection points.
pub fn compute_bend_schedule(run: &BentRunDef, material: &str) -> BendSchedule {
    let path = compute_run_path(&run.points, run.clr_in, ARC_SEGMENTS);
    let mut rows = Vec::new();
    let mut prev_normal: Option<Vec3> = None;
    let mut feed_acc = 0.0;
    let mut seg_cursor = 0usize;
    for (i, b) in path.bends.iter().enumerate() {
        // Straight feed = all trimmed straights between the previous bend and this one.
        while seg_cursor < b.vertex_index {
            feed_acc += path.straight_lengths_in[seg_cursor];
            seg_cursor += 1;
        }
        let axis = vunit(vsub(b.vertex, run.points[b.vertex_index - 1]));
        let rotation = match prev_normal {
            None => 0.0,
            Some(pn) => {
                let sin = vdot(vcross(pn, b.plane_normal), axis);
                let cos = vdot(pn, b.plane_normal);
                let mut deg = sin.atan2(cos).to_degrees();
                if deg <= -179.95 {
                    deg = 180.0;
                }
                deg
            }
        };
        rows.push(BendRow {
            bend: i + 1,
            feed_in: round_to(feed_acc, 0.001),
            rotation_deg: round_to(rotation, 0.01),
            angle_deg: round_to(b.angle_deg, 0.01),
            clr_in: b.clr_in,
            arc_length_in: round_to(b.arc_length_in, 0.001),
            setback_in: round_to(b.setback_in, 0.001),
        });
        feed_acc = 0.0;
        prev_normal = Some(b.plane_normal);
    }
    while seg_cursor < path.straight_lengths_in.len() {
        feed_acc += path.straight_lengths_in[seg_cursor];
        seg_cursor += 1;
    }
    BendSchedule {
        part_id: run.id.clone(),
        name: run.name.clone(),
        weldment: run.weldment.clone(),
        material: material.to_string(),
        od_in: run.od_in,
        wall_in: run.wall_in,
        clr_in: run.clr_in,
        bend_count: rows.len(),
        rows,
        final_straight_in: round_to(feed_acc, 0.001),
        developed_length_in: round_to(path.developed_length_in, 0.001),
        part_count: 1,
        member_ids: vec![run.id.clone()],
        tube_ids: run.tube_ids.clone(),
        xyz_in: run.points.clone(),
    }
}

/// Signature used to deduplicate identical bent parts (same stock, cut length and YBC rows).
pub fn schedule_signature(s: &BendSchedule) -> String {
    let mut sig = format!("{:.3}x{:.3}|L{:.2}", s.od_in, s.wall_in, s.developed_length_in);
    for r in &s.rows {
        sig.push_str(&format!("|{:.2},{:.1},{:.1}", r.feed_in, r.rotation_deg, r.angle_deg));
    }
    sig.push_str(&format!("|{:.2}", s.final_straight_in));
    sig
}

/// One bend schedule per bent run in the design (not deduplicated).
pub fn bend_schedules(design: &FrameDesign) -> Vec<BendSchedule> {
    let material = design.material.tube_material_spec();
    design
        .fab_runs()
        .iter()
        .filter(|r| r.points.len() > 2)
        .map(|r| compute_bend_schedule(r, &material))
        .filter(|s| s.bend_count > 0)
        .collect()
}

// ---------------------------------------------------------------------------------------
// Scene capture
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenderMesh {
    pub id: String,
    pub name: String,
    /// `"tube"`, `"flange"`, `"cover"` or `"tire_ghost"`.
    pub kind: String,
    pub weldment: String,
    /// `"primary"`, `"secondary"`, `"roll_cage"`, `"sidepod"`, `"mount"`, `"flange"`, `"cover"`, `"tire"`.
    pub category: String,
    pub color_hex: String,
    /// Flat `[x, y, z, ...]` inches.
    pub positions: Vec<f32>,
    pub normals: Vec<f32>,
    pub indices: Vec<u32>,
    pub metadata: serde_json::Value,
}

impl RenderMesh {
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }
    /// Purely visual helper geometry (bolt-hole markers, tire ghosts) excluded from CAD exports.
    pub fn is_decoration(&self) -> bool {
        self.kind == "tire_ghost" || self.metadata.get("decoration").and_then(|v| v.as_bool()).unwrap_or(false)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CenterlineRun {
    pub id: String,
    pub name: String,
    pub weldment: String,
    pub category: String,
    pub od_in: f64,
    pub bend_count: usize,
    /// Developed centerline length, inches.
    pub length_in: f64,
    /// Exact 3D polyline including sampled bend arcs.
    pub points: Vec<Vec3>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TireGhost {
    pub id: String,
    pub center: Vec3,
    /// Axle axis (unit).
    pub axis: Vec3,
    pub od_in: f64,
    pub width_in: f64,
    /// Front tires steer and sweep a larger envelope.
    pub steered: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SceneCapture {
    pub meshes: Vec<RenderMesh>,
    pub centerlines: Vec<CenterlineRun>,
    /// Bounds of the frame itself (tire ghosts excluded), inches.
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
    pub tire_ghosts: Vec<TireGhost>,
    pub triangle_count: usize,
}

/// The four reference dirt tires for a design.
pub fn tire_ghosts(design: &FrameDesign) -> Vec<TireGhost> {
    let wb = design.config.wheelbase_length;
    let half = design.config.wheelbase_width / 2.0;
    let mut out = Vec::new();
    for (tag_x, x, steered) in [("rear", 0.0, false), ("front", wb, true)] {
        for (tag_y, y) in [("L", half), ("R", -half)] {
            out.push(TireGhost {
                id: format!("tire_{tag_x}_{tag_y}"),
                center: [x, y, TIRE_AXLE_Z_IN],
                axis: [0.0, 1.0, 0.0],
                od_in: TIRE_OD_IN,
                width_in: TIRE_WIDTH_IN,
                steered,
            });
        }
    }
    out
}

/// Indexed triangle mesh under construction.
#[derive(Default)]
struct MeshBuilder {
    positions: Vec<f32>,
    normals: Vec<f32>,
    indices: Vec<u32>,
}

impl MeshBuilder {
    fn vert(&mut self, p: Vec3, n: Vec3) -> u32 {
        let idx = (self.positions.len() / 3) as u32;
        self.positions.extend([p[0] as f32, p[1] as f32, p[2] as f32]);
        self.normals.extend([n[0] as f32, n[1] as f32, n[2] as f32]);
        idx
    }
    fn pos(&self, i: u32) -> Vec3 {
        let k = i as usize * 3;
        [self.positions[k] as f64, self.positions[k + 1] as f64, self.positions[k + 2] as f64]
    }
    /// Add a triangle, flipping its winding if needed so it faces along `hint`.
    fn tri(&mut self, a: u32, b: u32, c: u32, hint: Vec3) {
        let (pa, pb, pc) = (self.pos(a), self.pos(b), self.pos(c));
        let gn = vcross(vsub(pb, pa), vsub(pc, pa));
        if vdot(gn, hint) >= 0.0 {
            self.indices.extend([a, b, c]);
        } else {
            self.indices.extend([a, c, b]);
        }
    }
    /// Quad `a-b-c-d` (perimeter order) as two consecutive triangles sharing diagonal a-c.
    fn quad(&mut self, a: u32, b: u32, c: u32, d: u32, hint: Vec3) {
        self.tri(a, b, c, hint);
        self.tri(a, c, d, hint);
    }
    fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }
    #[allow(clippy::too_many_arguments)]
    fn finish(
        self,
        id: &str,
        name: &str,
        kind: &str,
        weldment: &str,
        category: &str,
        color: &str,
        metadata: serde_json::Value,
    ) -> RenderMesh {
        RenderMesh {
            id: id.to_string(),
            name: name.to_string(),
            kind: kind.to_string(),
            weldment: weldment.to_string(),
            category: category.to_string(),
            color_hex: color.to_string(),
            positions: self.positions,
            normals: self.normals,
            indices: self.indices,
            metadata,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum EndCap {
    /// Flat closed disc (end is hidden inside a joint or behind a flange).
    Flat,
    /// Visible open tube end: wall annulus plus a recessed bore.
    Hollow,
}

/// Sweep a round tube along a sampled centerline with smooth outward normals.
fn sweep_tube(
    mb: &mut MeshBuilder,
    pts: &[Vec3],
    tans: &[Vec3],
    od: f64,
    wall: f64,
    cap_start: EndCap,
    cap_end: EndCap,
) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    let r = od / 2.0;
    let rs = RADIAL_SEGMENTS;
    // Rotation-minimizing frames by projection.
    let mut frames: Vec<(Vec3, Vec3)> = Vec::with_capacity(n);
    let mut nrm = any_perpendicular(tans[0]);
    for t in tans.iter().take(n) {
        let proj = vsub(nrm, vscale(*t, vdot(nrm, *t)));
        nrm = if vnorm(proj) > 1e-9 { vunit(proj) } else { any_perpendicular(*t) };
        frames.push((nrm, vcross(*t, nrm)));
    }
    let ring_dir = |f: &(Vec3, Vec3), k: usize| -> Vec3 {
        let a = std::f64::consts::TAU * k as f64 / rs as f64;
        vadd(vscale(f.0, a.cos()), vscale(f.1, a.sin()))
    };
    let mut rings: Vec<Vec<u32>> = Vec::with_capacity(n);
    for i in 0..n {
        let ring: Vec<u32> = (0..rs)
            .map(|k| {
                let d = ring_dir(&frames[i], k);
                mb.vert(vadd(pts[i], vscale(d, r)), d)
            })
            .collect();
        rings.push(ring);
    }
    for i in 0..n - 1 {
        for k in 0..rs {
            let k2 = (k + 1) % rs;
            let hint = vadd(ring_dir(&frames[i], k), ring_dir(&frames[i], k2));
            mb.quad(rings[i][k], rings[i][k2], rings[i + 1][k2], rings[i + 1][k], hint);
        }
    }
    let total: f64 = pts.windows(2).map(|w| vdist(w[0], w[1])).sum();
    for (at_end, cap) in [(false, cap_start), (true, cap_end)] {
        let i = if at_end { n - 1 } else { 0 };
        let out = if at_end { tans[i] } else { vscale(tans[i], -1.0) };
        let f = frames[i];
        let p = pts[i];
        let r_in = (r - wall).max(r * 0.3);
        match cap {
            EndCap::Flat => {
                let c = mb.vert(p, out);
                let ring: Vec<u32> = (0..rs).map(|k| mb.vert(vadd(p, vscale(ring_dir(&f, k), r)), out)).collect();
                for k in 0..rs {
                    mb.tri(c, ring[k], ring[(k + 1) % rs], out);
                }
            }
            EndCap::Hollow => {
                let depth = (od * 1.5).min(total * 0.4);
                let inner_p = vsub(p, vscale(out, depth));
                let o: Vec<u32> = (0..rs).map(|k| mb.vert(vadd(p, vscale(ring_dir(&f, k), r)), out)).collect();
                let a: Vec<u32> = (0..rs).map(|k| mb.vert(vadd(p, vscale(ring_dir(&f, k), r_in)), out)).collect();
                for k in 0..rs {
                    let k2 = (k + 1) % rs;
                    mb.quad(o[k], o[k2], a[k2], a[k], out);
                }
                // Bore wall (normals face the tube axis).
                let w0: Vec<u32> = (0..rs)
                    .map(|k| {
                        let d = ring_dir(&f, k);
                        mb.vert(vadd(p, vscale(d, r_in)), vscale(d, -1.0))
                    })
                    .collect();
                let w1: Vec<u32> = (0..rs)
                    .map(|k| {
                        let d = ring_dir(&f, k);
                        mb.vert(vadd(inner_p, vscale(d, r_in)), vscale(d, -1.0))
                    })
                    .collect();
                for k in 0..rs {
                    let k2 = (k + 1) % rs;
                    let hint = vscale(vadd(ring_dir(&f, k), ring_dir(&f, k2)), -1.0);
                    mb.quad(w0[k], w0[k2], w1[k2], w1[k], hint);
                }
                // Bore floor.
                let c = mb.vert(inner_p, out);
                let fl: Vec<u32> = (0..rs).map(|k| mb.vert(vadd(inner_p, vscale(ring_dir(&f, k), r_in)), out)).collect();
                for k in 0..rs {
                    mb.tri(c, fl[k], fl[(k + 1) % rs], out);
                }
            }
        }
    }
}

fn signed_area2(poly: &[[f64; 2]]) -> f64 {
    let n = poly.len();
    (0..n).map(|i| poly[i][0] * poly[(i + 1) % n][1] - poly[(i + 1) % n][0] * poly[i][1]).sum::<f64>() * 0.5
}

/// Ear-clipping triangulation of a simple polygon; returns index triples into `poly`.
pub fn triangulate_polygon(poly: &[[f64; 2]]) -> Vec<[usize; 3]> {
    let n = poly.len();
    let mut out = Vec::new();
    if n < 3 {
        return out;
    }
    let mut idx: Vec<usize> = (0..n).collect();
    if signed_area2(poly) < 0.0 {
        idx.reverse();
    }
    let cross = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    let mut guard = 0;
    while idx.len() > 3 && guard < n * n {
        guard += 1;
        let m = idx.len();
        let mut clipped = false;
        for i in 0..m {
            let (ia, ib, ic) = (idx[(i + m - 1) % m], idx[i], idx[(i + 1) % m]);
            let (a, b, c) = (poly[ia], poly[ib], poly[ic]);
            if cross(a, b, c) <= 1e-12 {
                continue;
            }
            let inside = idx.iter().any(|&j| {
                if j == ia || j == ib || j == ic {
                    return false;
                }
                let p = poly[j];
                cross(a, b, p) > 1e-12 && cross(b, c, p) > 1e-12 && cross(c, a, p) > 1e-12
            });
            if inside {
                continue;
            }
            out.push([ia, ib, ic]);
            idx.remove(i);
            clipped = true;
            break;
        }
        if !clipped {
            break;
        }
    }
    if idx.len() == 3 {
        out.push([idx[0], idx[1], idx[2]]);
    }
    out
}

/// Extrude a 2D polygon (local `u`/`v` frame at `origin`) between two offsets along `normal`.
#[allow(clippy::too_many_arguments)]
fn extrude_polygon(
    mb: &mut MeshBuilder,
    poly: &[[f64; 2]],
    origin: Vec3,
    u: Vec3,
    v: Vec3,
    normal: Vec3,
    lo: f64,
    hi: f64,
) {
    let world = |p: [f64; 2], off: f64| vadd(origin, vadd(vadd(vscale(u, p[0]), vscale(v, p[1])), vscale(normal, off)));
    let tris = triangulate_polygon(poly);
    for (off, nrm) in [(hi, normal), (lo, vscale(normal, -1.0))] {
        let vs: Vec<u32> = poly.iter().map(|p| mb.vert(world(*p, off), nrm)).collect();
        for t in &tris {
            mb.tri(vs[t[0]], vs[t[1]], vs[t[2]], nrm);
        }
    }
    let n = poly.len();
    let centroid = poly.iter().fold([0.0, 0.0], |a, p| [a[0] + p[0] / n as f64, a[1] + p[1] / n as f64]);
    for i in 0..n {
        let (p, q) = (poly[i], poly[(i + 1) % n]);
        let e = [q[0] - p[0], q[1] - p[1]];
        let mut n2 = [e[1], -e[0]];
        let mid = [(p[0] + q[0]) / 2.0 - centroid[0], (p[1] + q[1]) / 2.0 - centroid[1]];
        if n2[0] * mid[0] + n2[1] * mid[1] < 0.0 {
            n2 = [-n2[0], -n2[1]];
        }
        let nrm = vunit(vadd(vscale(u, n2[0]), vscale(v, n2[1])));
        let a = mb.vert(world(p, lo), nrm);
        let b = mb.vert(world(q, lo), nrm);
        let c = mb.vert(world(q, hi), nrm);
        let d = mb.vert(world(p, hi), nrm);
        mb.quad(a, b, c, d, nrm);
    }
}

fn circle_polygon(cx: f64, cy: f64, r: f64, segs: usize) -> Vec<[f64; 2]> {
    (0..segs)
        .map(|i| {
            let a = std::f64::consts::TAU * i as f64 / segs as f64;
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect()
}

/// Lathe a tire profile around its axle.
fn tire_mesh(mb: &mut MeshBuilder, center: Vec3, od: f64, width: f64) {
    let r = od / 2.0;
    let hw = width / 2.0;
    let rim = r * 0.53;
    // (radius, axial offset) from the left hub recess, over the tread, to the right hub recess.
    let profile: [(f64, f64); 8] = [
        (rim, -hw + 1.5),
        (rim, -hw),
        (r - 1.2, -hw),
        (r, -hw + 1.2),
        (r, hw - 1.2),
        (r - 1.2, hw),
        (rim, hw),
        (rim, hw - 1.5),
    ];
    let segs = 28;
    let radial = |k: usize| -> Vec3 {
        let a = std::f64::consts::TAU * k as f64 / segs as f64;
        [a.cos(), 0.0, a.sin()]
    };
    let at = |pr: (f64, f64), k: usize| -> Vec3 { vadd(center, vadd(vscale(radial(k), pr.0), [0.0, pr.1, 0.0])) };
    for w in profile.windows(2) {
        let (p0, p1) = (w[0], w[1]);
        let (dr, dy) = (p1.0 - p0.0, p1.1 - p0.1);
        for k in 0..segs {
            let k2 = (k + 1) % segs;
            // Normal of the lathe band: perpendicular to the profile edge, away from the tire body.
            let n_k = |kk: usize| -> Vec3 {
                let rd = radial(kk);
                let cand = vunit(vadd(vscale(rd, dy), [0.0, -dr, 0.0]));
                let mid = vsub(vscale(vadd(at(p0, kk), at(p1, kk)), 0.5), vadd(center, vscale(rd, (rim + r) / 2.0)));
                if vdot(cand, mid) < 0.0 { vscale(cand, -1.0) } else { cand }
            };
            let (na, nb) = (n_k(k), n_k(k2));
            let a = mb.vert(at(p0, k), na);
            let b = mb.vert(at(p0, k2), nb);
            let c = mb.vert(at(p1, k2), nb);
            let d = mb.vert(at(p1, k), na);
            mb.quad(a, b, c, d, vadd(na, nb));
        }
    }
    // Hub discs closing the recesses.
    for (pr, sign) in [(profile[0], -1.0), (profile[7], 1.0)] {
        let nrm = [0.0, sign, 0.0];
        let c = mb.vert(vadd(center, [0.0, pr.1, 0.0]), nrm);
        let ring: Vec<u32> = (0..segs).map(|k| mb.vert(at(pr, k), nrm)).collect();
        for k in 0..segs {
            mb.tri(c, ring[k], ring[(k + 1) % segs], nrm);
        }
    }
}

fn category_color(category: &str, aluminum: bool) -> &'static str {
    match (category, aluminum) {
        ("primary", false) => "#7d8894",
        ("primary", true) => "#c3cad1",
        ("secondary", false) => "#a3adb8",
        ("secondary", true) => "#d7dce1",
        ("roll_cage", _) => "#d9772b",
        ("sidepod", _) => "#3f8fd2",
        ("mount", _) => "#8fa36b",
        ("flange", _) => "#e2b33c",
        ("cover", _) => "#55606b",
        ("tire", _) => "#2a2a2a",
        _ => "#9aa3ad",
    }
}

fn r4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

/// Compile the full 3D scene (meshes, centerlines, bounds, tire ghosts) for a design.
pub fn compile_scene(design: &FrameDesign) -> SceneCapture {
    let mat = &design.material;
    let mut meshes: Vec<RenderMesh> = Vec::new();
    let mut centerlines: Vec<CenterlineRun> = Vec::new();

    // ---- Tubes ----
    for run in design.fab_runs() {
        let path = compute_run_path(&run.points, run.clr_in, ARC_SEGMENTS);
        if path.polyline.len() < 2 {
            continue;
        }
        let cap_for = |jid: &str| -> EndCap {
            let hidden = design
                .joints
                .get(jid)
                .is_some_and(|j| j.cope.is_some() || j.flange.is_some())
                || design.attached_tubes(jid).len() > 1;
            if hidden { EndCap::Flat } else { EndCap::Hollow }
        };
        let cap_start = run.joint_ids.first().map(|j| cap_for(j)).unwrap_or(EndCap::Hollow);
        let cap_end = run.joint_ids.last().map(|j| cap_for(j)).unwrap_or(EndCap::Hollow);
        let mut mb = MeshBuilder::default();
        sweep_tube(&mut mb, &path.polyline, &path.tangents, run.od_in, run.wall_in, cap_start, cap_end);
        let weight = tube_weight_lb(run.od_in, run.wall_in, path.developed_length_in, mat.density_lb_in3);
        let bends: Vec<serde_json::Value> = path
            .bends
            .iter()
            .map(|b| json!({"angle_deg": r4(b.angle_deg), "clr_in": b.clr_in, "setback_in": r4(b.setback_in)}))
            .collect();
        let metadata = json!({
            "od_in": run.od_in,
            "wall_in": run.wall_in,
            "clr_in": run.clr_in,
            "tier": run.tier.as_str(),
            "material": mat.tube_material_spec(),
            "cut_length_in": r4(path.developed_length_in),
            "bend_count": path.bends.len(),
            "bends": bends,
            "weight_lb": r4(weight),
            "tube_ids": run.tube_ids,
            "joint_ids": run.joint_ids,
            "is_custom": run.is_custom,
        });
        centerlines.push(CenterlineRun {
            id: run.id.clone(),
            name: run.name.clone(),
            weldment: run.weldment.clone(),
            category: run.category.clone(),
            od_in: run.od_in,
            bend_count: path.bends.len(),
            length_in: r4(path.developed_length_in),
            points: path.polyline.clone(),
        });
        meshes.push(mb.finish(
            &run.id,
            &run.name,
            "tube",
            &run.weldment,
            &run.category,
            category_color(&run.category, mat.is_aluminum),
            metadata,
        ));
    }

    // ---- Flanges ----
    let plates = design.flat_plates();
    let instances = design.flange_instances();
    let mut holes_by_weldment: Vec<(String, MeshBuilder, usize)> = Vec::new();
    for inst in &instances {
        let mut mb = MeshBuilder::default();
        extrude_polygon(&mut mb, &inst.outline_in, inst.center, inst.u, inst.v, inst.normal, inst.offset_lo, inst.offset_hi);
        let plate = plates.iter().find(|p| p.id == inst.plate_id);
        let weight = plate
            .map(|p| plate_weight_lb(plate_net_area_in2(p), p.thickness_in, mat.sheet_density_lb_in3))
            .unwrap_or(0.0);
        let e = inst.bolt_offset_in;
        let metadata = json!({
            "joint_id": inst.joint_id,
            "tube_id": inst.tube_id,
            "plate_id": inst.plate_id,
            "thickness_in": inst.thickness_in,
            "size_in": inst.size_in,
            "material": inst.material_spec,
            "sheet_group": inst.sheet_group,
            "bolt": inst.bolt,
            "bolt_pattern": {
                "count": 4,
                "square_in": r4(2.0 * e),
                "hole_dia_in": inst.bolt_hole_dia_in,
            },
            "tube_tilt_deg": inst.tilt_deg,
            "weight_lb": r4(weight),
        });
        meshes.push(mb.finish(
            &inst.id,
            &inst.name,
            "flange",
            &inst.weldment,
            "flange",
            category_color("flange", false),
            metadata,
        ));
        // Dark bolt-hole markers, proud of both faces, merged per weldment.
        let slot = match holes_by_weldment.iter().position(|(w, _, _)| w == &inst.weldment) {
            Some(i) => i,
            None => {
                holes_by_weldment.push((inst.weldment.clone(), MeshBuilder::default(), 0));
                holes_by_weldment.len() - 1
            }
        };
        let (_, hb, count) = &mut holes_by_weldment[slot];
        for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let poly = circle_polygon(sx * e, sy * e, inst.bolt_hole_dia_in / 2.0, 10);
            extrude_polygon(hb, &poly, inst.center, inst.u, inst.v, inst.normal, inst.offset_lo - 0.012, inst.offset_hi + 0.012);
            *count += 1;
        }
    }
    for (weldment, hb, count) in holes_by_weldment {
        if hb.triangle_count() == 0 {
            continue;
        }
        let id = format!("bolt_holes_{}", crate::frame::slug(&weldment));
        meshes.push(hb.finish(
            &id,
            &format!("{weldment} bolt holes"),
            "flange",
            &weldment,
            "flange",
            "#14171a",
            json!({"decoration": true, "hole_count": count}),
        ));
    }

    // ---- Covers ----
    for c in design.covers.values() {
        let mut mb = MeshBuilder::default();
        let origin = [0.0, 0.0, c.z_top_in];
        let (u, v, nrm) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
        extrude_polygon(&mut mb, &c.polygon_in, origin, u, v, nrm, -c.thickness_in, 0.0);
        let plate = plates.iter().find(|p| p.id == c.id);
        let area = plate.map(plate_net_area_in2).unwrap_or(0.0);
        let weight = plate_weight_lb(area, c.thickness_in, mat.sheet_density_lb_in3);
        meshes.push(mb.finish(
            &c.id,
            &c.name,
            "cover",
            &c.weldment,
            "cover",
            category_color("cover", false),
            json!({
                "thickness_in": c.thickness_in,
                "material": c.material_spec,
                "sheet_group": c.sheet_group,
                "area_in2": r4(area),
                "hole_count": c.holes.len(),
                "hole_dia_in": c.holes.first().map(|h| h.diameter_in),
                "weight_lb": r4(weight),
                "tube_ids": c.tube_ids,
            }),
        ));
        let mut hb = MeshBuilder::default();
        for h in &c.holes {
            let poly = circle_polygon(h.x_in, h.y_in, h.diameter_in / 2.0, 8);
            extrude_polygon(&mut hb, &poly, origin, u, v, nrm, -c.thickness_in - 0.012, 0.012);
        }
        if hb.triangle_count() > 0 {
            meshes.push(hb.finish(
                &format!("{}_holes", c.id),
                &format!("{} mounting holes", c.name),
                "cover",
                &c.weldment,
                "cover",
                "#14171a",
                json!({"decoration": true, "hole_count": c.holes.len()}),
            ));
        }
    }

    // ---- Bounds (frame only) ----
    let mut bmin = [f64::INFINITY; 3];
    let mut bmax = [f64::NEG_INFINITY; 3];
    for m in &meshes {
        for p in m.positions.chunks_exact(3) {
            for a in 0..3 {
                bmin[a] = bmin[a].min(p[a] as f64);
                bmax[a] = bmax[a].max(p[a] as f64);
            }
        }
    }
    if !bmin[0].is_finite() {
        bmin = [0.0; 3];
        bmax = [0.0; 3];
    }

    // ---- Tire ghosts ----
    let ghosts = tire_ghosts(design);
    for g in &ghosts {
        let mut mb = MeshBuilder::default();
        tire_mesh(&mut mb, g.center, g.od_in, g.width_in);
        meshes.push(mb.finish(
            &g.id,
            &format!("Dirt tire {}x{} ({})", g.od_in, g.width_in, g.id.trim_start_matches("tire_")),
            "tire_ghost",
            "Reference",
            "tire",
            category_color("tire", false),
            json!({"od_in": g.od_in, "width_in": g.width_in, "opacity": 0.28, "steered": g.steered}),
        ));
    }

    let triangle_count = meshes.iter().map(RenderMesh::triangle_count).sum();
    SceneCapture {
        meshes,
        centerlines,
        bounds_min: bmin.map(r4),
        bounds_max: bmax.map(r4),
        tire_ghosts: ghosts,
        triangle_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigPatch, FrameConfig};
    use crate::frame::build_frame;

    #[test]
    fn right_angle_bend_math() {
        // 90 deg bend, CLR 3: setback = 3, arc = 3*pi/2.
        let pts = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0]];
        let path = compute_run_path(&pts, 3.0, 10);
        assert_eq!(path.bends.len(), 1);
        let b = &path.bends[0];
        assert!((b.angle_deg - 90.0).abs() < 1e-9);
        assert!((b.setback_in - 3.0).abs() < 1e-9);
        assert!((b.arc_length_in - 1.5 * std::f64::consts::PI).abs() < 1e-9);
        assert!(vdist(b.tangent_start, [7.0, 0.0, 0.0]) < 1e-9);
        assert!(vdist(b.tangent_end, [10.0, 3.0, 0.0]) < 1e-9);
        assert!(vdist(b.center, [7.0, 3.0, 0.0]) < 1e-9);
        assert!((path.developed_length_in - (7.0 + 7.0 + 1.5 * std::f64::consts::PI)).abs() < 1e-9);
        // 2 straight ends + 11 arc samples; every arc sample sits exactly CLR from the center.
        assert_eq!(path.polyline.len(), 13);
        for (p, t) in path.polyline[1..12].iter().zip(&path.tangents[1..12]) {
            assert!((vdist(*p, b.center) - 3.0).abs() < 1e-9);
            assert!(vdot(vsub(*p, b.center), *t).abs() < 1e-9);
        }
        assert!(vdist(path.tangents[12], [0.0, 1.0, 0.0]) < 1e-9);
    }

    #[test]
    fn ybc_rotation_between_bend_planes() {
        // Bend 1 in the XY plane, bend 2 turns up into Z: 90 deg plane rotation.
        let run = BentRunDef {
            id: "t".into(),
            name: "t".into(),
            points: vec![[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [10.0, 10.0, 10.0]],
            joint_ids: vec![],
            tube_ids: vec![],
            tier: crate::config::TubeTier::Secondary,
            od_in: 1.0,
            wall_in: 0.083,
            clr_in: 3.0,
            min_straight_in: 2.25,
            oshcut_profile_id: None,
            weldment: "w".into(),
            category: "secondary".into(),
            is_custom: true,
        };
        let s = compute_bend_schedule(&run, "steel");
        assert_eq!(s.bend_count, 2);
        assert_eq!(s.rows[0].feed_in, 7.0);
        assert_eq!(s.rows[0].rotation_deg, 0.0);
        assert_eq!(s.rows[0].angle_deg, 90.0);
        assert_eq!(s.rows[1].feed_in, 4.0);
        assert_eq!(s.rows[1].rotation_deg.abs(), 90.0);
        assert_eq!(s.final_straight_in, 7.0);
        assert!((s.developed_length_in - (18.0 + 3.0 * std::f64::consts::PI)).abs() < 1e-3);
        // The mirror-image part has the opposite rotation sign and is a different part.
        let mut mirrored = run.clone();
        for p in &mut mirrored.points {
            p[1] = -p[1];
        }
        let m = compute_bend_schedule(&mirrored, "steel");
        assert_eq!(m.rows[1].rotation_deg, -s.rows[1].rotation_deg);
        assert_ne!(schedule_signature(&m), schedule_signature(&s));
    }

    #[test]
    fn default_scene_is_complete_and_light() {
        let d = build_frame(&FrameConfig::default()).unwrap();
        let scene = compile_scene(&d);
        let count = |k: &str| scene.meshes.iter().filter(|m| m.kind == k).count();
        assert_eq!(count("tube"), 91);
        assert_eq!(count("tire_ghost"), 4);
        assert_eq!(scene.tire_ghosts.len(), 4);
        // 31 plates + 2 merged bolt-hole marker meshes.
        assert_eq!(count("flange"), 33);
        assert_eq!(scene.centerlines.len(), 91);
        assert!(
            (15_000..=40_000).contains(&scene.triangle_count),
            "triangle count {}",
            scene.triangle_count
        );
        for m in &scene.meshes {
            assert_eq!(m.positions.len(), m.normals.len());
            assert!(m.positions.len() % 3 == 0 && m.indices.len() % 3 == 0 && !m.indices.is_empty());
            let nv = (m.positions.len() / 3) as u32;
            assert!(m.indices.iter().all(|i| *i < nv));
            assert!(m.positions.iter().all(|v| v.is_finite()));
            for n in m.normals.chunks_exact(3) {
                let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                assert!((l - 1.0).abs() < 1e-3, "{} normal length {l}", m.id);
            }
        }
        // Frame bounds: tail -10.5 - r .. nose 70 + r, sidepods +-18.5, hoop top 38.125.
        assert!((scene.bounds_min[0] + 11.125).abs() < 0.01, "{:?}", scene.bounds_min);
        assert!((scene.bounds_max[0] - 70.625).abs() < 0.01, "{:?}", scene.bounds_max);
        assert!((scene.bounds_max[1] - 18.5).abs() < 0.02 && (scene.bounds_min[1] + 18.5).abs() < 0.02);
        // The 3.0 in lower suspension flanges hang 0.875 in below the rail underside.
        assert!((scene.bounds_min[2] + 0.875).abs() < 0.01, "{:?}", scene.bounds_min);
        assert!((scene.bounds_max[2] - 38.125).abs() < 0.05, "{:?}", scene.bounds_max);
        // Tire ghosts at the axle stations.
        let fl = scene.tire_ghosts.iter().find(|t| t.id == "tire_front_L").unwrap();
        assert_eq!(fl.center, [64.0, 25.0, 7.5]);
        // Hoop mesh carries fabrication metadata.
        let hoop = scene.meshes.iter().find(|m| m.id == "cage_hoop").unwrap();
        assert_eq!(hoop.metadata["bend_count"], 2);
        assert_eq!(hoop.category, "roll_cage");
        assert!(hoop.metadata["weight_lb"].as_f64().unwrap() > 4.0);
        let json = serde_json::to_string(&scene).unwrap();
        assert!(json.len() < 6_000_000, "scene JSON is {} bytes", json.len());
    }

    #[test]
    fn tube_side_triangles_face_outward() {
        let d = build_frame(&FrameConfig::default()).unwrap();
        let scene = compile_scene(&d);
        let m = scene.meshes.iter().find(|m| m.id == "main_low_L").unwrap();
        let p = |i: u32| -> Vec3 {
            let k = i as usize * 3;
            [m.positions[k] as f64, m.positions[k + 1] as f64, m.positions[k + 2] as f64]
        };
        let nrm = |i: u32| -> Vec3 {
            let k = i as usize * 3;
            [m.normals[k] as f64, m.normals[k + 1] as f64, m.normals[k + 2] as f64]
        };
        for t in m.indices.chunks_exact(3) {
            let gn = vcross(vsub(p(t[1]), p(t[0])), vsub(p(t[2]), p(t[0])));
            let avg = vadd(vadd(nrm(t[0]), nrm(t[1])), nrm(t[2]));
            assert!(vdot(gn, avg) >= -1e-6);
        }
    }

    #[test]
    fn scene_tracks_overrides_belly_pan_and_custom_tubes() {
        let mut cfg = FrameConfig { include_belly_pan: true, ..Default::default() };
        let base = compile_scene(&build_frame(&cfg).unwrap());
        let pan = base.meshes.iter().find(|m| m.id == "belly_pan").unwrap();
        assert_eq!(pan.kind, "cover");
        assert!(pan.metadata["weight_lb"].as_f64().unwrap() > 30.0);
        let pan_min_z = pan.positions.chunks_exact(3).map(|p| p[2]).fold(f32::INFINITY, f32::min);
        assert!((pan_min_z + 0.120).abs() < 1e-4);

        cfg.apply_patch(
            &serde_json::from_value::<ConfigPatch>(serde_json::json!({
                "add_custom_tubes": [{"id": "wing_stay", "tier": "secondary",
                    "points": [[-10.5, 0.0, 11.5], [-14.0, 0.0, 20.0], [-14.0, 0.0, 30.0]]}],
                "remove_tube_ids": ["cage_brow_bar"]
            }))
            .unwrap(),
        );
        let scene = compile_scene(&build_frame(&cfg).unwrap());
        let stay = scene.meshes.iter().find(|m| m.id == "wing_stay").unwrap();
        assert_eq!(stay.metadata["bend_count"], 1);
        assert_eq!(stay.weldment, "Custom Accessory");
        assert!(scene.meshes.iter().all(|m| m.id != "cage_brow_bar"));
        assert!(scene.centerlines.iter().any(|c| c.id == "wing_stay" && c.points.len() == 13));
        assert!((scene.bounds_min[0] + 14.5).abs() < 0.01);
    }

    #[test]
    fn ear_clipping_handles_concave_polygons() {
        let l_shape = [[0.0, 0.0], [4.0, 0.0], [4.0, 1.0], [1.0, 1.0], [1.0, 4.0], [0.0, 4.0]];
        let tris = triangulate_polygon(&l_shape);
        assert_eq!(tris.len(), 4);
        let area: f64 = tris
            .iter()
            .map(|t| signed_area2(&[l_shape[t[0]], l_shape[t[1]], l_shape[t[2]]]).abs())
            .sum();
        assert!((area - 7.0).abs() < 1e-9);
    }
}
