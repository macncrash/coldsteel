import type { Json, JsonObject } from "../api/types";

export function isObj(v: Json | undefined): v is JsonObject {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

export function fmtNum(v: number, digits = 2): string {
  if (!Number.isFinite(v)) return "—";
  if (Number.isInteger(v) && Math.abs(v) < 1e9) return String(v);
  return v.toFixed(digits).replace(/\.?0+$/, (m) => (m.startsWith(".") ? "" : m));
}

const UNIT_SUFFIXES: [RegExp, string][] = [
  [/_in$/, "″"],
  [/_inches$/, "″"],
  [/_mm$/, " mm"],
  [/_lb$/, " lb"],
  [/_lbs$/, " lb"],
  [/_deg$/, "°"],
  [/_psi$/, " psi"],
  [/_ksi$/, " ksi"],
];

const KEY_LABELS: Record<string, string> = {
  od: "OD",
  id: "ID",
  clr: "CLR",
  od_in: "OD",
  wall: "Wall",
  wall_in: "Wall",
  cut_length: "Cut length",
  cut_length_in: "Cut length",
  weight_lb: "Weight",
  bend_count: "Bends",
  bolt_pattern: "Bolt pattern",
  bolt_circle_in: "Bolt circle",
  dfm: "DFM",
  bom: "BOM",
  ybc: "YBC",
  lra: "LRA",
};

/** "cut_length_in" -> { label: "Cut length", unit: "″" } */
export function prettyKey(key: string): { label: string; unit: string } {
  let unit = "";
  let base = key;
  for (const [re, u] of UNIT_SUFFIXES) {
    if (re.test(key)) {
      unit = u;
      base = key.replace(re, "");
      break;
    }
  }
  const known = KEY_LABELS[key] ?? KEY_LABELS[base];
  if (known) return { label: known, unit };
  const words = base.split(/[_\s]+/).filter(Boolean);
  const label = words.map((w, i) => (KEY_LABELS[w] ? KEY_LABELS[w] : i === 0 ? w.charAt(0).toUpperCase() + w.slice(1) : w)).join(" ");
  return { label: label || key, unit };
}

// Inch-denominated keys the contract names without a unit suffix.
const IMPLIED_INCH = new Set(["od", "wall", "cut_length", "length", "clr", "thickness", "bolt_circle", "hole_diameter", "width", "height"]);

export function fmtValue(key: string, v: Json): string {
  if (v === null || v === undefined) return "—";
  if (typeof v === "boolean") return v ? "yes" : "no";
  if (typeof v === "number") {
    const { unit } = prettyKey(key);
    const digits = /weight|_lb/.test(key) ? 2 : 3;
    return `${fmtNum(v, digits)}${unit || (IMPLIED_INCH.has(key) ? "″" : "")}`;
  }
  if (typeof v === "string") return v;
  if (Array.isArray(v)) {
    if (v.every((x) => typeof x === "number")) return `[${(v as number[]).map((x) => fmtNum(x, 3)).join(", ")}]`;
    if (v.every((x) => typeof x === "string")) return (v as string[]).join(", ");
    return `${v.length} item${v.length === 1 ? "" : "s"}`;
  }
  // Small nested record (e.g. a bolt pattern): flatten onto one line.
  return Object.entries(v)
    .filter(([, x]) => x === null || typeof x !== "object")
    .map(([k, x]) => `${prettyKey(k).label.toLowerCase()} ${fmtValue(k, x)}`)
    .join(" · ");
}

const META_ORDER = ["material", "od", "od_in", "wall", "wall_in", "cut_length", "cut_length_in", "bend_count", "weight_lb", "thickness", "thickness_in", "bolt_pattern", "bolt_count", "bolt_circle_in", "hole_diameter_in"];

/** Ordered `label: value` rows for an arbitrary metadata object. */
export function metadataRows(meta: Json | undefined): { key: string; label: string; value: string }[] {
  if (!isObj(meta)) return [];
  const keys = Object.keys(meta);
  keys.sort((a, b) => {
    const ia = META_ORDER.indexOf(a);
    const ib = META_ORDER.indexOf(b);
    return (ia === -1 ? 999 : ia) - (ib === -1 ? 999 : ib);
  });
  const rows: { key: string; label: string; value: string }[] = [];
  for (const key of keys) {
    const v = meta[key];
    if (v === null || v === undefined || v === "") continue;
    if (key === "id" || key === "name" || key === "weldment") continue; // already in the card header
    const value = fmtValue(key, v);
    if (!value) continue;
    rows.push({ key, label: prettyKey(key).label, value });
  }
  return rows;
}

export function slugify(s: string): string {
  return s.trim().toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "");
}

export const MATERIAL_LABELS: Record<string, string> = {
  "4130": "4130 Chromoly (N)",
  "1020_dom": "1020 DOM Mild Steel",
  a513: "A513 ERW Mild Steel",
  "6061_t6": "6061-T6 Aluminum",
};

/** The tube id a mesh stands for: `metadata.tube_id` when Rust reports one, else the mesh id. */
export function tubeIdOf(mesh: { id: string; metadata: Json }): string {
  const m = mesh.metadata;
  if (isObj(m) && typeof m.tube_id === "string" && m.tube_id) return m.tube_id;
  return mesh.id;
}
