// Turns a Rust `CamJobResult` into one flat, millimetre, sheet-space description that
// both the 2D SVG viewer and the 3D sheet overlay draw from.
//
// The contract fixes `toolpath_segments[].{from,to,kind}` and the sheet size, but leaves
// `PlacedPart2d` and the segment units ("inches for 3D + mm for 2D") open, so this reads
// the plausible spellings and resolves units explicitly: coordinates are read only from
// a `_mm` or `_in` suffixed field. A field with no unit suffix is never guessed at; the
// part or move is left out and reported in `SheetModel.errors`.

import type { CamJobResult, Json, JsonObject, RenderMesh } from "../api/types";

export type Pt = [number, number];
export const MM_PER_IN = 25.4;

export interface SheetPart {
  /** Unique per placed copy: `<plate_id>#<copy_index>`. */
  id: string;
  /** The `FlatPlateSpec` id this copy was cut from (a valid CAM `sheet_group`). */
  plateId: string;
  name: string;
  outline: Pt[];
  holes: Pt[][];
  /** 3D meshes made from this plate (flange instances share a plate; a cover is its own). */
  meshIds: string[];
}

export interface SheetSeg {
  kind: "rapid" | "cut" | "lead";
  a: Pt;
  b: Pt;
}

export interface SheetModel {
  widthMm: number;
  heightMm: number;
  parts: SheetPart[];
  segs: SheetSeg[];
  pierces: Pt[];
  /** Cut + lead length actually traversed with the tool on, in mm. */
  cutLengthMm: number;
  rapidLengthMm: number;
  /** Data that was not drawn because its units are unknown. Empty when all is well. */
  errors: string[];
}

function num(v: Json | undefined): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

function isObj(v: Json | undefined): v is JsonObject {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function toPt(v: Json | undefined): Pt | null {
  if (Array.isArray(v) && v.length >= 2) {
    const x = num(v[0]);
    const y = num(v[1]);
    return x !== null && y !== null ? [x, y] : null;
  }
  if (isObj(v)) {
    const x = num(v.x);
    const y = num(v.y);
    return x !== null && y !== null ? [x, y] : null;
  }
  return null;
}

function toPoly(v: Json | undefined): Pt[] | null {
  if (!Array.isArray(v) || v.length < 2) return null;
  const pts: Pt[] = [];
  for (const item of v) {
    const p = toPt(item);
    if (!p) return null;
    pts.push(p);
  }
  return pts;
}

function circle(cx: number, cy: number, r: number, n = 28): Pt[] {
  const pts: Pt[] = [];
  for (let i = 0; i < n; i++) {
    const t = (i / n) * Math.PI * 2;
    pts.push([cx + Math.cos(t) * r, cy + Math.sin(t) * r]);
  }
  return pts;
}

/**
 * A hole is the Rust `holes_mm` triple `[cx, cy, radius]`, a polygon, or a circle record
 * (`{center|x,y|cx,cy, diameter|d|radius|r}`).
 */
function toHole(v: Json | undefined): Pt[] | null {
  if (Array.isArray(v) && v.length === 3) {
    const [cx, cy, r] = [num(v[0]), num(v[1]), num(v[2])];
    if (cx !== null && cy !== null && r !== null) return r > 0 ? circle(cx, cy, r) : null;
  }
  const poly = toPoly(v);
  if (poly && poly.length >= 3) return poly;
  if (!isObj(v)) return null;
  const c = toPt(v.center ?? v.center_mm ?? v.centre) ?? toPt([v.cx ?? v.x ?? null, v.cy ?? v.y ?? null]);
  const d = num(v.diameter_mm) ?? num(v.diameter) ?? num(v.d);
  const r = d !== null ? d / 2 : (num(v.radius_mm) ?? num(v.radius) ?? num(v.r));
  if (c && r !== null && r > 0) return circle(c[0], c[1], r);
  const inner = toPoly(v.points ?? v.outline ?? v.polygon);
  return inner && inner.length >= 3 ? inner : null;
}

interface Picked {
  value: Json;
  /** Millimetres per unit of `value`: 1 for a `_mm` field, 25.4 for an `_in` field. */
  scale: number;
}

/** The first `<base>_mm`, else `<base>_in`, field present. Un-suffixed fields are not read. */
function pick(o: JsonObject, bases: string[]): Picked | null {
  for (const b of bases) {
    if (o[`${b}_mm`] != null) return { value: o[`${b}_mm`], scale: 1 };
  }
  for (const b of bases) {
    if (o[`${b}_in`] != null) return { value: o[`${b}_in`], scale: MM_PER_IN };
  }
  return null;
}

/** The first un-suffixed spelling present, for the error message. */
function unsuffixedKey(o: JsonObject, bases: string[]): string | null {
  return bases.find((b) => o[b] != null) ?? null;
}

function scalePts(pts: Pt[], s: number): Pt[] {
  return s === 1 ? pts : pts.map(([x, y]) => [x * s, y * s] as Pt);
}

function rectFrom(o: JsonObject): Picked | null {
  const min = pick(o, ["min", "bbox_min"]);
  const max = pick(o, ["max", "bbox_max"]);
  if (min && max) {
    const a = toPt(min.value);
    const b = toPt(max.value);
    if (a && b) {
      // Each corner is converted with its own unit before they are combined.
      const [x0, y0, x1, y1] = [a[0] * min.scale, a[1] * min.scale, b[0] * max.scale, b[1] * max.scale];
      return { value: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]], scale: 1 };
    }
  }
  const mm = (p: Picked | null): number | null => {
    const v = num(p?.value);
    return p && v !== null ? v * p.scale : null;
  };
  const xv = mm(pick(o, ["x", "origin_x"]));
  const yv = mm(pick(o, ["y", "origin_y"]));
  const wv = mm(pick(o, ["width", "w"]));
  const hv = mm(pick(o, ["height", "h"]));
  if (xv !== null && yv !== null && wv !== null && hv !== null) {
    return { value: [[xv, yv], [xv + wv, yv], [xv + wv, yv + hv], [xv, yv + hv]], scale: 1 };
  }
  return null;
}

const OUTLINE_KEYS = ["outline", "outer", "polygon", "contour", "points", "boundary"];
const HOLE_KEYS = ["holes", "inners", "inner", "bolt_holes", "cutouts"];

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

export function buildSheetModel(cam: CamJobResult, meshes: RenderMesh[] = []): SheetModel {
  // plate id -> meshes built from it (flange meshes carry `metadata.plate_id`; covers share the id).
  const meshesByPlate = new Map<string, string[]>();
  for (const m of meshes) {
    if (m.kind !== "flange" && m.kind !== "cover") continue;
    const meta = m.metadata;
    const plate = isObj(meta) && typeof meta.plate_id === "string" ? meta.plate_id : m.id;
    const list = meshesByPlate.get(plate);
    if (list) list.push(m.id);
    else meshesByPlate.set(plate, [m.id]);
  }

  const widthMm = cam.sheet_width_mm > 0 ? cam.sheet_width_mm : 1219.2;
  const heightMm = cam.sheet_height_mm > 0 ? cam.sheet_height_mm : 1219.2;

  const errors: string[] = [];

  // ---- placed parts
  const parts: SheetPart[] = [];
  let partsNoUnit = 0;
  let holesNoUnit = 0;
  let noUnitExample = "";
  (cam.placed_parts ?? []).forEach((part, i) => {
    const p = part as unknown as Json;
    if (!isObj(p)) return;
    const outlinePick = pick(p, OUTLINE_KEYS) ?? rectFrom(p);
    if (!outlinePick) {
      const bare = unsuffixedKey(p, OUTLINE_KEYS);
      if (bare) {
        partsNoUnit += 1;
        noUnitExample ||= bare;
      }
      return;
    }
    const outline = toPoly(outlinePick.value);
    if (!outline || outline.length < 3) return;
    const holesPick = pick(p, HOLE_KEYS);
    const holes: Pt[][] = [];
    if (holesPick && Array.isArray(holesPick.value)) {
      for (const h of holesPick.value) {
        const poly = toHole(h);
        if (poly) holes.push(scalePts(poly, holesPick.scale));
      }
    } else if (!holesPick && unsuffixedKey(p, HOLE_KEYS)) {
      holesNoUnit += 1;
    }
    const plateId = String(p.plate_id ?? p.id ?? p.part_id ?? p.name ?? `part-${i + 1}`);
    const id = `${plateId}#${num(p.copy_index) ?? i}`;
    parts.push({ id, plateId, name: String(p.name ?? p.label ?? plateId), outline: scalePts(outline, outlinePick.scale), holes, meshIds: meshesByPlate.get(plateId) ?? [] });
  });
  if (partsNoUnit > 0) {
    errors.push(
      `${plural(partsNoUnit, "placed part was", "placed parts were")} not drawn: the outline has no unit. ColdSteel reads "outer_mm" or "outer_in" and does not guess whether "${noUnitExample}" is millimetres or inches.`,
    );
  }
  if (holesNoUnit > 0) {
    errors.push(`Holes on ${plural(holesNoUnit, "part were", "parts were")} not drawn: expected "holes_mm" or "holes_in", got a field with no unit.`);
  }

  // ---- toolpath
  const segs: SheetSeg[] = [];
  const pierces: Pt[] = [];
  let cutLengthMm = 0;
  let rapidLengthMm = 0;
  let segsNoUnit = 0;
  for (const s of cam.toolpath_segments ?? []) {
    if (!isObj(s as unknown as Json)) continue;
    const o = s as unknown as JsonObject;
    const from = pick(o, ["from"]);
    const to = pick(o, ["to"]);
    if (!from || !to) {
      if (o.from != null || o.to != null) segsNoUnit += 1;
      continue;
    }
    const pa = toPt(from.value);
    const pb = toPt(to.value);
    if (!pa || !pb) continue;
    const a: Pt = [pa[0] * from.scale, pa[1] * from.scale];
    const b: Pt = [pb[0] * to.scale, pb[1] * to.scale];
    const kindRaw = String(o.kind ?? "cut").toLowerCase();
    const len = Math.hypot(b[0] - a[0], b[1] - a[1]);
    if (kindRaw === "pierce") {
      pierces.push(b);
      continue;
    }
    const kind: SheetSeg["kind"] = kindRaw === "rapid" ? "rapid" : kindRaw === "lead" ? "lead" : "cut";
    if (kind === "rapid") rapidLengthMm += len;
    else cutLengthMm += len;
    if (len > 1e-9) segs.push({ kind, a, b });
  }
  if (segsNoUnit > 0) {
    errors.push(
      `${plural(segsNoUnit, "toolpath move was", "toolpath moves were")} not drawn: expected "from_mm" / "to_mm" (or "_in"), got coordinates with no unit. The toolpath preview and the cut length are incomplete.`,
    );
  }

  return { widthMm, heightMm, parts, segs, pierces, cutLengthMm, rapidLengthMm, errors };
}

/** Human names for unplaced parts, which may be ids or small records. */
export function unplacedNames(cam: CamJobResult): string[] {
  return ((cam.unplaced_parts ?? []) as Json[]).map((u) => {
    if (typeof u === "string") return u;
    if (isObj(u)) return String(u.name ?? u.id ?? JSON.stringify(u));
    return String(u);
  });
}
