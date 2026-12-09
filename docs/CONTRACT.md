# ColdSteel Architecture & Interface Contract

This document is the shared Single Source of Truth across `coldsteel-core`, `coldsteel-server`, and `web/`.

## 1. Mission & Attribution
**ColdSteel** is a local-first, vendor-neutral parametric tube-frame CAD/CAM studio forked from **Sloth-Kart** (`https://github.com/slothworks-studio/sloth-kart`, by Sloth `<sloth@slothworks.studio>`) and powered by **camlib** (`https://github.com/stevecad/camlib`, MIT license).
- Local LLM intent engine: OpenAI-compatible server at `http://127.0.0.1:8200` by default (configurable via `COLDSTEEL_LLM_URL` or `--llm-url`).
- Zero vendor lock-in: primary output is an open, multi-vendor fabrication & RFQ package (Open Tube & Sheet Frame JSON, CSV/Markdown BOM, YBC/LRA CNC bend schedules, 2D DXF flat patterns & cope wrap templates, 3D STL/OBJ/STEP CAD, and local-shop `camlib` verified G-code for plasma/laser/mill). Optional OSH Cut adapter (`https://app.oshcut.com/api/mcp`) is purely opt-in.

## 2. Coordinate System
- **Units in design model**: Inches (`in`), Z-up (matching Sloth-Kart & OSH Cut conventions):
  - `+X`: Forward (`X = 0` rear axle centerline; `X = wheelbase_length` front axle centerline)
  - `+Y`: Driver's Left (`Y = 0` chassis centerline)
  - `+Z`: Up (`Z = 0` bottom outer surface of lower main chassis rails)
- **Units in `camlib` CAM engine**: Millimeters (`mm`, `1 in = 25.4 mm`). All conversions are explicit and exact.
- **Units in Three.js viewport**: Inches directly (with Z-up rotated cleanly or camera up = Z so coordinates match engineering readouts 1:1).

## 3. Core Rust Public API (`coldsteel-core`)

### `config.rs`
```rust
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FrameConfig {
    pub name: String,
    pub wheelbase_length: f64,        // 54.0 ..= 80.0 (default 64.0)
    pub wheelbase_width: f64,         // 40.0 ..= 64.0 (default 50.0)
    pub material: String,             // "4130", "1020_dom", "a513", "6061_t6"
    pub include_roll_cage: bool,      // default true
    pub include_sidepods: bool,       // default true
    pub include_belly_pan: bool,      // default false
    #[serde(default)]
    pub overrides: DesignOverrides,   // custom user/AI mutations
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DesignOverrides {
    pub cockpit_half_width: Option<f64>,   // default 10.0" (range 8.0..=14.0)
    pub beltline_height: Option<f64>,      // default 11.5" (range 9.0..=15.0)
    pub roll_cage_height: Option<f64>,     // default 37.5" (range 32.0..=44.0)
    pub dash_height: Option<f64>,          // default 18.5" (range 15.0..=24.0)
    pub custom_tubes: Vec<CustomTube>,     // arbitrary user/AI added tubes
    pub removed_tube_ids: Vec<String>,     // tubes suppressed by user/AI
    pub flange_overrides: Vec<FlangeOverride>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CustomTube {
    pub id: String,
    pub name: String,
    pub points: Vec<[f64; 3]>,        // >= 2 points; interior vertices become rotary bends
    pub tier: TubeTier,               // Primary or Secondary
    pub weldment: String,             // e.g., "Main Chassis", "Removable Roll Cage", "Custom Accessory"
    pub flange_start: Option<FlangeSpec>,
    pub flange_end: Option<FlangeSpec>,
}
```

### `frame.rs` & `geometry.rs`
- `build_frame(cfg: &FrameConfig) -> anyhow::Result<FrameDesign>`
- `compile_scene(design: &FrameDesign) -> SceneCapture`:
  - `SceneCapture` is serializable to JSON and transferred to the Three.js WebGPU frontend:
    - `meshes: Vec<RenderMesh>` where each `RenderMesh` has:
      - `id: String`, `name: String`, `kind: "tube" | "flange" | "cover" | "tire_ghost"`
      - `weldment: String`, `category: String` (`"primary"`, `"secondary"`, `"roll_cage"`, `"sidepod"`, `"mount"`, `"flange"`, `"cover"`, `"tire"`)
      - `color_hex: String`
      - `positions: Vec<f32>` (flat `[x,y,z, ...]`), `normals: Vec<f32>`, `indices: Vec<u32>`
      - `metadata: serde_json::Value` (OD, wall, material, cut length, bend count, weight_lb, bolt pattern, etc.)
    - `centerlines: Vec<CenterlineRun>` (exact 3D polylines including sampled bend arcs for wireframe/measurement/inspection)
    - `bounds_min: [f64; 3]`, `bounds_max: [f64; 3]`
    - `tire_ghosts: Vec<TireGhost>` (4 reference dirt tires `19" OD x 9" W`)

### `dfm.rs`
- `analyze_dfm(design: &FrameDesign) -> DfmReport`:
  - `ok: bool`, `counts: { error, warning, info }`
  - `total_weight_lb: f64`, `total_stock_length_in: f64`
  - `tube_count`, `bent_run_count`, `flange_count`, `cover_count`, `unique_bom_lines`
  - `bounds_in: { min, max, size }`
  - `weldments: Vec<WeldmentSummary>`
  - `bend_schedules: Vec<BendSchedule>` (YBC/LRA CNC bender tables: Feed L, Rotation B, Bend Angle C, CLR, straight lengths)
  - `issues: Vec<DfmIssue>` (checks: bend CLR vs min straight, bend tangent overlap, acute cope angle > 60° from square / AWS D1.1, tab-and-slot eligibility <= 28.5°, tire swing clearance, min tube length, duplicate/zero-length tubes, tube-to-tube intersection checks)

### `rfq.rs`
- Vendor-neutral Open Fabrication Package:
  - `export_otsf_json(design, dfm) -> String` (Open Tube & Sheet Frame JSON v1.0)
  - `export_bom_csv(design, dfm) -> String`
  - `export_rfq_markdown(design, dfm) -> String` (bid-ready RFQ sheet with material specs, tolerances, bend schedule, cut list, hardware list)
  - `export_flanges_dxf(design) -> String` (ASCII DXF R12/R2000 flat patterns with `OUTER`, `HOLES`, `TEXT` layers)
  - `export_cope_wraps_svg(design) -> String` (1:1 printable tube-notching wrap templates for manual/rotary shop fab)
  - `export_stl_ascii(scene) -> String` & `export_obj(scene) -> String`
  - `export_step_ap214(design, scene) -> String` (ISO 10303-21 STEP AP214 file readable by FreeCAD/Fusion/SolidWorks/Onshape)
  - `export_oshcut_json(design) -> serde_json::Value` (optional OSH Cut Tube Designer shorthand JSON)
  - `export_rfq_bundle_zip(design, dfm, scene, cam_opt) -> anyhow::Result<Vec<u8>>` (complete multi-vendor `.zip` package)

### `cam.rs` (Native `camlib` Integration)
- `CamJobConfig`:
  - `process: CamProcess` — JSON `"plasma"`, `"laser"`, `"mill"` (serde snake_case; the Rust variant names `Plasma`, ... are accepted as input aliases)
  - `controller: ControllerDialect` — JSON `"grbl_laser"`, `"grbl_mill"`, `"linux_cnc_qt_plasma_c"`, `"linux_cnc_mill"`, `"haas_ngc"`, `"centroid_plasma"`, `"centroid_mill"` (variant names accepted as aliases)
  - `sheet_width_in: f64` (default 48.0), `sheet_height_in: f64` (default 48.0)
  - `kerf_mm: f64` (e.g., 1.5 plasma, 0.25 laser, or tool_diameter_mm 6.35 mill)
  - `part_spacing_mm: f64` (default 6.0), `edge_margin_mm: f64` (default 12.0)
  - `feed_mm_min: f64`, `pierce_delay_s: f64`, `cut_height_mm: f64`, `pierce_height_mm: f64`
    - Thermal (laser / plasma) controllers are all fixed-height: presets use `pierce_delay_s: 0.0` and `pierce_height_mm == cut_height_mm`, and a thermal job with a non-zero delay or a different pierce height is an error (HTTP 400), not a silently unposted setting. QtPlasmaC / Centroid own pierce height and delay in their material tables.
  - `#[serde(default)] cut_through_spoilboard: bool` (default `false`): mill only. `false` leaves a +0.15 mm protective skin above Z0 (Z0 = sheet underside / table); `true` cuts through to Z0 into a spoilboard. Clients that omit the field get `false`.
  - `sheet_group: String` (`"all"`, a sheet group of the live design such as `"0.188_a36"` — listed in `/api/state` `sheet_groups` — or a plate id from `sheet_parts`)
  - `accept_unchecked_machine: bool` (default true for local preview with explicit safety banner in G-code header matching `camlib`'s safety contract!)
- `run_cam_job(design: &FrameDesign, cfg: &CamJobConfig) -> anyhow::Result<CamJobResult>`:
  - Converts all selected flanges & covers to exact `camlib::planar::PlanarRegion` (in mm, with bolt holes & center slots).
  - Runs `camlib::nesting::nest(...)` for sheet parts, verifying exact clearances via `camlib::nesting::check`.
  - Runs `camlib::thermal::ThermalCut` (plasma/laser) OR `camlib::holes` + `camlib::contour` (3-axis mill) through `camlib::post_job::run` (full decode-and-replay verification!).
  - Returns `CamJobResult`:
    - `released: bool`, `gcode: Option<String>`, `lines: usize`, `motions: u64`
    - `safety_warning: String` (mandatory `camlib` safety warning)
    - `nest_utilization: f64`, `placed_parts: Vec<PlacedPart2d>`, `unplaced_parts: Vec<String>`, `min_part_distance_mm: Option<f64>`
    - `placed_parts[]`: `{ plate_id, name, copy_index, x_mm, y_mm, rotation_deg, outer_mm: [[x,y]], holes_mm: [[cx,cy,radius]] }`
    - `toolpath_segments: Vec<ToolpathSeg>` (`from_mm: [f64;3]`, `to_mm: [f64;3]`, `kind: "rapid" | "cut" | "lead" | "pierce" | "plunge"`, sheet coordinates in mm)
    - `ok: bool`, `process`, `controller`, `notes: Vec<String>`
    - `findings: serde_json::Value`, `sheet_width_mm: f64`, `sheet_height_mm: f64`

## 4. Server REST + WebSocket + MCP API (`coldsteel-server`, default `127.0.0.1:3847`)

### Request guard (every `/api/*`, `/mcp` and `/ws` request)
The server has no authentication; it refuses requests a foreign web page could cause a browser to send.
- **Host**: must be `localhost`, `127.0.0.1` or `[::1]` (any port), else `403`. Not checked under `--allow-lan`.
- **Origin**: when present, must be a loopback http(s) origin, else `403`. Under `--allow-lan` an origin whose authority equals the request `Host` is also accepted. Non-browser clients send no `Origin`.
- **Sec-Fetch-Site**: `cross-site` is `403` on every method; `same-site` is `403` on `POST`. `same-origin`, `none` and an absent header pass.
- **Content-Type**: every `POST` must be `application/json` (parameters such as `; charset=utf-8` allowed), else `415`. An empty body is read as `{}`. The studio sends `{}` to `/api/undo`, `/api/redo`, `/api/reset`.
- **CORS**: preflights are granted to the same set of origins; allowed request headers are `Content-Type`, `Accept`, `X-ColdSteel-Confirm`, `Mcp-Session-Id`, `Mcp-Protocol-Version`.
- **Limits**: request bodies are capped at 2 MiB (`413`); an MCP JSON-RPC batch at 16 messages (`-32600`).
- **Bind**: a non-loopback `--host` is refused unless `--allow-lan` is passed.
- **Concurrency**: `set_config` / `patch_config` / `undo` / `redo` / `reset` are `async`. The frame rebuild (`build_frame` + scene + DFM) runs on `spawn_blocking` with no state lock held; edits are serialized by an async mutation lock and the `RwLock` write guard is taken only to commit the result and bump `revision`.

### REST Endpoints
- `GET  /api/health` -> `{ status, version, llm_url, camlib_enabled }`
- `GET  /api/state` -> `{ revision, config, scene, dfm, cam_result, can_undo, can_redo, materials, sheet_groups, sheet_parts, design_name, stations_in }` (`materials` is `MaterialPreset[]`; `sheet_parts[]` is `{ id, name, weldment, sheet_group, thickness_in, quantity }`)
- `POST /api/config` (body: `FrameConfig`) -> updates config, recompiles, broadcasts WS `state_updated`, returns full state
- `POST /api/patch` (body: partial JSON patch / parameter change) -> merges, recompiles, broadcasts
- `POST /api/undo` & `POST /api/redo` -> restores history snapshot, broadcasts
- `POST /api/reset` -> resets to default Sloth-Kart 64x50 4130 frame, broadcasts
- `POST /api/cam/run` (body: `CamJobConfig`) -> runs `camlib` nest + toolpath + verified G-code, broadcasts `cam_updated`, returns `CamJobResult`
- `GET  /api/export/:format` where `:format` is `zip` | `otsf` | `bom.csv` | `rfq.md` | `dxf` | `wraps.svg` | `stl` | `obj` | `step` | `oshcut.json` | `gcode`
- `GET  /api/llm/models[?llm_url=]` -> proxies `GET {llm_url}/v1/models`
- `POST /api/chat` (body: `{ model, messages, llm_url? }`) -> runs local LLM tool-calling loop against ColdSteel's MCP tools, mutates live state + broadcasts WS updates, returns `{ reply, tool_calls: [{ name, arguments, ok, summary }], revision, model }`
  - `llm_url` (query or body) may only name: the configured `--llm-url` host and port; a loopback host (`127.0.0.1`, `localhost`, `[::1]`, any port); or a host listed with `--allow-llm-host <HOST[:PORT]>` / `COLDSTEEL_ALLOW_LLM_HOSTS` (comma-separated). Otherwise `403`. Link-local / metadata (`169.254.0.0/16`, `fe80::/10`), `0.0.0.0` and `::` are always `403`, allowlisted or not, and a domain is re-checked after DNS. Malformed URLs, credentials, queries and fragments are `400`. The HTTP client never follows redirects (a 3xx is `502`).
  - Only structured OpenAI `message.tool_calls` are executed. There is no parser for tool calls written in assistant text (`<tool_call>` tags, fenced or bare JSON); such text is returned as the reply.
  - The model's tool list is the MCP list **without** `oshcut_review_optional`, and that tool is refused when the caller is the chat loop (`ToolCaller::LlmChat`), with `ok: false` and "Third-party cloud upload to OSH Cut cannot be authorized by the LLM; use the explicit Cloud Review button in the UI".
  - Deadlines: 120 s for the whole request (all completions and tool calls), 45 s per completion. On expiry: `504` if no tool ran, otherwise a normal response whose `reply` says it stopped and whose `tool_calls` list what was applied.
  - A tool result over 12,000 bytes is sent to the model as valid JSON `{ ok, summary, truncated: true, original_bytes, preview, note }` (`preview` is the leading text of the result), never as a cut-off JSON string.
- `POST /api/oshcut/confirm-token` (header `X-ColdSteel-Confirm: 1`, else `403`) -> `{ confirm_token, expires_in_s: 60, single_use: true }`. Mints a random one-shot token held in `AppState`. The studio requests it from the click handler of a cloud button.
- `POST /api/oshcut/review` (body: `{ confirm_token }`) -> optional live DFM check against `https://app.oshcut.com/api/mcp`
- `POST /api/oshcut/publish` (body: `{ confirm_token, update_id? }`) -> optional save to OSH Cut Tube Designer (`editorUrl`)
  - Both validate and consume `confirm_token` before anything else: missing, unknown, already used or older than 60 s is `403` and nothing is sent.
- `GET  /ws` -> WebSocket broadcasting `{ type: "state_updated" | "cam_updated" | "chat_tool_call", revision, payload }`. The handshake passes the request guard before the upgrade: a non-loopback `Origin` or `Sec-Fetch-Site: cross-site` is `403` and no frame is sent.

### MCP Endpoint (`POST /mcp` Streamable HTTP JSON-RPC 2.0 + `--stdio-mcp` flag)
Tools exposed:
1. `get_design_state` — returns current `FrameConfig`, key dimensions, DFM summary, custom tubes
2. `update_frame_parameters` — updates `wheelbase_length`, `wheelbase_width`, `material`, `include_roll_cage`, `include_sidepods`, `include_belly_pan`, `cockpit_half_width`, `beltline_height`, `roll_cage_height`, `dash_height`, `name`
3. `add_custom_tube` — adds a custom straight or CNC-bent tube with optional start/end flanges
4. `remove_tube` — removes a custom tube or suppresses a stock tube by id
5. `restore_tube` — un-suppresses a removed stock tube
6. `list_tubes_and_flanges` — lists tube IDs, names, weldments, lengths, bend counts, and flanges
7. `run_dfm_check` — runs local open DFM analysis & returns all issues, weights, YBC bend schedules
8. `run_cam_gcode` — runs native `camlib` sheet nesting + plasma/laser/mill toolpaths & verified G-code
9. `get_rfq_summary` — returns vendor-neutral BOM & multi-vendor RFQ markdown summary
10. `undo_change` / `redo_change` — steps backward/forward in design history
11. `reset_design` — resets to baseline Sloth-Kart 64×50 4130 configuration
12. `oshcut_review_optional` — optional cloud DFM verification via OSH Cut MCP (opt-in only; requires `confirm_cloud_upload: true`). Available to direct MCP callers (`ToolCaller::McpDirect`) only; the built-in LLM chat is refused.

`undo_change` and `redo_change` are separate tools, so `tools/list` returns 13 names (the chat model is given 12). `run_cam_gcode` on a laser / plasma job sets `pierce_height_mm` to `cut_height_mm` when only `cut_height_mm` is passed. Errors from REST endpoints are `{ "error": "..." }` with status 400 / 403 / 409 / 413 / 415 / 422 / 502 / 504.
