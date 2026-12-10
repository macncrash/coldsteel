//! Integration tests: a real server on an ephemeral port, driven over HTTP.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::mcp::ToolCaller;
use crate::state::{AppState, UNDO_LIMIT, stations};
use crate::{build_router, llm, mcp, oshcut};

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

struct App {
    base: String,
    state: AppState,
    http: reqwest::Client,
}

impl App {
    async fn start() -> Self {
        Self::start_with_llm("http://127.0.0.1:9").await
    }

    async fn start_with_llm(llm_url: &str) -> Self {
        Self::start_with_state(AppState::new(llm_url)).await
    }

    async fn start_with_state(state: AppState) -> Self {
        let base = serve(build_router(state.clone(), None)).await;
        Self { base, state, http: reqwest::Client::new() }
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.http.get(format!("{}{path}", self.base)).send().await.unwrap()
    }

    async fn post(&self, path: &str, body: Value) -> reqwest::Response {
        self.http.post(format!("{}{path}", self.base)).json(&body).send().await.unwrap()
    }

    async fn post_json(&self, path: &str, body: Value) -> Value {
        let resp = self.post(path, body).await;
        let status = resp.status();
        let text = resp.text().await.unwrap();
        assert!(status.is_success(), "POST {path} -> {status}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    /// A POST with explicit headers and a raw body (no automatic content type).
    async fn post_raw(&self, path: &str, headers: &[(&str, &str)], body: &str) -> reqwest::Response {
        let mut req = self.http.post(format!("{}{path}", self.base)).body(body.to_string());
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req.send().await.unwrap()
    }

    /// What the studio does on a cloud-button click: mint a one-shot confirmation token.
    async fn confirm_token(&self) -> String {
        let resp = self.post_raw("/api/oshcut/confirm-token", &[JSON, ("x-coldsteel-confirm", "1")], "{}").await;
        assert_eq!(resp.status(), 200);
        resp.json::<Value>().await.unwrap()["confirm_token"].as_str().unwrap().to_string()
    }

    async fn state_json(&self) -> Value {
        self.get("/api/state").await.json().await.unwrap()
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        self.post_json("/mcp", json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params})).await
    }

    /// `tools/call`, returning `(isError, structuredContent)`.
    async fn tool(&self, name: &str, arguments: Value) -> (bool, Value) {
        let resp = self.rpc("tools/call", json!({"name": name, "arguments": arguments})).await;
        let result = &resp["result"];
        assert!(result.is_object(), "tools/call {name} returned no result: {resp}");
        assert!(result["content"][0]["text"].is_string());
        (result["isError"].as_bool().unwrap(), result["structuredContent"].clone())
    }
}

const JSON: (&str, &str) = ("content-type", "application/json");

// Fixed-height thermal controllers: no pierce dwell, and the pierce height is the cut height.
const LASER_JOB: &str = r#"{"process":"laser","controller":"grbl_laser","sheet_width_in":48,"sheet_height_in":48,
    "kerf_mm":0.25,"part_spacing_mm":6,"edge_margin_mm":12,"feed_mm_min":1500,"pierce_delay_s":0,
    "cut_height_mm":1.0,"pierce_height_mm":1.0,"sheet_group":"all","accept_unchecked_machine":true}"#;

fn laser_job() -> Value {
    serde_json::from_str(LASER_JOB).unwrap()
}

// ------------------------------------------------------------------------------- REST

#[tokio::test]
async fn health_and_state_match_the_frontend_contract() {
    let app = App::start().await;
    let h: Value = app.get("/api/health").await.json().await.unwrap();
    assert_eq!(h["status"], "ok");
    assert_eq!(h["version"], "0.1.0");
    assert_eq!(h["llm_url"], "http://127.0.0.1:9");
    assert_eq!(h["camlib_enabled"], true);

    let s = app.state_json().await;
    assert_eq!(s["revision"], 1);
    assert_eq!(s["config"]["wheelbase_length"], 64.0);
    assert_eq!(s["config"]["wheelbase_width"], 50.0);
    assert_eq!(s["config"]["material"], "4130");
    for key in ["cockpit_half_width", "custom_tubes", "removed_tube_ids", "flange_overrides"] {
        assert!(s["config"]["overrides"].get(key).is_some(), "overrides.{key}");
    }
    assert!(s["cam_result"].is_null());
    assert_eq!(s["can_undo"], false);
    assert_eq!(s["can_redo"], false);

    // Scene: what web/src/api/types.ts RenderMesh / SceneCapture read.
    let mesh = &s["scene"]["meshes"][0];
    for key in ["id", "name", "kind", "weldment", "category", "color_hex", "positions", "normals", "indices", "metadata"] {
        assert!(mesh.get(key).is_some(), "mesh.{key}");
    }
    assert!(s["scene"]["bounds_min"].is_array() && s["scene"]["bounds_max"].is_array());
    assert!(s["scene"]["centerlines"].is_array() && s["scene"]["tire_ghosts"].as_array().unwrap().len() == 4);

    // DFM: what DfmBomPanel reads.
    let dfm = &s["dfm"];
    for key in ["ok", "total_weight_lb", "total_stock_length_in", "tube_count", "bent_run_count", "flange_count", "cover_count", "unique_bom_lines", "weldments", "bend_schedules", "issues"] {
        assert!(dfm.get(key).is_some(), "dfm.{key}");
    }
    assert!(dfm["counts"]["error"].is_u64() && dfm["counts"]["warning"].is_u64() && dfm["counts"]["info"].is_u64());
    assert_eq!(dfm["bounds_in"]["size"].as_array().unwrap().len(), 3);

    // Real options for the material and sheet-group pickers.
    let keys: Vec<&str> = s["materials"].as_array().unwrap().iter().map(|m| m["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["4130", "1020_dom", "a513", "6061_t6"]);
    assert!(s["materials"][0]["label"].is_string());
    let groups: Vec<&str> = s["sheet_groups"].as_array().unwrap().iter().map(|g| g.as_str().unwrap()).collect();
    assert!(!groups.is_empty() && groups.iter().all(|g| g.ends_with("_a36")), "{groups:?}");
    let part = &s["sheet_parts"][0];
    assert!(part["id"].is_string() && part["name"].is_string() && groups.contains(&part["sheet_group"].as_str().unwrap()));
}

#[tokio::test]
async fn config_patch_undo_redo_reset_and_validation() {
    let app = App::start().await;
    let mut rx = app.state.tx.subscribe();

    // Full config replace.
    let mut cfg = app.state_json().await["config"].clone();
    cfg["wheelbase_length"] = json!(70.0);
    let s = app.post_json("/api/config", cfg.clone()).await;
    assert_eq!(s["revision"], 2);
    assert_eq!(s["config"]["wheelbase_length"], 70.0);
    assert_eq!(s["can_undo"], true);
    assert_eq!(s["dfm"]["key_dimensions_in"]["wheelbase_length"], 70.0);

    // The same snapshot went out over the WebSocket channel.
    let ev = rx.recv().await.unwrap();
    assert_eq!(ev.kind, "state_updated");
    let frame: Value = serde_json::from_str(&ev.to_text()).unwrap();
    assert_eq!(frame["type"], "state_updated");
    assert_eq!(frame["revision"], 2);
    assert_eq!(frame["payload"]["config"]["wheelbase_length"], 70.0);
    assert!(frame["payload"]["scene"]["meshes"].is_array() && frame["payload"]["dfm"].is_object());

    // Re-posting an identical config is a no-op.
    let s = app.post_json("/api/config", cfg).await;
    assert_eq!(s["revision"], 2);

    // Partial patch.
    let s = app.post_json("/api/patch", json!({"material": "1020_dom", "roll_cage_height": 40.0, "include_belly_pan": true})).await;
    assert_eq!(s["revision"], 3);
    assert_eq!(s["config"]["material"], "1020_dom");
    assert_eq!(s["config"]["overrides"]["roll_cage_height"], 40.0);
    assert!(s["dfm"]["cover_count"].as_u64().unwrap() >= 1);

    // Invalid input is rejected with a readable error and changes nothing.
    for (path, body) in [
        ("/api/patch", json!({"wheelbase_length": 200})),
        ("/api/patch", json!({"material": "unobtanium"})),
        ("/api/config", json!({"wheelbase_width": 10})),
    ] {
        let resp = app.post(path, body).await;
        assert_eq!(resp.status(), 400);
        let err: Value = resp.json().await.unwrap();
        assert!(err["error"].as_str().unwrap().contains("must be"), "{err}");
    }
    let resp = app.post_raw("/api/patch", &[JSON], "{not json").await;
    assert_eq!(resp.status(), 400);
    assert_eq!(app.state_json().await["revision"], 3);

    // Undo / redo walk the history.
    let s = app.post_json("/api/undo", json!({})).await;
    assert_eq!(s["config"]["material"], "4130");
    assert_eq!(s["config"]["wheelbase_length"], 70.0);
    assert_eq!(s["can_redo"], true);
    let s = app.post_json("/api/undo", json!({})).await;
    assert_eq!(s["config"]["wheelbase_length"], 64.0);
    assert_eq!(s["can_undo"], false);
    assert_eq!(app.post("/api/undo", json!({})).await.status(), 409);
    let s = app.post_json("/api/redo", json!({})).await;
    assert_eq!(s["config"]["wheelbase_length"], 70.0);
    let s = app.post_json("/api/redo", json!({})).await;
    assert_eq!(s["config"]["material"], "1020_dom");
    assert_eq!(app.post("/api/redo", json!({})).await.status(), 409);

    // Reset returns to the baseline and is itself undoable.
    let s = app.post_json("/api/reset", json!({})).await;
    assert_eq!(s["config"]["wheelbase_length"], 64.0);
    assert_eq!(s["config"]["material"], "4130");
    assert_eq!(s["config"]["overrides"]["roll_cage_height"], Value::Null);
    assert_eq!(s["can_undo"], true);

    assert_eq!(app.get("/api/nope").await.status(), 404);
}

#[tokio::test]
async fn undo_history_is_capped() {
    let state = AppState::new("http://127.0.0.1:9");
    for i in 0..(UNDO_LIMIT + 10) {
        let patch = serde_json::from_value(json!({"name": format!("rev {i}")})).unwrap();
        state.patch_config(&patch).await.unwrap();
    }
    assert_eq!(state.read().undo_stack.len(), UNDO_LIMIT);
    assert_eq!(state.revision(), 1 + (UNDO_LIMIT as u64 + 10));
}

#[tokio::test]
async fn stations_agree_with_the_generated_frame() {
    for (wb, mat) in [(64.0, "4130"), (76.0, "6061_t6")] {
        let state = AppState::new("http://127.0.0.1:9");
        state.patch_config(&serde_json::from_value(json!({"wheelbase_length": wb, "material": mat, "cockpit_half_width": 11.0})).unwrap()).await.unwrap();
        let s = state.read();
        let st = stations(&s.config);
        let kd = &s.design.key_dimensions_in;
        let od = s.design.material.primary_od_in;
        let close = |a: f64, b: f64| (a - b).abs() < 2e-3;
        assert!(close(kd["overall_frame_length"], st["x_nose"] - st["x_tail"] + od));
        assert!(close(kd["cockpit_length_fw_to_dash"], st["x_cockpit_f"] - st["x_firewall"]));
        assert!(close(kd["legroom_fw_to_nose"], st["x_nose"] - st["x_firewall"]));
        assert!(close(kd["motor_bay_length"], st["x_firewall"] - st["x_tail"]));
        assert!(close(kd["cockpit_half_width"], st["y_cockpit"]));
        assert!(close(kd["beltline_height"], st["z_mid"] + od / 2.0));
        assert!(close(kd["roll_cage_height"], st["z_cage_top"] + od / 2.0));
        assert!(close(st["z_low"], od / 2.0));
        assert_eq!(st["x_front_axle"], wb);
    }
}

// -------------------------------------------------------------------------------- CAM

#[tokio::test]
async fn cam_run_export_and_invalidation() {
    let app = App::start().await;
    let mut rx = app.state.tx.subscribe();

    // No G-code before a CAM run.
    let resp = app.get("/api/export/gcode").await;
    assert_eq!(resp.status(), 409);
    assert!(resp.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("CAM"));

    let cam = app.post_json("/api/cam/run", laser_job()).await;
    assert_eq!(cam["released"], true, "findings: {} notes: {}", cam["findings"], cam["notes"]);
    assert_eq!(cam["process"], "laser");
    assert_eq!(cam["controller"], "grbl_laser");
    assert!(cam["gcode"].as_str().unwrap().len() > 100);
    assert!(cam["lines"].as_u64().unwrap() > 10 && cam["motions"].as_u64().unwrap() > 10);
    assert!(cam["safety_warning"].as_str().unwrap().contains("camlib"));
    assert!((cam["sheet_width_mm"].as_f64().unwrap() - 1219.2).abs() < 1e-6);
    assert!((cam["sheet_height_mm"].as_f64().unwrap() - 1219.2).abs() < 1e-6);
    assert!(cam["nest_utilization"].as_f64().unwrap() > 0.0);

    // Field names web/src/cam/normalize.ts reads.
    let part = &cam["placed_parts"][0];
    assert!(part["plate_id"].is_string() && part["name"].is_string());
    assert!(part["outer_mm"].as_array().unwrap().len() >= 3 && part["outer_mm"][0].as_array().unwrap().len() == 2);
    assert_eq!(part["holes_mm"][0].as_array().unwrap().len(), 3, "holes are [cx, cy, radius]");
    let seg = &cam["toolpath_segments"][0];
    assert_eq!(seg["from_mm"].as_array().unwrap().len(), 3);
    assert_eq!(seg["to_mm"].as_array().unwrap().len(), 3);
    let kinds: std::collections::BTreeSet<&str> =
        cam["toolpath_segments"].as_array().unwrap().iter().map(|s| s["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains("cut") && kinds.contains("rapid"), "{kinds:?}");

    // Stored, broadcast and exportable.
    let ev = rx.recv().await.unwrap();
    assert_eq!(ev.kind, "cam_updated");
    let frame: Value = serde_json::from_str(&ev.to_text()).unwrap();
    assert_eq!(frame["revision"], 2);
    assert_eq!(frame["payload"]["released"], true);
    assert!(frame["payload"]["toolpath_segments"].is_array() && frame["payload"]["sheet_width_mm"].is_number());
    assert_eq!(app.state_json().await["cam_result"]["released"], true);

    let resp = app.get("/api/export/gcode").await;
    assert_eq!(resp.status(), 200);
    let disposition = resp.headers()["content-disposition"].to_str().unwrap().to_string();
    assert!(disposition.starts_with("attachment; filename=\"") && disposition.ends_with("_laser_nest.gcode\""), "{disposition}");
    assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/plain"));
    assert_eq!(resp.text().await.unwrap(), cam["gcode"].as_str().unwrap());

    // The bundle now carries the G-code and its safety readme.
    let zip = app.get("/api/export/zip").await.bytes().await.unwrap();
    let has = |needle: &str| zip.windows(needle.len()).any(|w| w == needle.as_bytes());
    assert!(has("gcode/flat_parts.nc") && has("gcode/GCODE_SAFETY_README.txt"));

    // Renaming the design does not touch the plates: the CAM result stays.
    let s = app.post_json("/api/patch", json!({"name": "Renamed Kart"})).await;
    assert_eq!(s["cam_result"]["released"], true);
    // Changing the plates (a belly pan adds a cover) invalidates it.
    let s = app.post_json("/api/patch", json!({"include_belly_pan": true})).await;
    assert!(s["cam_result"].is_null());
    assert_eq!(app.get("/api/export/gcode").await.status(), 409);
}

#[tokio::test]
async fn cam_accepts_every_sheet_group_and_rejects_bad_jobs() {
    let app = App::start().await;
    let s = app.state_json().await;

    // Each sheet group the server advertises, and a single plate id, is a valid job.
    let mut job = laser_job();
    for group in s["sheet_groups"].as_array().unwrap() {
        job["sheet_group"] = group.clone();
        let cam = app.post_json("/api/cam/run", job.clone()).await;
        assert!(!cam["placed_parts"].as_array().unwrap().is_empty(), "group {group}");
    }
    job["sheet_group"] = s["sheet_parts"][0]["id"].clone();
    let cam = app.post_json("/api/cam/run", job.clone()).await;
    assert_eq!(cam["placed_parts"][0]["plate_id"], s["sheet_parts"][0]["id"]);

    // The Rust variant names from docs/CONTRACT.md are accepted as aliases.
    let plasma = app
        .post_json("/api/cam/run", json!({"process": "Plasma", "controller": "LinuxCncQtPlasmaC", "kerf_mm": 1.5, "feed_mm_min": 2500, "pierce_delay_s": 0, "cut_height_mm": 1.5, "pierce_height_mm": 1.5}))
        .await;
    assert_eq!(plasma["process"], "plasma");
    assert_eq!(plasma["controller"], "linux_cnc_qt_plasma_c");

    for bad in [
        json!({"process": "laser", "controller": "haas_ngc"}),
        json!({"sheet_group": "0.188_flanges"}),
        json!({"sheet_width_in": -1}),
        json!({"process": "waterjet"}),
    ] {
        let resp = app.post("/api/cam/run", bad.clone()).await;
        assert_eq!(resp.status(), 400, "{bad}");
        assert!(resp.json::<Value>().await.unwrap()["error"].is_string());
    }
}

// ---------------------------------------------------------------------------- Exports

#[tokio::test]
async fn every_export_format_downloads_with_headers() {
    let app = App::start().await;
    app.post_json("/api/patch", json!({"name": "Test Kart", "include_belly_pan": true})).await;
    let cases: [(&str, &str, &str, &str); 10] = [
        ("zip", "application/zip", "test_kart_rfq.zip", "PK"),
        ("otsf", "application/json", "test_kart.otsf.json", "{"),
        ("bom.csv", "text/csv", "test_kart_bom.csv", ""),
        ("rfq.md", "text/markdown", "test_kart_rfq.md", "#"),
        ("dxf", "image/vnd.dxf", "test_kart_flat_patterns.dxf", ""),
        ("wraps.svg", "image/svg+xml", "test_kart_cope_wraps.svg", "<"),
        ("stl", "model/stl", "test_kart.stl", "solid"),
        ("obj", "model/obj", "test_kart.obj", ""),
        ("step", "model/step", "test_kart.step", "ISO-10303-21"),
        ("oshcut.json", "application/json", "test_kart_oshcut.json", "{"),
    ];
    for (format, content_type, filename, prefix) in cases {
        let resp = app.get(&format!("/api/export/{format}")).await;
        assert_eq!(resp.status(), 200, "{format}");
        assert!(resp.headers()["content-type"].to_str().unwrap().starts_with(content_type), "{format}");
        assert_eq!(resp.headers()["content-disposition"].to_str().unwrap(), format!("attachment; filename=\"{filename}\""));
        let body = resp.bytes().await.unwrap();
        assert!(body.len() > 100, "{format} is only {} bytes", body.len());
        assert!(body.starts_with(prefix.as_bytes()), "{format} does not start with {prefix:?}");
    }
    let otsf: Value = app.get("/api/export/otsf").await.json().await.unwrap();
    assert!(otsf.is_object());

    let resp = app.get("/api/export/pdf").await;
    assert_eq!(resp.status(), 404);
    assert!(resp.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("wraps.svg"));
}

// -------------------------------------------------------------------------------- MCP

#[tokio::test]
async fn mcp_initialize_and_tools_list() {
    let app = App::start().await;
    let init = app.rpc("initialize", json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}})).await;
    assert_eq!(init["jsonrpc"], "2.0");
    assert_eq!(init["id"], 7);
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(init["result"]["serverInfo"], json!({"name": "coldsteel", "version": "0.1.0"}));
    assert_eq!(init["result"]["capabilities"], json!({"tools": {}}));
    assert_eq!(app.rpc("initialize", json!({"protocolVersion": "2025-03-26"})).await["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(app.rpc("initialize", json!({"protocolVersion": "1999-01-01"})).await["result"]["protocolVersion"], "2025-03-26");

    // Notifications are accepted with no body.
    let resp = app.post("/mcp", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    assert_eq!(resp.status(), 202);
    assert!(resp.text().await.unwrap().is_empty());
    assert_eq!(app.rpc("ping", json!({})).await["result"], json!({}));

    let list = app.rpc("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "get_design_state", "update_frame_parameters", "add_custom_tube", "remove_tube", "restore_tube",
            "list_tubes_and_flanges", "run_dfm_check", "run_cam_gcode", "get_rfq_summary",
            "export_stevecad_project", "undo_change", "redo_change", "reset_design",
            "oshcut_review_optional",
        ]
    );
    for t in tools {
        assert!(t["description"].as_str().unwrap().len() > 20);
        let schema = &t["inputSchema"];
        assert_eq!(schema["type"], "object", "{}", t["name"]);
        let props = schema["properties"].as_object().unwrap();
        for req in schema["required"].as_array().unwrap() {
            assert!(props.contains_key(req.as_str().unwrap()), "{}: required {req} has no schema", t["name"]);
        }
        for (key, prop) in props {
            assert!(prop["type"].is_string(), "{}.{key} has no type", t["name"]);
        }
    }
    let update = tools.iter().find(|t| t["name"] == "update_frame_parameters").unwrap();
    assert_eq!(update["inputSchema"]["properties"].as_object().unwrap().len(), 11);
    let cam = tools.iter().find(|t| t["name"] == "run_cam_gcode").unwrap();
    assert_eq!(cam["inputSchema"]["properties"].as_object().unwrap().len(), 11);

    // The local LLM gets these tools minus the cloud upload, which a model may not trigger.
    let openai = mcp::openai_tool_definitions();
    let local_tools: Vec<&Value> = tools.iter().filter(|t| t["name"] != mcp::CLOUD_TOOL).collect();
    assert_eq!(openai.len(), tools.len() - 1);
    assert!(openai.iter().all(|o| o["function"]["name"] != mcp::CLOUD_TOOL));
    for (o, t) in openai.iter().zip(local_tools) {
        assert_eq!(o["type"], "function");
        assert_eq!(o["function"]["name"], t["name"]);
        assert_eq!(o["function"]["description"], t["description"]);
        assert_eq!(o["function"]["parameters"], t["inputSchema"]);
    }

    // Protocol errors.
    assert_eq!(app.rpc("no/such", json!({})).await["error"]["code"], -32601);
    assert_eq!(app.rpc("tools/call", json!({"name": "launch_rocket"})).await["error"]["code"], -32602);
    let parse: Value = app.post_raw("/mcp", &[JSON], "{oops").await.json().await.unwrap();
    assert_eq!(parse["error"]["code"], -32700);
    let batch = app.post_json("/mcp", json!([
        {"jsonrpc": "2.0", "id": 1, "method": "ping"},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
    ])).await;
    assert_eq!(batch.as_array().unwrap().len(), 2);
    // SRV-01: a batch is capped, and an oversized one runs nothing.
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    let full = app.post_json("/mcp", Value::Array(vec![ping.clone(); mcp::MAX_BATCH])).await;
    assert_eq!(full.as_array().unwrap().len(), mcp::MAX_BATCH);
    let reset = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "update_frame_parameters", "arguments": {"wheelbase_length": 70}}});
    let over = app.post_json("/mcp", Value::Array(vec![reset; mcp::MAX_BATCH + 1])).await;
    assert_eq!(over["error"]["code"], -32600);
    assert!(over["error"]["message"].as_str().unwrap().contains("at most 16"));
    assert_eq!(app.state.revision(), 1);
    assert_eq!(app.get("/mcp").await.status(), 405);

    // Pages on other origins cannot drive the tools; loopback pages (the studio) can.
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    let evil = app.http.post(format!("{}/mcp", app.base)).header("origin", "https://evil.example").json(&call).send().await.unwrap();
    assert_eq!(evil.status(), 403);
    let local = app.http.post(format!("{}/mcp", app.base)).header("origin", "http://localhost:5173").json(&call).send().await.unwrap();
    assert_eq!(local.status(), 200);
    assert_eq!(local.headers()["access-control-allow-origin"], "http://localhost:5173");
}

#[tokio::test]
async fn mcp_tools_mutate_the_live_design_and_broadcast() {
    let app = App::start().await;
    let mut rx = app.state.tx.subscribe();

    let (err, st) = app.tool("get_design_state", json!({})).await;
    assert!(!err);
    assert_eq!(st["config"]["wheelbase_length"], 64.0);
    assert_eq!(st["stations_in"]["x_cockpit_f"], 42.0);
    assert_eq!(st["stations_in"]["x_nose"], 70.0);
    assert!(st["dfm"]["total_weight_lb"].as_f64().unwrap() > 20.0);
    let base_tubes = st["dfm"]["tube_count"].as_u64().unwrap();

    // update_frame_parameters -> REST state and the WebSocket follow immediately.
    let (err, out) = app.tool("update_frame_parameters", json!({"wheelbase_length": 72, "material": "a513", "name": "MCP Kart"})).await;
    assert!(!err, "{out}");
    assert_eq!(out["revision"], 2);
    let ev = rx.recv().await.unwrap();
    assert_eq!((ev.kind, ev.revision), ("state_updated", 2));
    let s = app.state_json().await;
    assert_eq!(s["config"]["wheelbase_length"], 72.0);
    assert_eq!(s["config"]["material"], "a513");
    assert_eq!(s["config"]["name"], "MCP Kart");

    // Bad arguments come back as tool errors (isError), not protocol errors, and change nothing.
    for (name, args) in [
        ("update_frame_parameters", json!({"wheelbase_length": 500})),
        ("update_frame_parameters", json!({"wheelbase": 70})),
        ("update_frame_parameters", json!({})),
        ("add_custom_tube", json!({"id": "bad id!", "points": [[0, 0, 5], [10, 0, 5]]})),
        ("add_custom_tube", json!({"id": "short", "points": [[0, 0, 5]]})),
        ("remove_tube", json!({"tube_id": "no_such_tube"})),
        ("restore_tube", json!({"tube_id": "no_such_tube"})),
        ("remove_tube", json!({})),
        ("run_cam_gcode", json!({"process": "laser", "controller": "haas_ngc"})),
        ("oshcut_review_optional", json!({})),
    ] {
        let (err, out) = app.tool(name, args.clone()).await;
        assert!(err, "{name} {args} should fail: {out}");
        assert!(out["error"].is_string());
    }
    assert_eq!(app.state.revision(), 2);

    // add_custom_tube: a bent tube with a flange (tier alias + boolean flange shorthand).
    let (err, out) = app
        .tool("add_custom_tube", json!({
            "id": "wing_stay", "name": "Wing Stay", "tier": "secondary", "weldment": "Custom Accessory",
            "points": [[-8, 6, 12], [-8, 6, 24], [-2, 6, 30]], "flange_end": true,
        }))
        .await;
    assert!(!err, "{out}");
    let s = app.state_json().await;
    let tube = &s["config"]["overrides"]["custom_tubes"][0];
    assert_eq!(tube["id"], "wing_stay");
    assert_eq!(tube["tier"], "Secondary");
    assert_eq!(tube["flange_end"]["bolt"], "5/16");
    assert_eq!(s["dfm"]["tube_count"].as_u64().unwrap(), base_tubes + 1);
    assert!(s["scene"]["meshes"].as_array().unwrap().iter().any(|m| m["id"] == "wing_stay"));

    // list_tubes_and_flanges, with filters.
    let (_, all) = app.tool("list_tubes_and_flanges", json!({})).await;
    let tubes = all["tubes"].as_array().unwrap();
    assert_eq!(tubes.len() as u64, base_tubes + 1);
    let stay = tubes.iter().find(|t| t["id"] == "wing_stay").unwrap();
    assert_eq!(stay["bend_count"], 1);
    assert_eq!(stay["is_custom"], true);
    assert!(stay["length_in"].as_f64().unwrap() > 15.0);
    assert!(!all["flanges"].as_array().unwrap().is_empty());
    let (_, custom) = app.tool("list_tubes_and_flanges", json!({"weldment": "custom accessory"})).await;
    assert_eq!(custom["tubes"].as_array().unwrap().len(), 1);
    let (_, cage) = app.tool("list_tubes_and_flanges", json!({"category": "roll_cage"})).await;
    assert!(cage["tubes"].as_array().unwrap().iter().all(|t| t["category"] == "roll_cage"));
    assert!(cage["flanges"].as_array().unwrap().is_empty());

    // remove_tube: suppress a stock tube, restore it, delete the custom one.
    let stock = tubes.iter().find(|t| t["is_custom"] == false && t["bend_count"] == 0).unwrap()["id"].as_str().unwrap().to_string();
    let (err, out) = app.tool("remove_tube", json!({"tube_id": stock})).await;
    assert!(!err, "{out}");
    assert_eq!(app.state_json().await["config"]["overrides"]["removed_tube_ids"], json!([stock]));
    assert!(app.tool("remove_tube", json!({"tube_id": stock})).await.0, "removing twice is an error");
    let (err, _) = app.tool("restore_tube", json!({"tube_id": stock})).await;
    assert!(!err);
    let (err, _) = app.tool("remove_tube", json!({"tube_id": "wing_stay"})).await;
    assert!(!err);
    let s = app.state_json().await;
    assert_eq!(s["config"]["overrides"]["custom_tubes"], json!([]));
    assert_eq!(s["config"]["overrides"]["removed_tube_ids"], json!([]));

    // DFM + RFQ.
    let (err, dfm) = app.tool("run_dfm_check", json!({})).await;
    assert!(!err);
    assert!(dfm["counts"]["error"].is_u64() && dfm["issues"].is_array());
    assert!(dfm["bend_schedules"][0]["ybc_rows"].is_array());
    let (err, rfq) = app.tool("get_rfq_summary", json!({})).await;
    assert!(!err);
    assert!(rfq["rfq_markdown"].as_str().unwrap().contains("MCP Kart"));
    assert!(!rfq["bom_lines"].as_array().unwrap().is_empty());
    assert!(rfq["open_package_files"].as_array().unwrap().iter().any(|f| f == "frame.step"));

    // History tools.
    let before = app.state.revision();
    let (err, _) = app.tool("undo_change", json!({})).await;
    assert!(!err);
    assert_eq!(app.state_json().await["config"]["overrides"]["custom_tubes"][0]["id"], "wing_stay");
    let (err, _) = app.tool("redo_change", json!({})).await;
    assert!(!err);
    assert!(app.tool("redo_change", json!({})).await.0, "nothing left to redo");
    let (err, _) = app.tool("reset_design", json!({})).await;
    assert!(!err);
    let s = app.state_json().await;
    assert_eq!(s["config"]["wheelbase_length"], 64.0);
    assert_eq!(s["config"]["material"], "4130");
    assert_eq!(s["revision"].as_u64().unwrap(), before + 3);
}

#[tokio::test]
async fn mcp_run_cam_gcode_tool() {
    let app = App::start().await;
    let mut rx = app.state.tx.subscribe();
    let (err, out) = app.tool("run_cam_gcode", json!({"process": "plasma", "sheet_width_in": 48, "sheet_height_in": 96})).await;
    assert!(!err, "{out}");
    assert_eq!(out["released"], true, "{out}");
    assert_eq!(out["process"], "plasma");
    assert_eq!(out["controller"], "linux_cnc_qt_plasma_c");
    assert!((out["sheet_mm"][0].as_f64().unwrap() - 1219.2).abs() < 1e-6);
    assert!((out["sheet_mm"][1].as_f64().unwrap() - 2438.4).abs() < 1e-6);
    assert!(out["safety_warning"].as_str().unwrap().contains("UNVERIFIED"));
    assert!(!out["gcode_preview"].as_str().unwrap().is_empty());
    assert!(out.get("gcode").is_none(), "the full program stays out of the model's context");
    assert_eq!(rx.recv().await.unwrap().kind, "cam_updated");
    assert_eq!(app.state_json().await["cam_result"]["controller"], "linux_cnc_qt_plasma_c");
    assert!(app.get("/api/export/gcode").await.headers()["content-disposition"].to_str().unwrap().ends_with("_plasma_nest.nc\""));

    // Process presets and overrides.
    let mill = mcp::cam_config_from_args(&json!({"process": "mill", "feed_mm_min": 300})).unwrap();
    assert_eq!(serde_json::to_value(&mill).unwrap()["controller"], "linux_cnc_mill");
    assert_eq!(mill.kerf_mm, 6.35);
    assert_eq!(mill.feed_mm_min, 300.0);
    assert!(mcp::cam_config_from_args(&json!({"spindle": 1})).is_err());
    // Fixed-height thermal jobs: moving only the cut height moves the pierce height with it.
    let laser = mcp::cam_config_from_args(&json!({"process": "laser", "cut_height_mm": 2.5})).unwrap();
    assert_eq!((laser.cut_height_mm, laser.pierce_height_mm), (2.5, 2.5));
    let explicit = mcp::cam_config_from_args(&json!({"process": "plasma", "cut_height_mm": 2.0, "pierce_height_mm": 4.0})).unwrap();
    assert_eq!((explicit.cut_height_mm, explicit.pierce_height_mm), (2.0, 4.0));
    let mill = mcp::cam_config_from_args(&json!({"process": "mill", "cut_height_mm": 1.0})).unwrap();
    assert_ne!(mill.pierce_height_mm, 1.0);
}

// ---------------------------------------------------------------------------- LLM chat

/// A scripted OpenAI-compatible server: each call to `/v1/chat/completions` returns the
/// next message and records the request body.
async fn mock_llm(script: Vec<Value>) -> (String, Arc<std::sync::Mutex<Vec<Value>>>) {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let turn = Arc::new(AtomicUsize::new(0));
    let script = Arc::new(script);
    let seen = requests.clone();
    let router = Router::new()
        .route("/v1/models", get(|| async { Json(json!({"object": "list", "data": [{"id": "qwen-local"}, {"id": "llama-local"}]})) }))
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let (script, turn, seen) = (script.clone(), turn.clone(), seen.clone());
                async move {
                    seen.lock().unwrap().push(body);
                    let i = turn.fetch_add(1, Ordering::SeqCst).min(script.len() - 1);
                    Json(json!({"choices": [{"index": 0, "message": script[i], "finish_reason": "stop"}]}))
                }
            }),
        );
    (serve(router).await, requests)
}

#[tokio::test]
async fn chat_runs_native_tool_calls_against_the_design() {
    let (llm_url, requests) = mock_llm(vec![
        json!({"role": "assistant", "content": null, "tool_calls": [
            {"id": "call_a", "type": "function", "function": {"name": "update_frame_parameters", "arguments": "{\"wheelbase_width\": 56}"}},
            {"id": "call_b", "type": "function", "function": {"name": "remove_tube", "arguments": "{\"tube_id\": \"not_a_tube\"}"}},
        ]}),
        json!({"role": "assistant", "content": "<think>done</think>Widened the track to 56 in."}),
    ])
    .await;
    let app = App::start_with_llm(&format!("{llm_url}/")).await;
    let mut rx = app.state.tx.subscribe();

    // Model listing, default URL and per-request override.
    let models: Value = app.get("/api/llm/models").await.json().await.unwrap();
    assert_eq!(models["models"], json!(["qwen-local", "llama-local"]));
    assert_eq!(models["data"][0]["id"], "qwen-local");
    let models: Value = app.get(&format!("/api/llm/models?llm_url={llm_url}/v1")).await.json().await.unwrap();
    assert_eq!(models["llm_url"], llm_url);
    assert_eq!(app.get("/api/llm/models?llm_url=file:///etc/passwd").await.status(), 400);
    assert_eq!(app.get("/api/llm/models?llm_url=http://127.0.0.1:9").await.status(), 502);
    // The cloud tool is not offered to the model.
    assert!(mcp::openai_tool_definitions().iter().all(|t| t["function"]["name"] != "oshcut_review_optional"));

    let resp = app.post_json("/api/chat", json!({"model": "qwen-local", "messages": [{"role": "user", "content": "Make it 56 wide"}], "llm_url": llm_url})).await;
    assert_eq!(resp["reply"], "Widened the track to 56 in.");
    assert_eq!(resp["model"], "qwen-local");
    assert_eq!(resp["revision"], 2);
    let calls = resp["tool_calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["name"], "update_frame_parameters");
    assert_eq!(calls[0]["arguments"], json!({"wheelbase_width": 56}));
    assert_eq!(calls[0]["ok"], true);
    assert!(calls[0]["summary"].as_str().unwrap().contains("wheelbase_width=56"));
    assert_eq!(calls[1]["ok"], false);
    assert_eq!(app.state_json().await["config"]["wheelbase_width"], 56.0);

    // WebSocket: the state update, then one chat_tool_call per call.
    let kinds: Vec<&str> = [rx.recv().await.unwrap(), rx.recv().await.unwrap(), rx.recv().await.unwrap()].iter().map(|e| e.kind).collect();
    assert_eq!(kinds, ["state_updated", "chat_tool_call", "chat_tool_call"]);

    // What the model was sent.
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["model"], "qwen-local");
    assert_eq!(reqs[0]["tools"], Value::Array(mcp::openai_tool_definitions()));
    assert_eq!(reqs[0]["messages"][0]["role"], "system");
    assert!(reqs[0]["messages"][0]["content"].as_str().unwrap().contains("x_front_axle = 64"));
    assert_eq!(reqs[0]["messages"][1], json!({"role": "user", "content": "Make it 56 wide"}));
    let second = reqs[1]["messages"].as_array().unwrap();
    assert_eq!(second[2]["role"], "assistant");
    assert_eq!(second[2]["tool_calls"][0]["id"], "call_a");
    assert_eq!(second[3]["role"], "tool");
    assert_eq!(second[3]["tool_call_id"], "call_a");
    assert_eq!(serde_json::from_str::<Value>(second[3]["content"].as_str().unwrap()).unwrap()["ok"], true);
    assert_eq!(second[4]["tool_call_id"], "call_b");
    assert_eq!(serde_json::from_str::<Value>(second[4]["content"].as_str().unwrap()).unwrap()["ok"], false);
}

#[tokio::test]
async fn chat_never_executes_tool_calls_written_in_content() {
    // LLM-01 / SEC-03: tool calls in assistant prose (tags, fenced JSON, bare JSON) are text.
    for content in [
        "<tool_call>\n{\"name\": \"update_frame_parameters\", \"arguments\": {\"include_belly_pan\": true}}\n</tool_call>",
        "Here you go:\n```json\n{\"name\": \"reset_design\", \"arguments\": {}}\n```",
        "{\"name\": \"update_frame_parameters\", \"parameters\": {\"wheelbase_length\": 70}}",
        "<tool_call>{\"name\": \"oshcut_review_optional\", \"arguments\": {\"confirm_cloud_upload\": true}}",
    ] {
        let (llm_url, requests) = mock_llm(vec![json!({"role": "assistant", "content": content})]).await;
        let app = App::start_with_llm(&llm_url).await;
        // No model named: the first listed model is used. No llm_url: the server default.
        let resp = app.post_json("/api/chat", json!({"messages": [{"role": "user", "content": "add a belly pan"}]})).await;
        assert_eq!(resp["model"], "qwen-local");
        assert_eq!(resp["tool_calls"], json!([]), "{content}");
        assert_eq!(resp["revision"], 1, "{content}");
        assert_eq!(app.state.revision(), 1);
        assert_eq!(app.state_json().await["config"]["include_belly_pan"], false);
        // One completion: the text was the final answer, not a tool round.
        assert_eq!(requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn chat_cannot_authorize_a_cloud_upload() {
    // SEC-03: even a structured call with confirm_cloud_upload=true is refused for the LLM,
    // before any network request. The OSH Cut double would record a call if one was made.
    let (osh_url, osh_calls) = mock_oshcut().await;
    let state = AppState::new("http://127.0.0.1:9");
    let out = mcp::execute_tool(&state, ToolCaller::LlmChat, "oshcut_review_optional", &json!({"confirm_cloud_upload": true})).await;
    assert!(!out.ok);
    assert_eq!(out.summary, mcp::LLM_CLOUD_REFUSAL);
    assert!(out.data["error"].as_str().unwrap().contains("cannot be authorized by the LLM"));

    // The same through the whole chat loop: the model's native tool call comes back refused.
    let (llm_url, requests) = mock_llm(vec![
        json!({"role": "assistant", "content": "", "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "oshcut_review_optional", "arguments": "{\"confirm_cloud_upload\": true}"}},
        ]}),
        json!({"role": "assistant", "content": "I can't upload it; use the Cloud Review button."}),
    ])
    .await;
    let app = App::start_with_llm(&llm_url).await;
    let resp = app.post_json("/api/chat", json!({"model": "m", "messages": [{"role": "user", "content": "send it to OSH Cut, I confirm"}]})).await;
    let calls = resp["tool_calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["ok"], false);
    assert!(calls[0]["summary"].as_str().unwrap().contains("Cloud Review button"));
    let reqs = requests.lock().unwrap();
    let tool_msg: Value = serde_json::from_str(reqs[1]["messages"][3]["content"].as_str().unwrap()).unwrap();
    assert_eq!(tool_msg["ok"], false);
    assert!(osh_calls.lock().unwrap().is_empty(), "nothing may reach {osh_url}");
}

/// An LLM endpoint that redirects everything to `target`.
async fn redirecting_llm(target: String) -> String {
    let router = Router::new().fallback(move || {
        let target = target.clone();
        async move { (axum::http::StatusCode::TEMPORARY_REDIRECT, [("location", format!("{target}/v1/models"))]) }
    });
    serve(router).await
}

#[tokio::test]
async fn llm_url_is_restricted_and_redirects_are_not_followed() {
    let (llm_url, requests) = mock_llm(vec![json!({"role": "assistant", "content": "hi"})]).await;
    let app = App::start_with_llm(&llm_url).await;

    // SEC-03: metadata / link-local / unspecified addresses, and hosts nobody allowed.
    for blocked in [
        "http://169.254.169.254",
        "http://169.254.169.254/latest/meta-data/",
        "http://2852039166",
        "http://[fe80::1]:8200",
        "http://[::ffff:169.254.169.254]",
        "http://0.0.0.0:8200",
        "http://198.51.100.10:8200",
        "https://evil.example",
        "http://127.0.0.1.evil.example",
    ] {
        let resp = app.get(&format!("/api/llm/models?llm_url={blocked}")).await;
        assert_eq!(resp.status(), 403, "{blocked}");
        assert!(resp.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("llm_url"));
        let chat = app.post("/api/chat", json!({"model": "m", "messages": [{"role": "user", "content": "hi"}], "llm_url": blocked})).await;
        assert_eq!(chat.status(), 403, "chat {blocked}");
    }
    assert_eq!(app.get("/api/llm/models?llm_url=http://user:pw@127.0.0.1:9").await.status(), 400);
    assert!(requests.lock().unwrap().is_empty(), "no refused chat reached an LLM");

    // --allow-llm-host opens exactly the named host.
    let lan = App::start_with_state(AppState::new(llm_url.as_str()).with_allowed_llm_hosts(vec!["198.51.100.10:8200".into()])).await;
    assert_eq!(resolve_ok(&lan.state, "http://198.51.100.10:8200"), "http://198.51.100.10:8200");
    assert!(llm::resolve_llm_url(&lan.state, Some("http://198.51.100.10:9")).is_err());
    assert!(llm::resolve_llm_url(&lan.state, Some("http://169.254.169.254")).is_err());

    // A loopback LLM that answers with a redirect is an upstream error; the target is never fetched.
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let internal = serve(Router::new().fallback(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        async { Json(json!({"data": [{"id": "secret-model"}]})) }
    }))
    .await;
    let bouncer = redirecting_llm(internal).await;
    let resp = app.get(&format!("/api/llm/models?llm_url={bouncer}")).await;
    assert_eq!(resp.status(), 502);
    assert!(resp.text().await.unwrap().contains("307"));
    assert_eq!(hits.load(Ordering::SeqCst), 0, "the redirect was followed");
}

fn resolve_ok(state: &AppState, url: &str) -> String {
    llm::resolve_llm_url(state, Some(url)).unwrap()
}

#[tokio::test]
async fn chat_stops_after_six_rounds_and_reports_errors() {
    // A model that never stops calling tools.
    let (llm_url, requests) = mock_llm(vec![json!({"role": "assistant", "content": "", "tool_calls": [
        {"id": "x", "type": "function", "function": {"name": "get_design_state", "arguments": "{}"}},
    ]})])
    .await;
    let app = App::start_with_llm(&llm_url).await;
    let resp = app.post_json("/api/chat", json!({"model": "m", "messages": [{"role": "user", "content": "loop"}]})).await;
    assert_eq!(resp["tool_calls"].as_array().unwrap().len(), llm::MAX_TOOL_ROUNDS);
    assert!(resp["reply"].as_str().unwrap().contains("Stopped after 6 tool rounds"));
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs.len(), llm::MAX_TOOL_ROUNDS + 1);
        assert_eq!(reqs[llm::MAX_TOOL_ROUNDS]["tool_choice"], "none");
    }

    assert_eq!(app.post("/api/chat", json!({"model": "m", "messages": []})).await.status(), 400);
    assert_eq!(app.post("/api/chat", json!({"model": "m", "messages": [{"role": "user", "content": "hi"}], "llm_url": "ftp://x"})).await.status(), 400);
    // The whole chat shares one deadline, far below the old 7 x 300 s.
    assert!(llm::CHAT_TOTAL_DEADLINE <= std::time::Duration::from_secs(120));
    assert!(llm::CHAT_REQUEST_TIMEOUT <= std::time::Duration::from_secs(45));
    let down = app.post("/api/chat", json!({"model": "m", "messages": [{"role": "user", "content": "hi"}], "llm_url": "http://127.0.0.1:9"})).await;
    assert_eq!(down.status(), 502);
    assert!(down.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("unreachable"));
}

// ---------------------------------------------------------------------------- OSH Cut

/// A stand-in for OSH Cut's MCP server that answers over `text/event-stream`.
async fn mock_oshcut() -> (String, Arc<std::sync::Mutex<Vec<Value>>>) {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = calls.clone();
    let router = Router::new().route(
        "/api/mcp",
        post(move |Json(body): Json<Value>| {
            let seen = seen.clone();
            async move {
                let name = body["params"]["name"].as_str().unwrap_or("").to_string();
                seen.lock().unwrap().push(body["params"].clone());
                let result = match name.as_str() {
                    "review_tube_design" => json!({"structuredContent": {"ok": true, "counts": {"error": 0}, "issues": []}}),
                    "get_tube_design" => json!({"content": [{"type": "text", "text": "{\"id\": \"d1\", \"revision\": 4}"}]}),
                    "create_tube_design" => json!({"structuredContent": {"id": "new1", "revision": 1, "editorUrl": "https://app.oshcut.com/tube-designer/new1"}}),
                    "update_tube_design" => json!({"structuredContent": {"id": "d1", "revision": 5, "editorUrl": "https://app.oshcut.com/tube-designer/d1"}}),
                    _ => json!({"isError": true, "content": [{"type": "text", "text": "unknown tool"}]}),
                };
                let msg = json!({"jsonrpc": "2.0", "id": body["id"], "result": result});
                ([("content-type", "text/event-stream")], format!("event: message\ndata: {msg}\n\n"))
            }
        }),
    );
    (format!("{}/api/mcp", serve(router).await), calls)
}

#[tokio::test]
async fn oshcut_adapter_reviews_publishes_and_rejects_6061() {
    let (url, calls) = mock_oshcut().await;
    let client = oshcut::OshCutClient::new(reqwest::Client::new(), url);
    let state = AppState::new("http://127.0.0.1:9");
    let doc = coldsteel_core::rfq::export_oshcut_json(&state.read().design);

    let review = client.review_design(&doc).await.unwrap();
    assert_eq!(review["ok"], true);
    let created = client.publish_design(&doc, None).await.unwrap();
    assert_eq!(created["id"], "new1");
    assert_eq!(created["editorUrl"], "https://app.oshcut.com/tube-designer/new1");
    assert_eq!(created["review"]["ok"], true);
    let updated = client.publish_design(&doc, Some("d1")).await.unwrap();
    assert_eq!(updated["revision"], 5);
    {
        let calls = calls.lock().unwrap();
        let names: Vec<&str> = calls.iter().map(|c| c["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["review_tube_design", "review_tube_design", "create_tube_design", "review_tube_design", "get_tube_design", "update_tube_design"]);
        assert_eq!(calls[0]["arguments"]["jmespath"], oshcut::REVIEW_JMESPATH);
        assert_eq!(calls[0]["arguments"]["design"]["name"], doc["name"]);
        assert_eq!(calls[5]["arguments"]["baseRevision"], 4);
    }

    // 6061-T6 has no OSH Cut catalog mapping: refused locally, nothing is sent.
    state.patch_config(&serde_json::from_value(json!({"material": "6061_t6"})).unwrap()).await.unwrap();
    let al = coldsteel_core::rfq::export_oshcut_json(&state.read().design);
    for err in [client.review_design(&al).await.unwrap_err(), client.publish_design(&al, None).await.unwrap_err()] {
        let msg = err.to_string();
        assert!(msg.contains("6061_t6") && msg.contains("/api/export/zip") && msg.contains("Nothing was sent"), "{msg}");
    }
    assert_eq!(calls.lock().unwrap().len(), 6);

    // The REST routes and the MCP tool give the same answer without touching the network.
    let app = App::start().await;
    app.post_json("/api/patch", json!({"material": "6061_t6"})).await;
    for path in ["/api/oshcut/review", "/api/oshcut/publish"] {
        let resp = app.post(path, json!({"confirm_token": app.confirm_token().await})).await;
        assert_eq!(resp.status(), 422, "{path}");
        assert!(resp.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("6061_t6"));
    }
    let (err, out) = app.tool("oshcut_review_optional", json!({"confirm_cloud_upload": true})).await;
    assert!(err);
    assert!(out["error"].as_str().unwrap().contains("6061_t6"));
}

// ------------------------------------------------------------------- Static files, CLI

#[tokio::test]
async fn serves_the_web_build_with_spa_fallback() {
    let dir = std::env::temp_dir().join(format!("coldsteel-web-test-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html><title>ColdSteel</title>").unwrap();
    std::fs::write(dir.join("assets/app.js"), "console.log('cs')").unwrap();
    let base = serve(build_router(AppState::new("http://127.0.0.1:9"), Some(&dir))).await;
    let http = reqwest::Client::new();
    let get = |path: &str| http.get(format!("{base}{path}")).send();

    assert!(get("/").await.unwrap().text().await.unwrap().contains("<title>ColdSteel</title>"));
    let js = get("/assets/app.js").await.unwrap();
    assert!(js.headers()["content-type"].to_str().unwrap().contains("javascript"));
    let deep = get("/some/client/route").await.unwrap();
    assert_eq!(deep.status(), 200);
    assert!(deep.text().await.unwrap().contains("<title>ColdSteel</title>"));
    // API paths never fall through to the SPA.
    assert_eq!(get("/api/missing").await.unwrap().status(), 404);
    assert_eq!(get("/api/health").await.unwrap().status(), 200);
    std::fs::remove_dir_all(&dir).unwrap();

    // Without a build the root explains how to get one.
    let bare = serve(build_router(AppState::new("http://127.0.0.1:9"), None)).await;
    assert!(http.get(&bare).send().await.unwrap().text().await.unwrap().contains("npm run build"));
}

#[test]
fn cli_flags() {
    use crate::{CliOutcome, parse_cli};
    let parse = |args: &[&str]| parse_cli(args.iter().map(|s| s.to_string()));
    let CliOutcome::Run(cli) = parse(&["--host", "0.0.0.0", "--allow-lan", "--port=4000", "--llm-url", "http://llm:1/", "--web-dist", "/tmp/d", "--stdio-mcp"]).unwrap() else {
        panic!("expected a run")
    };
    assert_eq!((cli.host.as_str(), cli.port, cli.llm_url.as_str(), cli.stdio_mcp), ("0.0.0.0", 4000, "http://llm:1", true));
    assert_eq!(cli.web_dist, std::path::PathBuf::from("/tmp/d"));
    let CliOutcome::Run(defaults) = parse(&["--llm-url", "http://198.51.100.10:8200"]).unwrap() else { panic!("expected a run") };
    assert_eq!((defaults.host.as_str(), defaults.port, defaults.stdio_mcp), ("127.0.0.1", 3847, false));
    assert_eq!(defaults.web_dist, std::path::PathBuf::from("./web/dist"));
    assert!(matches!(parse(&["--help"]), Ok(CliOutcome::Print(_))));
    assert!(parse(&["--port", "notaport"]).is_err());
    assert!(parse(&["--llm-url", "ftp://x"]).is_err());
    assert!(parse(&["--bogus"]).is_err());
    assert!(parse(&["--port"]).is_err());

    // SEC-01: a non-loopback bind needs --allow-lan, typed by the user.
    assert!(cli.allow_lan && !defaults.allow_lan);
    for host in ["0.0.0.0", "192.0.2.20", "::", "example.com"] {
        let err = parse(&["--host", host]).err().unwrap_or_else(|| panic!("--host {host} must be refused without --allow-lan"));
        assert!(err.contains("--allow-lan"), "{err}");
        assert!(matches!(parse(&["--host", host, "--allow-lan"]), Ok(CliOutcome::Run(_))));
    }
    for host in ["127.0.0.1", "localhost", "::1", "127.0.0.2"] {
        assert!(matches!(parse(&["--host", host]), Ok(CliOutcome::Run(_))), "{host}");
    }

    // SEC-03: LLM host allowlist, and no metadata address as the server's own LLM.
    let CliOutcome::Run(allow) = parse(&["--allow-llm-host", "GPU-Box.lan, 10.0.0.5:9000", "--allow-llm-host=198.51.100.12"]).unwrap() else {
        panic!("expected a run")
    };
    for host in ["gpu-box.lan", "10.0.0.5:9000", "198.51.100.12"] {
        assert!(allow.allow_llm_hosts.iter().any(|h| h == host), "{host} in {:?}", allow.allow_llm_hosts);
    }
    assert!(parse(&["--llm-url", "http://169.254.169.254"]).is_err());
    assert!(parse(&["--allow-llm-host"]).is_err());
}

// ------------------------------------------------------------------------- Security

/// Every POST route that changes state, spends CPU, or talks to another machine.
const MUTATING_ROUTES: [&str; 11] = [
    "/api/config",
    "/api/patch",
    "/api/undo",
    "/api/redo",
    "/api/reset",
    "/api/cam/run",
    "/api/chat",
    "/api/oshcut/confirm-token",
    "/api/oshcut/review",
    "/api/oshcut/publish",
    "/mcp",
];

#[tokio::test]
async fn sec01_cross_origin_posts_are_refused_on_every_mutating_route() {
    let app = App::start().await;
    app.post_json("/api/patch", json!({"wheelbase_length": 70})).await;
    let rev = app.state.revision();

    for path in MUTATING_ROUTES {
        // A foreign Origin, even with a JSON content type.
        for origin in ["https://evil.example", "http://localhost.evil.example", "http://127.0.0.1.evil.example:3847", "null", "file://"] {
            let resp = app.post_raw(path, &[JSON, ("origin", origin)], "{}").await;
            assert_eq!(resp.status(), 403, "{path} from {origin}");
        }
        // Browser fetch metadata: cross-site and same-site writes are refused, with or
        // without an Origin header.
        for site in ["cross-site", "same-site", "Cross-Site"] {
            let resp = app.post_raw(path, &[JSON, ("sec-fetch-site", site)], "{}").await;
            assert_eq!(resp.status(), 403, "{path} sec-fetch-site {site}");
            let resp = app.post_raw(path, &[JSON, ("origin", "http://localhost:5173"), ("sec-fetch-site", site)], "{}").await;
            assert_eq!(resp.status(), 403, "{path} loopback origin, sec-fetch-site {site}");
        }
        // The drive-by: a "simple" request needs no preflight, so it must fail on its own.
        for content_type in [Some("text/plain"), Some("text/plain;charset=UTF-8"), Some("application/x-www-form-urlencoded"), Some("multipart/form-data; boundary=x"), Some("application/jsonx"), None] {
            let headers: Vec<(&str, &str)> = content_type.iter().map(|ct| ("content-type", *ct)).collect();
            let resp = app.post_raw(path, &headers, "{}").await;
            assert_eq!(resp.status(), 415, "{path} with content type {content_type:?}");
            assert!(resp.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("application/json"));
        }
        // A rebound DNS name arrives with the attacker's Host.
        let resp = app.post_raw(path, &[JSON, ("host", "rebind.evil.example:3847")], "{}").await;
        assert_eq!(resp.status(), 403, "{path} with a foreign Host");
    }
    assert_eq!(app.state.revision(), rev, "nothing above changed the design");
    assert_eq!(app.state_json().await["config"]["wheelbase_length"], 70.0);

    // The cases named in the audit.
    assert_eq!(app.post_raw("/api/reset", &[JSON, ("origin", "https://evil.example")], "{}").await.status(), 403);
    assert_eq!(app.post_raw("/api/reset", &[("content-type", "text/plain")], "{}").await.status(), 415);
    assert_eq!(app.post_raw("/api/reset", &[], "").await.status(), 415);

    // A preflight from a foreign origin gets no CORS grant, so the browser never sends the POST.
    let preflight = app
        .http
        .request(reqwest::Method::OPTIONS, format!("{}/api/reset", app.base))
        .header("origin", "https://evil.example")
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "content-type")
        .send()
        .await
        .unwrap();
    assert!(preflight.headers().get("access-control-allow-origin").is_none());
    assert_eq!(app.state.revision(), rev);

    // The studio itself: same-origin, loopback Origin, JSON. Also the Vite dev server origin
    // (proxied, so the browser calls it same-origin) and non-browser clients with no Origin.
    let origin = app.base.clone();
    let resp = app.post_raw("/api/reset", &[JSON, ("origin", &origin), ("sec-fetch-site", "same-origin")], "{}").await;
    assert_eq!(resp.status(), 200);
    assert_eq!(app.state.revision(), rev + 1);
    let resp = app.post_raw("/api/undo", &[("content-type", "application/json; charset=utf-8"), ("origin", "http://localhost:5173"), ("sec-fetch-site", "same-origin")], "").await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["access-control-allow-origin"], "http://localhost:5173");
    assert_eq!(app.post_raw("/api/redo", &[JSON], "{}").await.status(), 200);

    // Reads: cross-site browser requests and foreign origins are refused there too.
    assert_eq!(app.http.get(format!("{}/api/state", app.base)).header("sec-fetch-site", "cross-site").send().await.unwrap().status(), 403);
    assert_eq!(app.http.get(format!("{}/api/llm/models", app.base)).header("origin", "https://evil.example").send().await.unwrap().status(), 403);
    assert_eq!(app.http.get(format!("{}/api/state", app.base)).header("host", "rebind.evil.example").send().await.unwrap().status(), 403);
    assert_eq!(app.http.get(format!("{}/api/state", app.base)).header("sec-fetch-site", "same-site").send().await.unwrap().status(), 200);
    // The studio page itself still opens from a link on another site.
    assert_eq!(app.http.get(&app.base).header("sec-fetch-site", "cross-site").send().await.unwrap().status(), 200);

    // Bodies over 2 MiB are refused.
    let huge = format!("{{\"name\": \"{}\"}}", "x".repeat(crate::MAX_BODY_BYTES + 1));
    assert_eq!(app.post_raw("/api/patch", &[JSON], &huge).await.status(), 413);
}

#[tokio::test]
async fn sec01_allow_lan_accepts_only_the_servers_own_origin() {
    let app = App::start_with_state(AppState::new("http://127.0.0.1:9").with_allow_lan(true)).await;
    let lan = [JSON, ("host", "192.0.2.20:3847"), ("origin", "http://192.0.2.20:3847"), ("sec-fetch-site", "same-origin")];
    assert_eq!(app.post_raw("/api/reset", &lan, "{}").await.status(), 200);
    let foreign = [JSON, ("host", "192.0.2.20:3847"), ("origin", "https://evil.example")];
    assert_eq!(app.post_raw("/api/reset", &foreign, "{}").await.status(), 403);
    assert_eq!(app.post_raw("/api/reset", &[("host", "192.0.2.20:3847"), ("content-type", "text/plain")], "{}").await.status(), 415);
}

#[tokio::test]
async fn sec01_oshcut_uploads_need_a_one_shot_confirmation_token() {
    let app = App::start().await;
    // 6061 is refused locally after the token check, so no test here can reach the network.
    app.post_json("/api/patch", json!({"material": "6061_t6"})).await;

    // Minting needs the explicit confirm header.
    assert_eq!(app.post_raw("/api/oshcut/confirm-token", &[JSON], "{}").await.status(), 403);
    assert_eq!(app.post_raw("/api/oshcut/confirm-token", &[JSON, ("x-coldsteel-confirm", "0")], "{}").await.status(), 403);
    assert_eq!(app.post_raw("/api/oshcut/confirm-token", &[JSON, ("x-coldsteel-confirm", "1"), ("origin", "https://evil.example")], "{}").await.status(), 403);
    let minted = app.post_raw("/api/oshcut/confirm-token", &[JSON, ("x-coldsteel-confirm", "1")], "{}").await;
    assert_eq!(minted.headers()["cache-control"], "no-store");
    let minted: Value = minted.json().await.unwrap();
    assert_eq!(minted["expires_in_s"], 60);
    assert_eq!(minted["confirm_token"].as_str().unwrap().len(), 64);
    assert_ne!(app.confirm_token().await, app.confirm_token().await);

    for path in ["/api/oshcut/publish", "/api/oshcut/review"] {
        // Missing, wrong type, or made up.
        for body in [json!({}), json!({"confirm_token": null}), json!({"confirm_token": true}), json!({"confirm_token": ""}), json!({"confirm_token": "0".repeat(64)}), json!({"confirm_cloud_upload": true})] {
            let resp = app.post(path, body.clone()).await;
            assert_eq!(resp.status(), 403, "{path} {body}");
            assert!(resp.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("confirm_token"));
        }
        // Valid: accepted once (422 = past the token gate, stopped by the 6061 check)...
        let token = app.confirm_token().await;
        assert_eq!(app.post(path, json!({"confirm_token": token})).await.status(), 422, "{path}");
        // ...and never again.
        assert_eq!(app.post(path, json!({"confirm_token": token})).await.status(), 403, "{path} replay");
        // Expired.
        let token = app.confirm_token().await;
        app.state.expire_confirm_tokens();
        assert_eq!(app.post(path, json!({"confirm_token": token})).await.status(), 403, "{path} expired");
    }

    // Outstanding tokens are bounded.
    let first = app.confirm_token().await;
    for _ in 0..40 {
        app.confirm_token().await;
    }
    assert!(!app.state.consume_confirm_token(&first));
}

#[tokio::test]
async fn sec02_websocket_refuses_foreign_origins_before_upgrading() {
    let app = App::start().await;
    let handshake = |headers: Vec<(&'static str, String)>| {
        let mut req = app
            .http
            .get(format!("{}/ws", app.base))
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        for (k, v) in headers {
            req = req.header(k, v);
        }
        req.send()
    };

    for refused in [
        vec![("origin", "https://evil.example".to_string())],
        vec![("origin", "http://localhost.evil.example".to_string())],
        vec![("origin", "null".to_string())],
        vec![("sec-fetch-site", "cross-site".to_string())],
        vec![("origin", app.base.clone()), ("sec-fetch-site", "cross-site".to_string())],
        vec![("host", "rebind.evil.example:3847".to_string())],
    ] {
        let resp = handshake(refused.clone()).await.unwrap();
        assert_eq!(resp.status(), 403, "{refused:?}");
        assert!(resp.headers().get("upgrade").is_none(), "{refused:?} must not be upgraded");
        // The refusal is a small JSON error, never a design snapshot.
        let body = resp.text().await.unwrap();
        assert!(body.contains("error") && !body.contains("scene") && !body.contains("wheelbase"), "{body}");
    }

    // The studio (loopback origin) and non-browser clients (no Origin) are upgraded.
    for accepted in [vec![("origin", app.base.clone()), ("sec-fetch-site", "same-origin".to_string())], vec![("origin", "http://localhost:5173".to_string())], vec![]] {
        let resp = handshake(accepted.clone()).await.unwrap();
        assert_eq!(resp.status(), 101, "{accepted:?}");
    }
}

#[tokio::test]
async fn srv01_rebuilds_do_not_hold_the_state_lock() {
    // Many concurrent edits: every one lands, in order, with no lost update, while
    // readers keep being served.
    let app = App::start().await;
    let mut edits = Vec::new();
    for i in 0..12 {
        let state = app.state.clone();
        edits.push(tokio::spawn(async move {
            let patch = serde_json::from_value(json!({"name": format!("edit {i}")})).unwrap();
            state.patch_config(&patch).await.unwrap();
        }));
    }
    let reader = {
        let state = app.state.clone();
        tokio::spawn(async move {
            let mut last = 0;
            for _ in 0..200 {
                let rev = state.revision();
                assert!(rev >= last);
                last = rev;
                tokio::task::yield_now().await;
            }
        })
    };
    for e in edits {
        e.await.unwrap();
    }
    reader.await.unwrap();
    assert_eq!(app.state.revision(), 13);
    assert_eq!(app.state.read().undo_stack.len(), 12);
    // Undo then walks back exactly one edit at a time.
    app.state.undo().await.unwrap();
    assert_eq!(app.state.revision(), 14);
    assert_eq!(app.state.read().redo_stack.len(), 1);
}
