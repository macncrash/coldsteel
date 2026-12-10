//! ColdSteel server: REST + WebSocket + MCP for the local parametric tube-frame CAD/CAM
//! studio. See `docs/CONTRACT.md`.

mod llm;
mod mcp;
mod oshcut;
mod state;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use coldsteel_core::cam::{CamJobConfig, ControllerDialect};
use coldsteel_core::frame::slug;
use coldsteel_core::{ConfigPatch, FrameConfig, rfq};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

use crate::llm::LlmError;
use crate::state::{AppState, StateError, default_llm_url};

// ---------------------------------------------------------------------------------------
// Errors & small response helpers
// ---------------------------------------------------------------------------------------

/// A JSON error response: `{ "error": "..." }`.
struct ApiError(StatusCode, String);

impl ApiError {
    fn bad_request(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl From<StateError> for ApiError {
    fn from(e: StateError) -> Self {
        let status = match e {
            StateError::Invalid(_) => StatusCode::BAD_REQUEST,
            StateError::Conflict(_) => StatusCode::CONFLICT,
            StateError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, e.to_string())
    }
}

impl From<LlmError> for ApiError {
    fn from(e: LlmError) -> Self {
        let status = match e {
            LlmError::BadRequest(_) => StatusCode::BAD_REQUEST,
            LlmError::Forbidden(_) => StatusCode::FORBIDDEN,
            LlmError::Upstream(_) => StatusCode::BAD_GATEWAY,
            LlmError::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
        };
        Self(status, e.to_string())
    }
}

type ApiResult = Result<Response, ApiError>;

/// A pre-serialized JSON body.
fn raw_json(body: impl Into<String>) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body.into()).into_response()
}

/// Parse a JSON request body. An empty body is `{}`. The content type was already checked
/// by [`request_guard`]: every POST must be `application/json`.
fn parse_body<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, ApiError> {
    let text = std::str::from_utf8(body).map_err(|_| ApiError::bad_request("request body is not UTF-8"))?;
    let text = if text.trim().is_empty() { "{}" } else { text };
    serde_json::from_str(text).map_err(|e| ApiError::bad_request(format!("invalid JSON body: {e}")))
}

// ---------------------------------------------------------------------------------------
// REST handlers
// ---------------------------------------------------------------------------------------

async fn health(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "name": mcp::SERVER_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "llm_url": state.llm_url,
        "camlib_enabled": true,
        "revision": state.revision(),
        "mcp_endpoint": "/mcp",
    }))
}

async fn get_state(State(state): State<AppState>) -> Response {
    raw_json(&*state.snapshot())
}

async fn post_config(State(state): State<AppState>, body: Bytes) -> ApiResult {
    let cfg: FrameConfig = parse_body(&body)?;
    Ok(raw_json(&*state.set_config(cfg).await?))
}

async fn post_patch(State(state): State<AppState>, body: Bytes) -> ApiResult {
    let patch: ConfigPatch = parse_body(&body)?;
    Ok(raw_json(&*state.patch_config(&patch).await?))
}

async fn post_undo(State(state): State<AppState>) -> ApiResult {
    Ok(raw_json(&*state.undo().await?))
}

async fn post_redo(State(state): State<AppState>) -> ApiResult {
    Ok(raw_json(&*state.redo().await?))
}

async fn post_reset(State(state): State<AppState>) -> ApiResult {
    Ok(raw_json(&*state.reset().await?))
}

async fn post_cam_run(State(state): State<AppState>, body: Bytes) -> ApiResult {
    let cfg: CamJobConfig = parse_body(&body)?;
    let result = state.run_cam(cfg).await?;
    Ok(Json(&*result).into_response())
}

fn download(content_type: &'static str, filename: String, body: Vec<u8>) -> Response {
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response()
}

pub const EXPORT_FORMATS: [&str; 13] = [
    "zip", "otsf", "bom.csv", "rfq.md", "dxf", "wraps.svg", "stl", "obj", "step", "oshcut.json", "gcode",
    "steve.py", "steve.zip",
];

async fn export(State(state): State<AppState>, Path(format): Path<String>) -> ApiResult {
    let (design, dfm, scene, cam) = {
        let s = state.read();
        (s.design.clone(), s.dfm.clone(), s.scene.clone(), s.cam_result.clone())
    };
    let mut base = slug(&design.name);
    base.truncate(60);
    if base.is_empty() {
        base = "coldsteel_frame".into();
    }
    let fmt = format.clone();
    // The bigger exports (STEP, STL, ZIP) are CPU work; keep them off the async workers.
    let built = tokio::task::spawn_blocking(move || -> Result<(&'static str, String, Vec<u8>), ApiError> {
        let text = |ct: &'static str, name: String, s: String| Ok((ct, name, s.into_bytes()));
        match fmt.as_str() {
            "zip" => {
                let gcode = cam.as_ref().filter(|c| c.released).and_then(|c| c.gcode.as_deref());
                let bytes = rfq::export_rfq_bundle_zip(&design, &dfm, &scene, gcode)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("building the RFQ bundle failed: {e:#}")))?;
                Ok(("application/zip", format!("{base}_rfq.zip"), bytes))
            }
            "otsf" => text("application/json", format!("{base}.otsf.json"), rfq::export_otsf_json(&design, &dfm)),
            "bom.csv" => text("text/csv; charset=utf-8", format!("{base}_bom.csv"), rfq::export_bom_csv(&design, &dfm)),
            "rfq.md" => text("text/markdown; charset=utf-8", format!("{base}_rfq.md"), rfq::export_rfq_markdown(&design, &dfm)),
            "dxf" => text("image/vnd.dxf", format!("{base}_flat_patterns.dxf"), rfq::export_flanges_dxf(&design)),
            "wraps.svg" => text("image/svg+xml", format!("{base}_cope_wraps.svg"), rfq::export_cope_wraps_svg(&design)),
            "stl" => text("model/stl", format!("{base}.stl"), rfq::export_stl_ascii(&scene)),
            "obj" => text("model/obj", format!("{base}.obj"), rfq::export_obj(&scene)),
            "step" => text("model/step", format!("{base}.step"), rfq::export_step_ap214(&design, &scene)),
            "oshcut.json" => {
                let doc = serde_json::to_string_pretty(&rfq::export_oshcut_json(&design)).unwrap_or_default();
                text("application/json", format!("{base}_oshcut.json"), doc)
            }
            "steve.py" => text(
                "text/x-python; charset=utf-8",
                format!("{base}_stevecad.py"),
                coldsteel_core::steve::export_steve_single_file(&design, &dfm),
            ),
            "steve.zip" => {
                let bytes = coldsteel_core::steve::export_steve_project_zip(&design, &dfm)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("building the STEVEcad project zip failed: {e:#}")))?;
                Ok(("application/zip", format!("{base}_stevecad_design.zip"), bytes))
            }
            "gcode" => {
                let Some(cam) = cam else {
                    return Err(ApiError(StatusCode::CONFLICT, "No CAM result yet: run a CAM job first (POST /api/cam/run), then export the G-code.".into()));
                };
                let Some(gcode) = cam.gcode.clone().filter(|_| cam.released) else {
                    return Err(ApiError(StatusCode::CONFLICT, "camlib did not release a program for the last CAM job, so there is no G-code to export. Check its findings.".into()));
                };
                let ext = match cam.controller {
                    ControllerDialect::GrblLaser | ControllerDialect::GrblMill => "gcode",
                    _ => "nc",
                };
                let process = serde_json::to_value(cam.process).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                text("text/plain; charset=utf-8", format!("{base}_{process}_nest.{ext}"), gcode)
            }
            other => Err(ApiError(
                StatusCode::NOT_FOUND,
                format!("unknown export format {other:?}; use one of: {}", EXPORT_FORMATS.join(", ")),
            )),
        }
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("export task failed: {e}")))??;
    Ok(download(built.0, built.1, built.2))
}

async fn llm_models(State(state): State<AppState>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let url = llm::resolve_llm_url(&state, q.get("llm_url").map(String::as_str))?;
    let models = llm::list_models(&state.http, &url).await?;
    let data: Vec<Value> = models.iter().map(|id| json!({"id": id, "object": "model"})).collect();
    Ok(Json(json!({"llm_url": url, "models": models, "object": "list", "data": data})).into_response())
}

async fn chat(State(state): State<AppState>, body: Bytes) -> ApiResult {
    let req: llm::ChatRequest = parse_body(&body)?;
    let resp = llm::run_intent_chat(&state, req).await?;
    Ok(Json(resp).into_response())
}

fn oshcut_error(e: anyhow::Error, unsupported: bool) -> ApiError {
    let status = if unsupported { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::BAD_GATEWAY };
    ApiError(status, format!("{e:#}"))
}

/// Header the studio sends when the user clicks a cloud button. A custom header also makes
/// the request non-"simple", so a browser must preflight it.
const CONFIRM_HEADER: &str = "x-coldsteel-confirm";

/// `POST /api/oshcut/confirm-token`: mint a one-shot token for one OSH Cut upload. The
/// studio calls this from the click handler of the Cloud Review / Publish buttons.
async fn oshcut_confirm_token(State(state): State<AppState>, headers: HeaderMap) -> ApiResult {
    if headers.get(CONFIRM_HEADER).and_then(|v| v.to_str().ok()).map(str::trim) != Some("1") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "a confirmation token is only minted for a request that carries the X-ColdSteel-Confirm: 1 header".into(),
        ));
    }
    let token = state.mint_confirm_token();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"confirm_token": token, "expires_in_s": state::CONFIRM_TOKEN_TTL.as_secs(), "single_use": true})),
    )
        .into_response())
}

/// Validate and consume the `confirm_token` of a cloud-upload request.
fn require_confirm_token(state: &AppState, args: &Value) -> Result<(), ApiError> {
    let ok = args.get("confirm_token").and_then(Value::as_str).is_some_and(|t| state.consume_confirm_token(t));
    if ok {
        return Ok(());
    }
    Err(ApiError(
        StatusCode::FORBIDDEN,
        "uploading the design to OSH Cut needs a fresh one-shot confirm_token: POST /api/oshcut/confirm-token \
         (with the X-ColdSteel-Confirm: 1 header) and pass its confirm_token in this request's JSON body. \
         The token was missing, already used, or older than 60 seconds. Nothing was sent."
            .into(),
    ))
}

async fn oshcut_review(State(state): State<AppState>, body: Bytes) -> ApiResult {
    let args: Value = parse_body(&body)?;
    require_confirm_token(&state, &args)?;
    let design = state.read().design.clone();
    let doc = rfq::export_oshcut_json(&design);
    let unsupported = oshcut::unsupported_reason(&doc).is_some();
    let client = oshcut::OshCutClient::from_env(state.http.clone());
    let review = client.review_design(&doc).await.map_err(|e| oshcut_error(e, unsupported))?;
    Ok(Json(review).into_response())
}

async fn oshcut_publish(State(state): State<AppState>, body: Bytes) -> ApiResult {
    let args: Value = parse_body(&body)?;
    require_confirm_token(&state, &args)?;
    let update_id = args.get("update_id").and_then(Value::as_str);
    let design = state.read().design.clone();
    let doc = rfq::export_oshcut_json(&design);
    let unsupported = oshcut::unsupported_reason(&doc).is_some();
    let client = oshcut::OshCutClient::from_env(state.http.clone());
    let saved = client.publish_design(&doc, update_id).await.map_err(|e| oshcut_error(e, unsupported))?;
    Ok(Json(saved).into_response())
}

// ---------------------------------------------------------------------------------------
// Request guard: origin, fetch-site, host and content-type checks
// ---------------------------------------------------------------------------------------

/// The host of an `authority` (`host`, `host:port`, `[v6]`, `[v6]:port`), lowercase.
fn authority_host(authority: &str) -> String {
    let authority = authority.trim();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// `localhost`, or a loopback IP literal.
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The `host[:port]` of an `Origin` value, if it is an http(s) origin.
fn origin_authority(origin: &str) -> Option<&str> {
    let rest = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"))?;
    let authority = rest.split('/').next().unwrap_or("");
    (!authority.is_empty() && !authority.contains('@')).then_some(authority)
}

/// Loopback hosts, with any port.
fn is_local_origin(origin: &str) -> bool {
    origin_authority(origin).is_some_and(|a| is_loopback_host(&authority_host(a)))
}

fn header_str(headers: &HeaderMap, name: impl header::AsHeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// An origin this server answers: loopback, or with `--allow-lan` the server's own origin
/// (the `Origin` authority equals the request's `Host`).
fn origin_allowed(origin: &str, headers: &HeaderMap, allow_lan: bool) -> bool {
    if is_local_origin(origin) {
        return true;
    }
    allow_lan
        && origin_authority(origin)
            .zip(header_str(headers, header::HOST))
            .is_some_and(|(o, h)| !h.is_empty() && o.eq_ignore_ascii_case(h))
}

fn forbidden(msg: String) -> Response {
    ApiError(StatusCode::FORBIDDEN, msg).into_response()
}

/// Why a request to `/api`, `/mcp` or `/ws` must be refused, if it must.
///
/// A page on another origin can make the browser *send* a request to loopback even though
/// CORS stops it reading the answer, and CORS does not apply to WebSockets at all. So:
///
/// * `Host` must be loopback unless the server was started with `--allow-lan` (a DNS name
///   rebound to 127.0.0.1 arrives with the attacker's host name).
/// * `Origin`, when present, must be a loopback origin. Browsers always send it on POST
///   and on WebSocket handshakes; non-browser clients (curl, MCP) send none.
/// * `Sec-Fetch-Site: cross-site` is refused everywhere; on POST `same-site` is refused
///   too, so only `same-origin`, `none` or a non-browser client can change anything.
/// * Every POST must be `Content-Type: application/json`. That is not a CORS "simple"
///   content type, so a browser has to preflight it, and the preflight fails for any
///   origin the CORS layer does not allow.
fn guard_violation(method: &Method, headers: &HeaderMap, allow_lan: bool) -> Option<Response> {
    if !allow_lan
        && let Some(host) = header_str(headers, header::HOST)
        && !is_loopback_host(&authority_host(host))
    {
        return Some(forbidden(format!(
            "host {host:?} is not a loopback name; ColdSteel only answers on localhost / 127.0.0.1 / [::1] unless started with --allow-lan"
        )));
    }
    if let Some(origin) = header_str(headers, header::ORIGIN)
        && !origin_allowed(origin, headers, allow_lan)
    {
        return Some(forbidden(format!("origin {origin:?} may not call the ColdSteel server")));
    }
    let is_post = method == Method::POST;
    if let Some(site) = header_str(headers, "sec-fetch-site") {
        let site = site.to_ascii_lowercase();
        let refused = match site.as_str() {
            "same-origin" | "none" => false,
            // Another port on the same host is "same-site": fine to read from, not to write from.
            "same-site" => is_post,
            _ => true,
        };
        if refused {
            return Some(forbidden(format!("a {site} browser request may not call the ColdSteel server")));
        }
    }
    if is_post {
        let content_type = header_str(headers, header::CONTENT_TYPE).unwrap_or("");
        let essence = content_type.split(';').next().unwrap_or("").trim();
        if !essence.eq_ignore_ascii_case("application/json") {
            return Some(
                ApiError(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    format!("POST requests must be sent with Content-Type: application/json (got {content_type:?})"),
                )
                .into_response(),
            );
        }
    }
    None
}

/// Applies [`guard_violation`] to every API, MCP and WebSocket request. Static files are
/// left alone so a link to the studio still opens. CORS preflights never reach this: the
/// CORS layer sits outside it and answers them.
async fn request_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let guarded = path.starts_with("/api/") || path == "/api" || path == "/mcp" || path == "/ws";
    if guarded && let Some(refusal) = guard_violation(req.method(), req.headers(), state.allow_lan) {
        return refusal;
    }
    next.run(req).await
}

// ---------------------------------------------------------------------------------------
// MCP over Streamable HTTP
// ---------------------------------------------------------------------------------------

async fn mcp_post(State(state): State<AppState>, body: String) -> Response {
    // Origin, fetch-site, host and content type were checked by `request_guard`: a web
    // page on another origin cannot drive the design tools.
    match mcp::handle_raw(&state, &body).await {
        Some(resp) => Json(resp).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn mcp_other() -> Response {
    // No server-initiated stream: the spec's answer to GET is 405.
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")], Json(json!({"error": "ColdSteel's MCP endpoint accepts JSON-RPC over POST only"})))
        .into_response()
}

// ---------------------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------------------

async fn ws_upgrade(State(state): State<AppState>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    // CORS does not cover WebSockets, and every frame carries the full design. Check the
    // handshake here as well as in `request_guard`, before anything is upgraded or sent.
    if let Some(refusal) = guard_violation(&Method::GET, &headers, state.allow_lan) {
        return refusal;
    }
    ws.on_upgrade(move |socket| ws_session(socket, state))
}

async fn ws_session(mut socket: WebSocket, state: AppState) {
    let mut rx = state.tx.subscribe();
    loop {
        tokio::select! {
            event = rx.recv() => {
                let text = match event {
                    Ok(ev) => ev.to_text(),
                    // Fell behind: tell the client to refetch instead of replaying stale frames.
                    Err(RecvError::Lagged(_)) => format!(r#"{{"type":"state_updated","revision":{},"payload":null}}"#, state.revision()),
                    Err(RecvError::Closed) => break,
                };
                if socket.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                // Pings are answered by axum; clients have nothing else to say.
                Some(Ok(_)) => {}
            },
        }
    }
}

// ---------------------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------------------

const NO_WEB_BUILD: &str = r#"<!doctype html><meta charset="utf-8"><title>ColdSteel</title>
<body style="font:16px system-ui;max-width:42rem;margin:4rem auto;line-height:1.5">
<h1>ColdSteel server is running</h1>
<p>The web studio has not been built yet. Run <code>npm install &amp;&amp; npm run build</code> in <code>web/</code>
and restart, or run <code>npm run dev</code> there and open <a href="http://localhost:5173">http://localhost:5173</a>.</p>
<p>API: <a href="/api/health">/api/health</a> · <a href="/api/state">/api/state</a> · MCP: <code>POST /mcp</code></p>"#;

async fn api_not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "no such API endpoint".into())
}

/// Largest request body accepted (2 MiB). A full config with custom tubes is a few KiB.
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

pub fn build_router(state: AppState, web_dist: Option<&FsPath>) -> Router {
    // Loopback pages (the studio, the Vite dev server on 5173) may read the API. Writes are
    // further limited by `request_guard`.
    let allow_lan = state.allow_lan;
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, parts| {
            origin.to_str().is_ok_and(|o| origin_allowed(o, &parts.headers, allow_lan))
        }))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::HeaderName::from_static(CONFIRM_HEADER),
            header::HeaderName::from_static("mcp-session-id"),
            header::HeaderName::from_static("mcp-protocol-version"),
        ])
        .expose_headers([header::CONTENT_DISPOSITION]);

    let router = Router::new()
        .route("/api/health", get(health))
        .route("/api/state", get(get_state))
        .route("/api/config", post(post_config))
        .route("/api/patch", post(post_patch))
        .route("/api/undo", post(post_undo))
        .route("/api/redo", post(post_redo))
        .route("/api/reset", post(post_reset))
        .route("/api/cam/run", post(post_cam_run))
        .route("/api/export/{format}", get(export))
        .route("/api/llm/models", get(llm_models))
        .route("/api/chat", post(chat))
        .route("/api/oshcut/confirm-token", post(oshcut_confirm_token))
        .route("/api/oshcut/review", post(oshcut_review))
        .route("/api/oshcut/publish", post(oshcut_publish))
        .route("/api/{*rest}", any(api_not_found))
        .route("/mcp", post(mcp_post).fallback(mcp_other))
        .route("/ws", get(ws_upgrade));

    let router = match web_dist.filter(|d| d.join("index.html").is_file()) {
        // Unknown paths fall back to index.html so client-side routes survive a reload.
        Some(dir) => router.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")))),
        None => router.fallback(|| async { Html(NO_WEB_BUILD) }),
    };
    router
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), request_guard))
        .layer(cors)
        .with_state(state)
}

// ---------------------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Cli {
    host: String,
    port: u16,
    llm_url: String,
    web_dist: PathBuf,
    stdio_mcp: bool,
    standalone: bool,
    /// `--allow-lan`: permit a non-loopback `--host`.
    allow_lan: bool,
    /// `--allow-llm-host` / `COLDSTEEL_ALLOW_LLM_HOSTS`: extra hosts `llm_url` may name.
    allow_llm_hosts: Vec<String>,
}

const USAGE: &str = "\
coldsteel-server - local-first parametric tube-frame CAD/CAM studio

USAGE:
    coldsteel-server [OPTIONS]

OPTIONS:
    --host <HOST>        Address to bind [default: 127.0.0.1]. Anything but a loopback
                         address is refused unless --allow-lan is also given.
    --allow-lan          Allow a non-loopback --host (for example 0.0.0.0). Everyone who can
                         reach that address can edit the design and use the LLM proxy; there
                         is no login. Only for a network you trust.
    --port <PORT>        Port to bind [default: 3847]
    --llm-url <URL>      OpenAI-compatible LLM server [default: $COLDSTEEL_LLM_URL or http://127.0.0.1:8200]
    --allow-llm-host <HOST[:PORT]>
                         Extra LLM host a request may select with llm_url. Repeat the flag or
                         separate hosts with commas; $COLDSTEEL_ALLOW_LLM_HOSTS adds more.
                         Without it only the --llm-url host and loopback are accepted.
    --web-dist <DIR>     Built web studio to serve [default: ./web/dist]
    --stdio-mcp          Speak MCP (newline-delimited JSON-RPC) on stdin/stdout instead of serving HTTP.
                         If a ColdSteel server is already running on --host/--port, tool calls are
                         forwarded to it so they show up live in the browser.
    --standalone         With --stdio-mcp: never forward; keep a private in-process design.
    -h, --help           Print help
    -V, --version        Print version
";

enum CliOutcome {
    Run(Cli),
    Print(String),
}

fn parse_cli(args: impl IntoIterator<Item = String>) -> Result<CliOutcome, String> {
    let mut cli = Cli {
        host: "127.0.0.1".into(),
        port: 3847,
        llm_url: default_llm_url(),
        web_dist: PathBuf::from("./web/dist"),
        stdio_mcp: false,
        standalone: false,
        allow_lan: false,
        allow_llm_hosts: std::env::var("COLDSTEEL_ALLOW_LLM_HOSTS").map(|v| split_hosts(&v)).unwrap_or_default(),
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| inline.clone().or_else(|| args.next()).ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--host" => cli.host = value("--host")?,
            "--port" => {
                let v = value("--port")?;
                cli.port = v.parse().map_err(|_| format!("--port must be 0-65535 (got {v:?})"))?;
            }
            "--llm-url" => cli.llm_url = value("--llm-url")?,
            "--web-dist" => cli.web_dist = PathBuf::from(value("--web-dist")?),
            "--allow-lan" => cli.allow_lan = true,
            "--allow-llm-host" => cli.allow_llm_hosts.extend(split_hosts(&value("--allow-llm-host")?)),
            "--stdio-mcp" => cli.stdio_mcp = true,
            "--standalone" => cli.standalone = true,
            "-h" | "--help" => return Ok(CliOutcome::Print(USAGE.to_string())),
            "-V" | "--version" => return Ok(CliOutcome::Print(format!("coldsteel-server {}\n", env!("CARGO_PKG_VERSION")))),
            other => return Err(format!("unknown argument {other:?}\n\n{USAGE}")),
        }
    }
    cli.llm_url = llm::normalize_llm_url(&cli.llm_url).map_err(|e| e.to_string())?;
    llm::check_not_blocked(&cli.llm_url).map_err(|e| e.to_string())?;
    if !cli.allow_lan && !is_loopback_host(&cli.host) {
        return Err(format!(
            "refusing to bind --host {:?}: it is not a loopback address, so other machines could edit the design and use \
             the LLM proxy without any login. Use 127.0.0.1 (the default), or add --allow-lan if you really mean to \
             expose ColdSteel to your network.",
            cli.host
        ));
    }
    Ok(CliOutcome::Run(cli))
}

/// `"a, b:1234"` -> `["a", "b:1234"]`.
fn split_hosts(raw: &str) -> Vec<String> {
    raw.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect()
}

/// The `/mcp` URL of a ColdSteel server already listening on `host:port`, if there is one.
async fn running_server(http: &reqwest::Client, host: &str, port: u16) -> Option<String> {
    let host = if host == "0.0.0.0" { "127.0.0.1" } else { host };
    let authority = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let health = http
        .get(format!("http://{authority}/api/health"))
        .timeout(std::time::Duration::from_millis(800))
        .send()
        .await
        .ok()?
        .json::<Value>()
        .await
        .ok()?;
    (health.get("name").and_then(Value::as_str) == Some(mcp::SERVER_NAME)).then(|| format!("http://{authority}/mcp"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = match parse_cli(std::env::args().skip(1)) {
        Ok(CliOutcome::Run(cli)) => cli,
        Ok(CliOutcome::Print(text)) => {
            print!("{text}");
            return Ok(());
        }
        Err(msg) => {
            eprintln!("error: {msg}");
            std::process::exit(2);
        }
    };

    // Logs always go to stderr: in --stdio-mcp mode stdout carries only protocol messages.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "coldsteel_server=info,tower_http=warn".into()),
        )
        .init();

    let state = AppState::new(cli.llm_url.clone())
        .with_allowed_llm_hosts(cli.allow_llm_hosts.clone())
        .with_allow_lan(cli.allow_lan);

    if cli.stdio_mcp {
        let attach = if cli.standalone { None } else { running_server(&state.http, &cli.host, cli.port).await };
        match &attach {
            Some(url) => tracing::info!("MCP stdio: forwarding to the running ColdSteel server at {url}"),
            None => tracing::info!("MCP stdio: standalone in-process design (no ColdSteel server on {}:{})", cli.host, cli.port),
        }
        return mcp::run_stdio(state, attach).await;
    }

    let web_dist = cli.web_dist.join("index.html").is_file().then(|| cli.web_dist.clone());
    if web_dist.is_none() {
        tracing::warn!("no web build at {} (run `npm run build` in web/); serving the API only", cli.web_dist.display());
    }
    let app = build_router(state, web_dist.as_deref());

    let addr = format!("{}:{}", cli.host, cli.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| anyhow::anyhow!("cannot bind {addr}: {e}"))?;
    let local: SocketAddr = listener.local_addr()?;
    tracing::info!("ColdSteel studio  http://{local}");
    tracing::info!("MCP endpoint      http://{local}/mcp   (stdio: coldsteel-server --stdio-mcp)");
    tracing::info!("Local LLM         {}", cli.llm_url);
    if !cli.allow_llm_hosts.is_empty() {
        tracing::info!("Extra LLM hosts   {}", cli.allow_llm_hosts.join(", "));
    }
    if !local.ip().is_loopback() {
        // The address a host *name* resolved to is what counts, whatever --host said.
        if !cli.allow_lan {
            anyhow::bail!("--host {:?} resolved to the non-loopback address {local}; add --allow-lan to bind it", cli.host);
        }
        tracing::warn!("--allow-lan: listening on {local}. Anyone who can reach it can edit the design and call the LLM proxy; there is no login.");
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
