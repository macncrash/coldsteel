//! Model Context Protocol server (JSON-RPC 2.0) over Streamable HTTP (`POST /mcp`) and
//! stdio (`coldsteel-server --stdio-mcp`).
//!
//! The same tool table drives three things: MCP `tools/list`, MCP `tools/call`, and the
//! OpenAI-style function definitions handed to the local LLM (`openai_tool_definitions`),
//! so external agents and the built-in intent chat act through the same tools. The one
//! difference is the cloud tool: the LLM chat is never offered `oshcut_review_optional`
//! and is refused if it calls it anyway ([`ToolCaller`]).

use std::collections::BTreeMap;

use coldsteel_core::cam::{CamJobConfig, CamProcess, ControllerDialect};
use coldsteel_core::{ConfigPatch, CustomTube, FlangeSpec, rfq};
use serde_json::{Map, Value, json};

use crate::oshcut;
use crate::state::{AppState, StateError, stations};

pub const SERVER_NAME: &str = "coldsteel";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Protocol revisions this server speaks, newest first.
pub const PROTOCOL_VERSIONS: [&str; 2] = ["2025-03-26", "2024-11-05"];

/// Largest JSON-RPC batch accepted in one message.
pub const MAX_BATCH: usize = 16;
/// The one tool that uploads the design to a third party.
pub const CLOUD_TOOL: &str = "oshcut_review_optional";
pub const LLM_CLOUD_REFUSAL: &str = "Third-party cloud upload to OSH Cut cannot be authorized by the LLM; use the explicit Cloud Review button in the UI";

/// Who is asking for a tool to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolCaller {
    /// An MCP client the user connected (`POST /mcp` or stdio).
    McpDirect,
    /// The built-in LLM chat loop. Its arguments are model output, so it cannot confirm
    /// anything on the user's behalf.
    LlmChat,
}

const FRAME_PARAMS: [&str; 11] = [
    "wheelbase_length",
    "wheelbase_width",
    "material",
    "include_roll_cage",
    "include_sidepods",
    "include_belly_pan",
    "cockpit_half_width",
    "beltline_height",
    "roll_cage_height",
    "dash_height",
    "name",
];

// ---------------------------------------------------------------------------------------
// Tool schemas
// ---------------------------------------------------------------------------------------

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
    })
}

fn flange_schema(which: &str) -> Value {
    json!({
        "type": "object",
        "description": format!("Optional bolt-on flange plate welded to the {which} of the tube."),
        "properties": {
            "name": {"type": "string"},
            "bolt": {"type": "string", "enum": ["1/4", "5/16", "3/8", "1/2"], "default": "5/16"},
            "light": {"type": "boolean", "description": "Use the light flange sheet instead of the structural one.", "default": false},
            "size_in": {"type": "number", "minimum": 2, "maximum": 8, "description": "Square plate size override, inches."},
        },
        "additionalProperties": false,
    })
}

/// Every MCP tool: `{ name, description, inputSchema }`.
pub fn tool_definitions() -> Vec<Value> {
    let no_args = json!({});
    vec![
        tool(
            "get_design_state",
            "Read the live frame design: FrameConfig, parametric stations and key dimensions (inches), DFM summary, custom tubes, suppressed tubes and undo/redo availability. Call this first.",
            no_args.clone(),
            &[],
        ),
        tool(
            "update_frame_parameters",
            "Change one or more parametric frame inputs. Only the fields you pass change. All lengths are inches. The frame, 3D scene and DFM report rebuild immediately.",
            json!({
                "wheelbase_length": {"type": "number", "minimum": 54, "maximum": 80, "description": "Rear axle to front axle, inches."},
                "wheelbase_width": {"type": "number", "minimum": 40, "maximum": 64, "description": "Track width, wheel center to center, inches."},
                "material": {"type": "string", "enum": ["4130", "1020_dom", "a513", "6061_t6"]},
                "include_roll_cage": {"type": "boolean"},
                "include_sidepods": {"type": "boolean"},
                "include_belly_pan": {"type": "boolean"},
                "cockpit_half_width": {"type": "number", "minimum": 8, "maximum": 14, "description": "Centerline to cockpit rail centerline, inches (default 10)."},
                "beltline_height": {"type": "number", "minimum": 9, "maximum": 15, "description": "Upper rail centerline height, inches (default 11.5)."},
                "roll_cage_height": {"type": "number", "minimum": 32, "maximum": 44, "description": "Main hoop crown centerline height, inches (default 37.5). Must be at least 16 above beltline_height."},
                "dash_height": {"type": "number", "minimum": 15, "maximum": 24, "description": "Dash hoop crown centerline height, inches (default 18.5). Must be at least 4 above beltline_height."},
                "name": {"type": "string", "description": "Design name used on exports."},
            }),
            &[],
        ),
        tool(
            "add_custom_tube",
            "Add a custom tube (or replace the custom tube with the same id). Two points make a straight tube; each interior point becomes a CNC rotary-draw bend. Coordinates are inches: +X forward from the rear axle, +Y driver's left, +Z up.",
            json!({
                "id": {"type": "string", "pattern": "^[A-Za-z0-9_-]+$", "description": "Unique id, e.g. \"rear_wing_stay_l\"."},
                "name": {"type": "string"},
                "points": {
                    "type": "array", "minItems": 2, "maxItems": 12,
                    "description": "Centerline points [[x,y,z], ...] in inches.",
                    "items": {"type": "array", "minItems": 3, "maxItems": 3, "items": {"type": "number"}},
                },
                "tier": {"type": "string", "enum": ["Primary", "Secondary"], "description": "Primary = 1.25 in OD structural, Secondary = 1.0 in OD bracing.", "default": "Secondary"},
                "weldment": {"type": "string", "description": "\"Main Chassis\", \"Removable Roll Cage\" or a new weldment name.", "default": "Custom Accessory"},
                "flange_start": flange_schema("first point"),
                "flange_end": flange_schema("last point"),
            }),
            &["id", "points"],
        ),
        tool(
            "remove_tube",
            "Delete a custom tube, or suppress a stock tube / bent run by id (ids come from list_tubes_and_flanges).",
            json!({"tube_id": {"type": "string"}}),
            &["tube_id"],
        ),
        tool(
            "restore_tube",
            "Un-suppress a stock tube that remove_tube suppressed.",
            json!({"tube_id": {"type": "string"}}),
            &["tube_id"],
        ),
        tool(
            "list_tubes_and_flanges",
            "List every tube part (id, name, weldment, category, OD, wall, length, bend count), flange plate and cover, optionally filtered.",
            json!({
                "weldment": {"type": "string", "description": "Only this weldment (case-insensitive), e.g. \"Main Chassis\"."},
                "category": {"type": "string", "description": "Only this category: primary, secondary, roll_cage, sidepod, mount, flange or cover."},
            }),
            &[],
        ),
        tool(
            "run_dfm_check",
            "Run the local open DFM analysis: issues (bend, cope, clearance, intersection checks), weights, weldment summaries and YBC/LRA CNC bend schedules.",
            no_args.clone(),
            &[],
        ),
        tool(
            "run_cam_gcode",
            "Nest the flange / cover plates on a sheet and post camlib-verified G-code for a local plasma, laser or 3-axis mill. Omitted values use sensible defaults for the process. Output is an UNVERIFIED MACHINE PREVIEW; relay the safety warning to the user.",
            json!({
                "process": {"type": "string", "enum": ["laser", "plasma", "mill"], "default": "laser"},
                "controller": {"type": "string", "enum": ["grbl_laser", "grbl_mill", "linux_cnc_qt_plasma_c", "linux_cnc_mill", "haas_ngc", "centroid_plasma", "centroid_mill"], "description": "Must match the process. Defaults to grbl_laser / linux_cnc_qt_plasma_c / linux_cnc_mill."},
                "sheet_width_in": {"type": "number", "exclusiveMinimum": 0, "default": 48},
                "sheet_height_in": {"type": "number", "exclusiveMinimum": 0, "default": 48},
                "kerf_mm": {"type": "number", "exclusiveMinimum": 0, "description": "Kerf width (plasma / laser) or end mill diameter (mill), mm."},
                "part_spacing_mm": {"type": "number", "minimum": 0},
                "edge_margin_mm": {"type": "number", "minimum": 0},
                "feed_mm_min": {"type": "number", "exclusiveMinimum": 0},
                "sheet_group": {"type": "string", "description": "\"all\", a sheet group from get_design_state (e.g. \"0.188_a36\"), or one plate id.", "default": "all"},
                "cut_through_spoilboard": {"type": "boolean", "description": "Mill mode only: false (default) leaves a +0.15 mm protective skin above Z0; true cuts all the way to Z0 spoilboard.", "default": false},
                "accept_unchecked_machine": {"type": "boolean", "description": "Release a preview program without a machine crash model (the safety banner is written into the G-code header).", "default": true},
            }),
            &[],
        ),
        tool(
            "get_rfq_summary",
            "Vendor-neutral bill of materials and the multi-vendor RFQ sheet (Markdown) any tube / sheet shop can quote.",
            no_args.clone(),
            &[],
        ),
        tool(
            "export_stevecad_project",
            "Generate parametric STEVEcad (stevecad.studio) B-rep Python code + ASME/ANSI D engineering drawing scripts (multi-component Design files or single-file Part script) for analytic STEP, PDF/DXF drawings, and CalculiX FEA.",
            json!({
                "mode": {"type": "string", "enum": ["design", "part"], "default": "design", "description": "\"design\" returns multi-component files (params.py, frame_data.py, tube_builder.py, components/*.py, main.py); \"part\" returns one self-contained Python file."}
            }),
            &[],
        ),
        tool("undo_change", "Step one change back in design history.", no_args.clone(), &[]),
        tool("redo_change", "Step one change forward in design history.", no_args.clone(), &[]),
        tool("reset_design", "Reset to the baseline Sloth-Kart 64x50 in 4130 frame (undoable).", no_args, &[]),
        tool(
            "oshcut_review_optional",
            "OPTIONAL, opt-in cloud check: uploads the design to OSH Cut's hosted Tube Designer MCP (https://app.oshcut.com/api/mcp) for their DFM review. Only call when the user explicitly asks for an OSH Cut review; everything else in ColdSteel is local.",
            json!({
                "confirm_cloud_upload": {"type": "boolean", "description": "Must be true: confirms the user asked to send this design to OSH Cut."},
            }),
            &["confirm_cloud_upload"],
        ),
    ]
}

/// The MCP tools as OpenAI `tools` entries (`{ type: "function", function: {...} }`),
/// derived from [`tool_definitions`] so the local LLM uses the MCP tools, minus the cloud
/// upload tool: a model must not be the one to decide that a design leaves the machine.
pub fn openai_tool_definitions() -> Vec<Value> {
    tool_definitions()
        .into_iter()
        .filter(|t| t["name"] != CLOUD_TOOL)
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t["name"],
                    "description": t["description"],
                    "parameters": t["inputSchema"],
                },
            })
        })
        .collect()
}

pub fn tool_names() -> Vec<String> {
    tool_definitions().iter().filter_map(|t| t["name"].as_str().map(String::from)).collect()
}

// ---------------------------------------------------------------------------------------
// Tool execution
// ---------------------------------------------------------------------------------------

/// What a tool call produced.
#[derive(Clone, Debug)]
pub struct ToolOutcome {
    pub ok: bool,
    /// One line for chat pills and logs.
    pub summary: String,
    /// Structured result (or `{ "error": ... }`).
    pub data: Value,
}

impl ToolOutcome {
    fn ok(summary: impl Into<String>, data: Value) -> Self {
        Self { ok: true, summary: summary.into(), data }
    }
    fn err(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        Self { ok: false, data: json!({"error": msg}), summary: msg }
    }
}

type ToolResult = Result<ToolOutcome, String>;

fn state_err(e: StateError) -> String {
    e.to_string()
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing required string argument {key:?}"))
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Compact DFM headline shared by the mutating tools.
fn dfm_brief(state: &AppState) -> Value {
    let s = state.read();
    let d = &s.dfm;
    json!({
        "ok": d.ok,
        "errors": d.counts.error,
        "warnings": d.counts.warning,
        "total_weight_lb": r3(d.total_weight_lb),
        "tube_count": d.tube_count,
        "flange_count": d.flange_count,
        "cover_count": d.cover_count,
    })
}

fn after_mutation(state: &AppState, what: String) -> ToolOutcome {
    let brief = dfm_brief(state);
    let (revision, warnings) = {
        let s = state.read();
        (s.revision, s.design.warnings.clone())
    };
    let summary = format!(
        "{what} (rev {revision}; {} lb, DFM {} errors / {} warnings)",
        brief["total_weight_lb"], brief["errors"], brief["warnings"]
    );
    ToolOutcome::ok(summary, json!({"applied": what, "revision": revision, "dfm": brief, "build_warnings": warnings}))
}

fn get_design_state(state: &AppState) -> ToolOutcome {
    let s = state.read();
    let d = &s.dfm;
    let data = json!({
        "revision": s.revision,
        "design_name": s.design.name,
        "units": "inches; +X forward from the rear axle, +Y driver's left, +Z up",
        "config": s.config,
        "stations_in": stations(&s.config),
        "key_dimensions_in": s.design.key_dimensions_in,
        "material": {
            "key": s.design.material.key,
            "label": s.design.material.label,
            "primary_tube": format!("{} x {} in", s.design.material.primary_od_in, s.design.material.primary_wall_in),
            "secondary_tube": format!("{} x {} in", s.design.material.secondary_od_in, s.design.material.secondary_wall_in),
        },
        "dfm": {
            "ok": d.ok,
            "counts": d.counts,
            "total_weight_lb": r3(d.total_weight_lb),
            "total_stock_length_in": r3(d.total_stock_length_in),
            "tube_count": d.tube_count,
            "bent_run_count": d.bent_run_count,
            "flange_count": d.flange_count,
            "cover_count": d.cover_count,
            "bounds_in": d.bounds_in,
        },
        "custom_tubes": s.config.overrides.custom_tubes,
        "removed_tube_ids": s.config.overrides.removed_tube_ids,
        "weldments": s.design.weldment_names(),
        "sheet_groups": s.sheet_groups(),
        "cam": s.cam_result.as_ref().map(|c| json!({
            "released": c.released, "process": c.process, "controller": c.controller, "lines": c.lines,
        })),
        "can_undo": !s.undo_stack.is_empty(),
        "can_redo": !s.redo_stack.is_empty(),
        "build_warnings": s.design.warnings,
    });
    ToolOutcome::ok(
        format!(
            "{}: WB {} x {} in, {}, {} lb, DFM {} errors / {} warnings",
            s.design.name,
            s.config.wheelbase_length,
            s.config.wheelbase_width,
            s.config.material,
            r3(d.total_weight_lb),
            d.counts.error,
            d.counts.warning
        ),
        data,
    )
}

async fn update_frame_parameters(state: &AppState, args: &Value) -> ToolResult {
    let obj = args.as_object().ok_or("arguments must be an object")?;
    let mut picked = Map::new();
    for (k, v) in obj {
        if !FRAME_PARAMS.contains(&k.as_str()) {
            return Err(format!("unknown parameter {k:?}; valid parameters: {}", FRAME_PARAMS.join(", ")));
        }
        if !v.is_null() {
            picked.insert(k.clone(), v.clone());
        }
    }
    if picked.is_empty() {
        return Err(format!("pass at least one parameter: {}", FRAME_PARAMS.join(", ")));
    }
    let what = picked.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
    let patch: ConfigPatch = serde_json::from_value(Value::Object(picked)).map_err(|e| format!("bad parameter value: {e}"))?;
    state.patch_config(&patch).await.map_err(state_err)?;
    Ok(after_mutation(state, format!("set {what}")))
}

/// Local models often send `true` (or `{}`) for "yes, a default flange".
fn lenient_flange(v: Option<&Value>) -> Result<Option<FlangeSpec>, String> {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(None),
        Some(Value::Bool(true)) => Ok(Some(FlangeSpec::default())),
        Some(other) => serde_json::from_value(other.clone()).map(Some).map_err(|e| format!("bad flange spec: {e}")),
    }
}

async fn add_custom_tube(state: &AppState, args: &Value) -> ToolResult {
    let mut obj = args.as_object().cloned().ok_or("arguments must be an object")?;
    let flange_start = lenient_flange(obj.remove("flange_start").as_ref())?;
    let flange_end = lenient_flange(obj.remove("flange_end").as_ref())?;
    for key in ["name", "tier", "weldment"] {
        if obj.get(key).is_some_and(Value::is_null) {
            obj.remove(key);
        }
    }
    let mut tube: CustomTube =
        serde_json::from_value(Value::Object(obj)).map_err(|e| format!("bad custom tube: {e}"))?;
    tube.flange_start = flange_start;
    tube.flange_end = flange_end;
    if tube.name.trim().is_empty() {
        tube.name = tube.id.replace(['_', '-'], " ");
    }
    let what = format!(
        "added {} tube {:?} ({} points, {} bends) to {:?}",
        tube.tier.as_str(),
        tube.id,
        tube.points.len(),
        tube.points.len().saturating_sub(2),
        tube.weldment
    );
    let patch = ConfigPatch { add_custom_tubes: vec![tube], ..Default::default() };
    state.patch_config(&patch).await.map_err(state_err)?;
    Ok(after_mutation(state, what))
}

async fn remove_tube(state: &AppState, args: &Value) -> ToolResult {
    let id = str_arg(args, "tube_id")?.to_string();
    let custom = {
        let s = state.read();
        let custom = s.config.overrides.custom_tubes.iter().any(|t| t.id == id);
        let stock = s.design.tubes.contains_key(&id) || s.design.bent_runs.iter().any(|r| r.id == id);
        if s.config.overrides.removed_tube_ids.contains(&id) {
            return Err(format!("tube {id:?} is already removed"));
        }
        if !custom && !stock {
            return Err(format!("no tube with id {id:?}; call list_tubes_and_flanges for valid ids"));
        }
        custom
    };
    let patch = ConfigPatch { remove_tube_ids: vec![id.clone()], ..Default::default() };
    state.patch_config(&patch).await.map_err(state_err)?;
    let verb = if custom { "deleted custom tube" } else { "suppressed stock tube" };
    Ok(after_mutation(state, format!("{verb} {id:?}")))
}

async fn restore_tube(state: &AppState, args: &Value) -> ToolResult {
    let id = str_arg(args, "tube_id")?.to_string();
    {
        let s = state.read();
        let removed = &s.config.overrides.removed_tube_ids;
        if !removed.contains(&id) {
            return Err(format!("tube {id:?} is not suppressed; suppressed tubes: {removed:?}"));
        }
    }
    let patch = ConfigPatch { restore_tube_ids: vec![id.clone()], ..Default::default() };
    state.patch_config(&patch).await.map_err(state_err)?;
    Ok(after_mutation(state, format!("restored tube {id:?}")))
}

fn list_tubes_and_flanges(state: &AppState, args: &Value) -> ToolOutcome {
    let filter = |key: &str| {
        args.get(key).and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty())
    };
    let weldment = filter("weldment");
    let category = filter("category");
    let keep = |w: &str, c: &str| {
        weldment.as_deref().is_none_or(|f| w.eq_ignore_ascii_case(f))
            && category.as_deref().is_none_or(|f| c.eq_ignore_ascii_case(f))
    };

    let s = state.read();
    let lengths: BTreeMap<&str, (f64, usize)> =
        s.scene.centerlines.iter().map(|c| (c.id.as_str(), (c.length_in, c.bend_count))).collect();
    let tubes: Vec<Value> = s
        .design
        .fab_runs()
        .iter()
        .filter(|r| keep(&r.weldment, &r.category))
        .map(|r| {
            let (length, bends) = lengths.get(r.id.as_str()).copied().unwrap_or_else(|| {
                let len = r.points.windows(2).map(|w| coldsteel_core::geometry::vdist(w[0], w[1])).sum();
                (len, r.bend_count())
            });
            json!({
                "id": r.id,
                "name": r.name,
                "weldment": r.weldment,
                "category": r.category,
                "tier": r.tier.as_str(),
                "od_in": r.od_in,
                "wall_in": r.wall_in,
                "length_in": r3(length),
                "bend_count": bends,
                "segment_tube_ids": r.tube_ids,
                "is_custom": r.is_custom,
            })
        })
        .collect();
    let flanges: Vec<Value> = s
        .design
        .flange_instances()
        .iter()
        .filter(|f| keep(&f.weldment, "flange"))
        .map(|f| {
            json!({
                "id": f.id,
                "name": f.name,
                "weldment": f.weldment,
                "joint_id": f.joint_id,
                "tube_id": f.tube_id,
                "plate_id": f.plate_id,
                "bolt": f.bolt,
                "size_in": f.size_in,
                "thickness_in": f.thickness_in,
                "sheet_group": f.sheet_group,
            })
        })
        .collect();
    let covers: Vec<Value> = s
        .design
        .covers
        .values()
        .filter(|c| keep(&c.weldment, "cover"))
        .map(|c| {
            json!({
                "id": c.id, "name": c.name, "weldment": c.weldment,
                "thickness_in": c.thickness_in, "sheet_group": c.sheet_group,
            })
        })
        .collect();
    ToolOutcome::ok(
        format!("{} tube parts, {} flanges, {} covers", tubes.len(), flanges.len(), covers.len()),
        json!({
            "tubes": tubes,
            "flanges": flanges,
            "covers": covers,
            "removed_tube_ids": s.config.overrides.removed_tube_ids,
            "weldments": s.design.weldment_names(),
        }),
    )
}

fn run_dfm_check(state: &AppState) -> ToolOutcome {
    let dfm = state.read().dfm.clone();
    let schedules: Vec<Value> = dfm
        .bend_schedules
        .iter()
        .map(|b| {
            json!({
                "part_id": b.part_id,
                "name": b.name,
                "weldment": b.weldment,
                "od_in": b.od_in,
                "wall_in": b.wall_in,
                "clr_in": b.clr_in,
                "part_count": b.part_count,
                "developed_length_in": b.developed_length_in,
                "final_straight_in": b.final_straight_in,
                "ybc_rows": b.rows,
            })
        })
        .collect();
    const MAX_ISSUES: usize = 80;
    let data = json!({
        "ok": dfm.ok,
        "counts": dfm.counts,
        "total_weight_lb": r3(dfm.total_weight_lb),
        "total_stock_length_in": r3(dfm.total_stock_length_in),
        "tube_count": dfm.tube_count,
        "bent_run_count": dfm.bent_run_count,
        "flange_count": dfm.flange_count,
        "cover_count": dfm.cover_count,
        "unique_bom_lines": dfm.unique_bom_lines,
        "bounds_in": dfm.bounds_in,
        "min_tire_clearance_in": dfm.min_tire_clearance_in,
        "copes": dfm.copes,
        "weldments": dfm.weldments,
        "issues": dfm.issues.iter().take(MAX_ISSUES).collect::<Vec<_>>(),
        "issues_omitted": dfm.issues.len().saturating_sub(MAX_ISSUES),
        "bend_schedules": schedules,
    });
    ToolOutcome::ok(
        format!(
            "DFM {}: {} errors, {} warnings, {} info; {} lb",
            if dfm.ok { "OK" } else { "FAILED" },
            dfm.counts.error,
            dfm.counts.warning,
            dfm.counts.info,
            r3(dfm.total_weight_lb)
        ),
        data,
    )
}

/// Build a CAM config from loose tool arguments: the process picks the preset, then any
/// supplied field overrides it.
pub fn cam_config_from_args(args: &Value) -> Result<CamJobConfig, String> {
    let obj = args.as_object().cloned().unwrap_or_default();
    let parse = |key: &str| obj.get(key).filter(|v| !v.is_null()).cloned();
    let process: CamProcess = match parse("process") {
        Some(v) => serde_json::from_value(v).map_err(|_| "process must be laser, plasma or mill".to_string())?,
        None => CamProcess::Laser,
    };
    let controller: ControllerDialect = match parse("controller") {
        Some(v) => serde_json::from_value(v).map_err(|_| {
            "controller must be one of grbl_laser, grbl_mill, linux_cnc_qt_plasma_c, linux_cnc_mill, haas_ngc, centroid_plasma, centroid_mill".to_string()
        })?,
        None => ControllerDialect::default_for(process),
    };
    let mut cfg = serde_json::to_value(CamJobConfig::preset(process, controller)).map_err(|e| e.to_string())?;
    let base = cfg.as_object_mut().ok_or("internal: CAM preset is not an object")?;
    // Every thermal controller here is fixed-height: the pierce height is the cut height.
    // A caller that moves only cut_height_mm means both.
    let follow_cut_height = process != CamProcess::Mill && parse("pierce_height_mm").is_none();
    for (k, v) in obj {
        if v.is_null() || k == "process" || k == "controller" {
            continue;
        }
        if !base.contains_key(&k) {
            return Err(format!("unknown CAM argument {k:?}"));
        }
        if k == "cut_height_mm" && follow_cut_height && base.contains_key("pierce_height_mm") {
            base.insert("pierce_height_mm".into(), v.clone());
        }
        base.insert(k, v);
    }
    serde_json::from_value(cfg).map_err(|e| format!("bad CAM argument: {e}"))
}

async fn run_cam_gcode(state: &AppState, args: &Value) -> ToolResult {
    let cfg = cam_config_from_args(args)?;
    let result = state.run_cam(cfg).await.map_err(state_err)?;
    let preview: Vec<&str> = result.gcode.as_deref().map(|g| g.lines().take(30).collect()).unwrap_or_default();
    let data = json!({
        "released": result.released,
        "process": result.process,
        "controller": result.controller,
        "program_lines": result.lines,
        "verified_motions": result.motions,
        "sheet_mm": [result.sheet_width_mm, result.sheet_height_mm],
        "nest_utilization": result.nest_utilization,
        "min_part_distance_mm": result.min_part_distance_mm,
        "placed_part_count": result.placed_parts.len(),
        "unplaced_parts": result.unplaced_parts,
        "findings": result.findings,
        "notes": result.notes,
        "safety_warning": result.safety_warning,
        "gcode_preview": preview.join("\n"),
        "download": "GET /api/export/gcode (also included in /api/export/zip)",
    });
    let summary = if result.released {
        format!(
            "camlib released {} lines ({} verified motions), {} parts nested at {:.0}% utilization. UNVERIFIED MACHINE PREVIEW.",
            result.lines,
            result.motions,
            result.placed_parts.len(),
            if result.nest_utilization <= 1.0 { result.nest_utilization * 100.0 } else { result.nest_utilization }
        )
    } else {
        "camlib did NOT release a program; see findings and notes".to_string()
    };
    // A withheld program is a successful, honest answer to "run CAM", not a tool failure.
    Ok(ToolOutcome::ok(summary, data))
}

fn get_rfq_summary(state: &AppState) -> ToolOutcome {
    let (design, dfm, has_gcode) = {
        let s = state.read();
        (s.design.clone(), s.dfm.clone(), s.cam_result.as_ref().is_some_and(|c| c.gcode.is_some()))
    };
    const MAX_MD: usize = 9000;
    let md = rfq::export_rfq_markdown(&design, &dfm);
    let truncated = md.len() > MAX_MD;
    let mut cut = MAX_MD.min(md.len());
    while !md.is_char_boundary(cut) {
        cut -= 1;
    }
    let bom: Vec<Value> = dfm
        .bom_lines
        .iter()
        .map(|b| {
            json!({
                "line": b.line, "part_id": b.part_id, "category": b.category, "weldment": b.weldment,
                "description": b.description, "material": b.material, "qty": b.qty,
                "unit_length_in": b.unit_length_in, "bends": b.bends, "weight_lb": b.weight_lb,
            })
        })
        .collect();
    let data = json!({
        "design_name": design.name,
        "tube_material": design.material.tube_material_spec(),
        "sheet_material": design.material.sheet_material_spec(),
        "total_weight_lb": r3(dfm.total_weight_lb),
        "total_stock_length_in": r3(dfm.total_stock_length_in),
        "bom_lines": bom,
        "rfq_markdown": &md[..cut],
        "rfq_markdown_truncated": truncated,
        "open_package_files": rfq::bundle_file_names(&design, has_gcode),
        "exports": "GET /api/export/{zip|otsf|bom.csv|rfq.md|dxf|wraps.svg|stl|obj|step|oshcut.json|gcode|steve.py|steve.zip}",
        "note": "Open formats only; send the same package to any number of tube / sheet shops. No vendor account is required.",
    });
    ToolOutcome::ok(
        format!("{} BOM lines, {} lb, {:.1} ft of tube stock", dfm.bom_lines.len(), r3(dfm.total_weight_lb), dfm.total_stock_length_in / 12.0),
        data,
    )
}

fn export_stevecad_project_tool(state: &AppState, args: &Value) -> ToolOutcome {
    let mode = args.get("mode").and_then(Value::as_str).unwrap_or("design");
    let (design, dfm) = {
        let s = state.read();
        (s.design.clone(), s.dfm.clone())
    };
    if mode == "part" {
        let code = coldsteel_core::steve::export_steve_single_file(&design, &dfm);
        let bytes = code.len();
        return ToolOutcome::ok(
            format!("generated single-file STEVEcad part + drawing ({bytes} bytes)"),
            json!({
                "mode": "part",
                "design_name": format!("{} (STEVEcad)", design.name),
                "filename": "main.py",
                "code": code,
                "export_url": "/api/export/steve.py",
            }),
        );
    }
    let proj = coldsteel_core::steve::export_steve_project(&design, &dfm);
    let file_count = proj.files.len();
    ToolOutcome::ok(
        format!("generated STEVEcad Design project ({file_count} files + ANSI D drawings)"),
        json!({
            "mode": "design",
            "design_name": proj.design_name,
            "files": proj.files,
            "export_url": "/api/export/steve.zip",
        }),
    )
}

async fn oshcut_review(state: &AppState, caller: ToolCaller, args: &Value) -> ToolResult {
    // Checked before the arguments: whatever the model put in `confirm_cloud_upload`, it
    // is the model's claim, not the user's click.
    if caller == ToolCaller::LlmChat {
        return Err(LLM_CLOUD_REFUSAL.into());
    }
    if args.get("confirm_cloud_upload").and_then(Value::as_bool) != Some(true) {
        return Err(
            "oshcut_review_optional uploads the design to a third-party cloud service. It only runs with confirm_cloud_upload=true, after the user has explicitly asked for an OSH Cut review."
                .into(),
        );
    }
    let design = state.read().design.clone();
    let doc = rfq::export_oshcut_json(&design);
    let review = oshcut::OshCutClient::from_env(state.http.clone()).review_design(&doc).await.map_err(|e| e.to_string())?;
    let ok = review.get("ok").and_then(Value::as_bool);
    Ok(ToolOutcome::ok(
        match ok {
            Some(true) => "OSH Cut review passed".to_string(),
            Some(false) => "OSH Cut review reported errors".to_string(),
            None => "OSH Cut review returned".to_string(),
        },
        review,
    ))
}

/// Run one tool against the live design. Mutations broadcast `state_updated` /
/// `cam_updated` over the WebSocket as a side effect. Never panics on bad arguments:
/// failures come back as `ok == false` with a message the caller (or model) can act on.
pub async fn execute_tool(state: &AppState, caller: ToolCaller, name: &str, args: &Value) -> ToolOutcome {
    let empty = json!({});
    let args = if args.is_null() { &empty } else { args };
    let result: ToolResult = match name {
        "get_design_state" => Ok(get_design_state(state)),
        "update_frame_parameters" => update_frame_parameters(state, args).await,
        "add_custom_tube" => add_custom_tube(state, args).await,
        "remove_tube" => remove_tube(state, args).await,
        "restore_tube" => restore_tube(state, args).await,
        "list_tubes_and_flanges" => Ok(list_tubes_and_flanges(state, args)),
        "run_dfm_check" => Ok(run_dfm_check(state)),
        "run_cam_gcode" => run_cam_gcode(state, args).await,
        "get_rfq_summary" => Ok(get_rfq_summary(state)),
        "export_stevecad_project" => Ok(export_stevecad_project_tool(state, args)),
        "undo_change" => state.undo().await.map(|_| after_mutation(state, "undid the last change".into())).map_err(state_err),
        "redo_change" => state.redo().await.map(|_| after_mutation(state, "redid the change".into())).map_err(state_err),
        "reset_design" => state
            .reset()
            .await
            .map(|_| after_mutation(state, "reset to the baseline Sloth-Kart 64x50 4130 frame".into()))
            .map_err(state_err),
        CLOUD_TOOL => oshcut_review(state, caller, args).await,
        other => Err(format!("unknown tool {other:?}; available tools: {}", tool_names().join(", "))),
    };
    result.unwrap_or_else(ToolOutcome::err)
}

// ---------------------------------------------------------------------------------------
// JSON-RPC 2.0
// ---------------------------------------------------------------------------------------

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

async fn handle_one(state: &AppState, msg: &Value) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(rpc_error(&Value::Null, -32600, "invalid request: expected a JSON-RPC object"));
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // A response to a request we never sent, or garbage.
        return id.map(|id| rpc_error(&id, -32600, "invalid request: missing method"));
    };
    // Notifications never get a response.
    let id = id?;
    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    Some(match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = PROTOCOL_VERSIONS.iter().find(|v| **v == requested).copied().unwrap_or(PROTOCOL_VERSIONS[0]);
            rpc_result(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
                    "instructions": "ColdSteel is a local parametric tube-frame CAD/CAM studio. Units are inches: +X forward from the rear axle, +Y driver's left, +Z up. Call get_design_state first; every mutating tool updates the live 3D viewport. G-code from run_cam_gcode is an unverified machine preview: always relay its safety warning.",
                }),
            )
        }
        "ping" => rpc_result(&id, json!({})),
        "tools/list" => rpc_result(&id, json!({"tools": tool_definitions()})),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(rpc_error(&id, -32602, "tools/call needs params.name"));
            };
            if !tool_names().iter().any(|n| n == name) {
                return Some(rpc_error(&id, -32602, format!("unknown tool: {name}")));
            }
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            let out = execute_tool(state, ToolCaller::McpDirect, name, &args).await;
            let text = serde_json::to_string_pretty(&out.data).unwrap_or_else(|_| out.summary.clone());
            rpc_result(
                &id,
                json!({
                    "content": [{"type": "text", "text": format!("{}\n\n{text}", out.summary)}],
                    "structuredContent": out.data,
                    "isError": !out.ok,
                }),
            )
        }
        other => rpc_error(&id, -32601, format!("method not found: {other}")),
    })
}

/// Handle one JSON-RPC message or batch. `None` means "no response" (notifications).
pub async fn handle_message(state: &AppState, msg: &Value) -> Option<Value> {
    match msg {
        Value::Array(batch) if batch.is_empty() => Some(rpc_error(&Value::Null, -32600, "invalid request: empty batch")),
        Value::Array(batch) if batch.len() > MAX_BATCH => Some(rpc_error(
            &Value::Null,
            -32600,
            format!("invalid request: a batch may hold at most {MAX_BATCH} messages (got {})", batch.len()),
        )),
        Value::Array(batch) => {
            let mut out = Vec::new();
            for m in batch {
                if let Some(r) = handle_one(state, m).await {
                    out.push(r);
                }
            }
            (!out.is_empty()).then_some(Value::Array(out))
        }
        other => handle_one(state, other).await,
    }
}

/// Handle one raw JSON-RPC payload (an HTTP body or a stdio line).
pub async fn handle_raw(state: &AppState, raw: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(raw) {
        Ok(msg) => handle_message(state, &msg).await,
        Err(e) => Some(rpc_error(&Value::Null, -32700, format!("parse error: {e}"))),
    }
}

/// Stdio transport: newline-delimited JSON-RPC on stdin, responses on stdout. Nothing but
/// protocol messages is ever written to stdout (logs go to stderr).
///
/// When `attach` names a running ColdSteel server, every message is forwarded to its
/// `/mcp` endpoint, so a stdio client (Claude Desktop, Cursor, ...) edits the same live
/// design the browser shows. Otherwise the design lives in this process.
pub async fn run_stdio(state: AppState, attach: Option<String>) -> anyhow::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let response = match &attach {
            Some(url) => forward(&state, url, line).await,
            None => handle_raw(&state, line).await,
        };
        if let Some(resp) = response {
            let mut text = serde_json::to_string(&resp)?;
            text.push('\n');
            stdout.write_all(text.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

/// Forward one stdio message to a running server's `/mcp`. If the server has gone away the
/// request fails loudly rather than silently switching to a second, private design.
async fn forward(state: &AppState, url: &str, line: &str) -> Option<Value> {
    // Requests carry an id and must be answered; notifications must not be.
    let request_id = serde_json::from_str::<Value>(line).ok().and_then(|m| m.get("id").cloned());
    let fail = |why: String| request_id.as_ref().map(|id| rpc_error(id, -32603, why));
    let sent = state
        .http
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(line.to_string())
        .send()
        .await;
    let resp = match sent {
        Ok(resp) => resp,
        Err(e) => return fail(format!("the ColdSteel server at {url} is unreachable ({e}); restart it or this MCP process")),
    };
    if resp.status() == reqwest::StatusCode::ACCEPTED {
        return None;
    }
    match resp.text().await {
        Ok(body) if body.trim().is_empty() => None,
        Ok(body) => serde_json::from_str(&body).ok().or_else(|| {
            fail(format!("the ColdSteel server returned a non-JSON response: {}", body.chars().take(200).collect::<String>()))
        }),
        Err(e) => fail(format!("reading the ColdSteel server response failed: {e}")),
    }
}
