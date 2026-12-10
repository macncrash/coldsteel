// TypeScript mirror of docs/CONTRACT.md. Field names match the Rust serde JSON exactly.
// Structs the contract names but does not spell out (WeldmentSummary, BendSchedule,
// DfmIssue, PlacedPart2d, CenterlineRun, TireGhost, ...) are typed loosely and read
// through tolerant accessors so the UI keeps working as the Rust side settles.

export type Vec3 = [number, number, number];
export type Json = string | number | boolean | null | Json[] | { [key: string]: Json };
export type JsonObject = { [key: string]: Json };

// ---------------------------------------------------------------- config.rs

export type MaterialKey = "4130" | "1020_dom" | "a513" | "6061_t6";
export type TubeTier = "Primary" | "Secondary";

export interface CustomTube {
  id: string;
  name: string;
  /** >= 2 points; interior vertices become rotary bends. Inches, Z-up. */
  points: Vec3[];
  tier: TubeTier;
  weldment: string;
  flange_start: JsonObject | null;
  flange_end: JsonObject | null;
}

export interface DesignOverrides {
  cockpit_half_width: number | null;
  beltline_height: number | null;
  roll_cage_height: number | null;
  dash_height: number | null;
  custom_tubes: CustomTube[];
  removed_tube_ids: string[];
  flange_overrides: JsonObject[];
}

export interface FrameConfig {
  name: string;
  wheelbase_length: number;
  wheelbase_width: number;
  material: string;
  include_roll_cage: boolean;
  include_sidepods: boolean;
  include_belly_pan: boolean;
  overrides: DesignOverrides;
}

export type OverrideKey = "cockpit_half_width" | "beltline_height" | "roll_cage_height" | "dash_height";

// -------------------------------------------------------------- geometry.rs

export type MeshKind = "tube" | "flange" | "cover" | "tire_ghost";

export interface RenderMesh {
  id: string;
  name: string;
  kind: MeshKind | string;
  weldment: string;
  category: string;
  color_hex: string;
  positions: number[];
  normals: number[];
  indices: number[];
  metadata: Json;
}

export interface SceneCapture {
  meshes: RenderMesh[];
  centerlines: JsonObject[];
  bounds_min: Vec3;
  bounds_max: Vec3;
  tire_ghosts: JsonObject[];
}

// ------------------------------------------------------------------- dfm.rs

export interface DfmReport {
  ok: boolean;
  counts: { error: number; warning: number; info: number };
  total_weight_lb: number;
  total_stock_length_in: number;
  tube_count: number;
  bent_run_count: number;
  flange_count: number;
  cover_count: number;
  unique_bom_lines: number;
  bounds_in: { min: Vec3; max: Vec3; size: Vec3 };
  weldments: JsonObject[];
  bend_schedules: JsonObject[];
  issues: JsonObject[];
}

// ------------------------------------------------------------------- cam.rs

// serde `rename_all = "snake_case"` in cam.rs: these are the exact strings on the wire.
export type CamProcess = "plasma" | "laser" | "mill";
export type ControllerDialect =
  | "grbl_laser"
  | "grbl_mill"
  | "linux_cnc_qt_plasma_c"
  | "linux_cnc_mill"
  | "haas_ngc"
  | "centroid_plasma"
  | "centroid_mill";

export interface CamJobConfig {
  process: CamProcess;
  controller: ControllerDialect;
  sheet_width_in: number;
  sheet_height_in: number;
  /** Kerf width for plasma/laser, or tool diameter for the mill. */
  kerf_mm: number;
  part_spacing_mm: number;
  edge_margin_mm: number;
  feed_mm_min: number;
  /**
   * Laser / plasma: must be 0. Every thermal controller here is fixed-height, and the
   * machine's own material table (QtPlasmaC, Centroid) owns the pierce delay.
   */
  pierce_delay_s: number;
  cut_height_mm: number;
  /** Laser / plasma: must equal `cut_height_mm` (the controller owns the pierce height). */
  pierce_height_mm: number;
  sheet_group: string;
  accept_unchecked_machine: boolean;
  /**
   * Mill only. `false` (the default, also when omitted) leaves a +0.15 mm protective skin
   * above Z0; `true` cuts through to Z0, into the spoilboard.
   */
  cut_through_spoilboard: boolean;
}

export type ToolpathKind = "rapid" | "cut" | "lead" | "pierce" | "plunge";

/** One motion parsed from the released program: sheet / work coordinates in mm. */
export interface ToolpathSeg {
  from_mm: Vec3;
  to_mm: Vec3;
  kind: ToolpathKind | string;
}

/** One nested plate copy on the sheet, in mm. */
export interface PlacedPart2d {
  plate_id: string;
  name: string;
  copy_index: number;
  x_mm: number;
  y_mm: number;
  rotation_deg: number;
  outer_mm: [number, number][];
  /** Circular holes as `[cx, cy, radius]`. */
  holes_mm: [number, number, number][];
}

export interface CamJobResult {
  /** True only when camlib released a verified program. */
  ok: boolean;
  released: boolean;
  process: CamProcess;
  controller: ControllerDialect;
  gcode: string | null;
  lines: number;
  motions: number;
  safety_warning: string;
  nest_utilization: number;
  placed_parts: PlacedPart2d[];
  unplaced_parts: string[];
  min_part_distance_mm: number | null;
  toolpath_segments: ToolpathSeg[];
  findings: Json;
  sheet_width_mm: number;
  sheet_height_mm: number;
  notes: string[];
}

// ---------------------------------------------------------------- server API

export interface Health {
  status: string;
  version: string;
  llm_url: string;
  camlib_enabled: boolean;
}

export interface AppState {
  revision: number;
  config: FrameConfig;
  scene: SceneCapture;
  dfm: DfmReport;
  cam_result: CamJobResult | null;
  can_undo: boolean;
  can_redo: boolean;
  materials: Json;
  /** Generated design title (the config name, or the default Sloth-Kart title). */
  design_name: string;
  /** Sheet groups present in this design, e.g. `"0.188_a36"`: valid `CamJobConfig.sheet_group` values. */
  sheet_groups: string[];
  /** Every flat plate CAM can cut; `id` is also a valid `sheet_group`. */
  sheet_parts: SheetPartInfo[];
}

export interface SheetPartInfo {
  id: string;
  name: string;
  weldment: string;
  sheet_group: string;
  thickness_in: number;
  quantity: number;
}

export interface ChatMessage {
  role: "system" | "user" | "assistant";
  content: string;
}

export interface ChatResponse {
  reply: string;
  tool_calls: Json[];
  revision: number;
  model: string;
}

export type WsEventType = "state_updated" | "cam_updated" | "chat_tool_call";

export interface WsEvent {
  type: WsEventType | string;
  revision?: number;
  payload?: Json;
}

export type ExportFormat =
  | "zip"
  | "otsf"
  | "bom.csv"
  | "rfq.md"
  | "dxf"
  | "wraps.svg"
  | "stl"
  | "obj"
  | "step"
  | "oshcut.json"
  | "gcode"
  | "steve.py"
  | "steve.zip";

export const EMPTY_OVERRIDES: DesignOverrides = {
  cockpit_half_width: null,
  beltline_height: null,
  roll_cage_height: null,
  dash_height: null,
  custom_tubes: [],
  removed_tube_ids: [],
  flange_overrides: [],
};

/** Fill in anything a serde `#[serde(default)]` / skipped `Option` may have left out. */
export function normalizeConfig(cfg: FrameConfig): FrameConfig {
  const o = (cfg.overrides ?? {}) as Partial<DesignOverrides>;
  return {
    ...cfg,
    overrides: {
      ...EMPTY_OVERRIDES,
      ...o,
      cockpit_half_width: o.cockpit_half_width ?? null,
      beltline_height: o.beltline_height ?? null,
      roll_cage_height: o.roll_cage_height ?? null,
      dash_height: o.dash_height ?? null,
      custom_tubes: o.custom_tubes ?? [],
      removed_tube_ids: o.removed_tube_ids ?? [],
      flange_overrides: o.flange_overrides ?? [],
    },
  };
}
