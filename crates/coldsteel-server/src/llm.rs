//! Local LLM intent orchestrator.
//!
//! Talks to an OpenAI-compatible server (llama.cpp, vLLM, Ollama, LM Studio, ...) and lets
//! the model edit the live design through the same tools the MCP server exposes.

use std::net::IpAddr;
use std::time::Duration;

use coldsteel_core::materials;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::mcp::{self, ToolCaller};
use crate::state::{AppState, stations};

/// Tool-calling rounds per chat request.
pub const MAX_TOOL_ROUNDS: usize = 6;
/// One deadline for a whole chat request: every completion and every tool call in it.
pub const CHAT_TOTAL_DEADLINE: Duration = Duration::from_secs(120);
/// Cap on a single completion request (further limited by what is left of the deadline).
pub const CHAT_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap on a tool result fed back to the model, so one big listing cannot blow the context.
pub const MAX_TOOL_RESULT_CHARS: usize = 12_000;

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    /// The request itself is wrong (HTTP 400).
    #[error("{0}")]
    BadRequest(String),
    /// The `llm_url` host is not one this server may contact (HTTP 403).
    #[error("{0}")]
    Forbidden(String),
    /// The LLM server failed or is unreachable (HTTP 502).
    #[error("{0}")]
    Upstream(String),
    /// The LLM server did not answer inside the chat deadline (HTTP 504).
    #[error("{0}")]
    Timeout(String),
}

/// Validate and normalize an LLM base URL: `http://` or `https://` only, trailing slashes
/// (and a trailing `/v1`) removed. This checks the syntax only; [`resolve_llm_url`] decides
/// whether the host may be contacted.
pub fn normalize_llm_url(raw: &str) -> Result<String, LlmError> {
    let mut url = raw.trim().trim_end_matches('/');
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| LlmError::BadRequest(format!("llm_url must start with http:// or https:// (got {raw:?})")))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return Err(LlmError::BadRequest(format!("llm_url has no host (got {raw:?})")));
    }
    if let Some(base) = url.strip_suffix("/v1") {
        url = base.trim_end_matches('/');
    }
    Ok(url.to_string())
}

/// Addresses no LLM URL may point at, whatever the allowlist says: link-local (which
/// includes the `169.254.169.254` cloud metadata service) and the unspecified address.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_blocked_ip(IpAddr::V4(v4)),
            None => v6.is_unspecified() || (v6.segments()[0] & 0xffc0) == 0xfe80,
        },
    }
}

/// The parts of an LLM URL the host policy looks at.
struct Target {
    /// Lowercase host: a domain name or an IP literal (IPv6 without brackets).
    host: String,
    ip: Option<IpAddr>,
    port: u16,
}

impl Target {
    fn parse(url: &str) -> Result<Self, LlmError> {
        let bad = |why: &str| LlmError::BadRequest(format!("llm_url {why} (got {url:?})"));
        let parsed = Url::parse(url).map_err(|e| bad(&format!("is not a valid URL: {e}")))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(bad("must not contain credentials"));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(bad("must not contain a query or fragment"));
        }
        let port = parsed.port_or_known_default().ok_or_else(|| bad("has no port"))?;
        // `host_str` is already normalized: decimal / hex IPv4 spellings come back dotted,
        // IPv6 comes back bracketed.
        let raw_host = parsed.host_str().filter(|h| !h.is_empty()).ok_or_else(|| bad("has no host"))?;
        let host = raw_host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
        let ip = host.parse::<IpAddr>().ok();
        let host = ip.map(|ip| ip.to_string()).unwrap_or(host);
        Ok(Self { host, ip, port })
    }

    fn is_loopback(&self) -> bool {
        match self.ip {
            Some(ip) => ip.is_loopback(),
            None => self.host == "localhost",
        }
    }

    /// `entry` is `host` (any port) or `host:port`; IPv6 may be bracketed.
    fn matches_entry(&self, entry: &str) -> bool {
        let entry = entry.trim().to_ascii_lowercase();
        let (host, port) = match entry.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && (!h.contains(':') || h.starts_with('[')) => {
                (h.to_string(), p.parse::<u16>().ok())
            }
            _ => (entry.clone(), None),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
        !host.is_empty() && host == self.host && port.is_none_or(|p| p == self.port)
    }
}

/// Refuse a URL whose host is a blocked address. Used for the server's own `--llm-url` too.
pub fn check_not_blocked(url: &str) -> Result<(), LlmError> {
    let target = Target::parse(url)?;
    match target.ip {
        Some(ip) if is_blocked_ip(ip) => Err(LlmError::Forbidden(format!(
            "llm_url host {} is a link-local, metadata or unspecified address; ColdSteel never sends requests there",
            target.host
        ))),
        _ => Ok(()),
    }
}

/// The URL to use for a request: the per-request override, else the server default.
///
/// An override is accepted only when its host is the configured `--llm-url` host and port,
/// a loopback host, or a host allowlisted with `--allow-llm-host` /
/// `COLDSTEEL_ALLOW_LLM_HOSTS`. Link-local, metadata and unspecified addresses are always
/// refused.
pub fn resolve_llm_url(state: &AppState, override_url: Option<&str>) -> Result<String, LlmError> {
    let configured = normalize_llm_url(&state.llm_url)?;
    check_not_blocked(&configured)?;
    let Some(raw) = override_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(configured);
    };
    let url = normalize_llm_url(raw)?;
    check_not_blocked(&url)?;
    let target = Target::parse(&url)?;
    let server = Target::parse(&configured)?;
    let allowed = target.is_loopback()
        || (target.host == server.host && target.port == server.port)
        || state.allowed_llm_hosts.iter().any(|entry| target.matches_entry(entry));
    if !allowed {
        return Err(LlmError::Forbidden(format!(
            "llm_url host {}:{} is not allowed. This server only talks to its configured LLM ({}), to loopback, \
             and to hosts started with --allow-llm-host (or COLDSTEEL_ALLOW_LLM_HOSTS).",
            target.host, target.port, configured
        )));
    }
    Ok(url)
}

/// A domain name is checked again after DNS: an allowed name must not resolve to a blocked
/// address. A name that does not resolve is left for the request itself to report.
async fn check_resolved(base: &str) -> Result<(), LlmError> {
    let target = Target::parse(base)?;
    if target.ip.is_some() {
        return check_not_blocked(base);
    }
    let lookup = tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((target.host.as_str(), target.port))).await;
    if let Ok(Ok(addrs)) = lookup {
        for addr in addrs {
            if is_blocked_ip(addr.ip()) {
                return Err(LlmError::Forbidden(format!(
                    "llm_url host {} resolves to {}, a link-local, metadata or unspecified address",
                    target.host,
                    addr.ip()
                )));
            }
        }
    }
    Ok(())
}

async fn read_json(resp: reqwest::Response, what: &str) -> Result<Value, LlmError> {
    let status = resp.status();
    let text = resp.text().await.map_err(|e| LlmError::Upstream(format!("{what}: reading the response failed: {e}")))?;
    if !status.is_success() {
        let detail: String = text.chars().take(600).collect();
        return Err(LlmError::Upstream(format!("{what} returned HTTP {}: {detail}", status.as_u16())));
    }
    serde_json::from_str(&text).map_err(|e| LlmError::Upstream(format!("{what} returned invalid JSON: {e}")))
}

/// `GET {llm_url}/v1/models` -> model ids.
pub async fn list_models(http: &reqwest::Client, llm_url: &str) -> Result<Vec<String>, LlmError> {
    let base = normalize_llm_url(llm_url)?;
    check_resolved(&base).await?;
    let url = format!("{base}/v1/models");
    let resp = http
        .get(&url)
        .timeout(MODELS_TIMEOUT)
        .send()
        .await
        .map_err(|e| LlmError::Upstream(format!("LLM server unreachable at {base}: {e}")))?;
    let body = read_json(resp, &format!("GET {url}")).await?;
    let list = body.get("data").or_else(|| body.get("models")).and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(list
        .iter()
        .filter_map(|m| match m {
            Value::String(s) => Some(s.clone()),
            other => other.get("id").or_else(|| other.get("name")).and_then(Value::as_str).map(String::from),
        })
        .collect())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default)]
    pub content: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ChatRequest {
    /// Model id; empty picks the first model the server lists.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub llm_url: Option<String>,
    #[serde(default)]
    pub temperature: Option<f64>,
}

/// One executed tool call, as reported in the chat response and the `chat_tool_call`
/// WebSocket event.
#[derive(Clone, Debug, Serialize)]
pub struct ToolCallRecord {
    pub name: String,
    pub arguments: Value,
    pub ok: bool,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ChatResponse {
    pub reply: String,
    pub tool_calls: Vec<ToolCallRecord>,
    pub revision: u64,
    pub model: String,
}

/// System prompt grounded in the live design.
pub fn system_prompt(state: &AppState) -> String {
    let s = state.read();
    let cfg = &s.config;
    let st = stations(cfg);
    let g = |k: &str| st.get(k).copied().unwrap_or(0.0);
    let mats = materials::all_materials()
        .iter()
        .map(|m| format!("  - `{}`: {}", m.key, m.label))
        .collect::<Vec<_>>()
        .join("\n");
    let custom = if cfg.overrides.custom_tubes.is_empty() {
        "none".to_string()
    } else {
        cfg.overrides.custom_tubes.iter().map(|t| t.id.as_str()).collect::<Vec<_>>().join(", ")
    };
    let removed = if cfg.overrides.removed_tube_ids.is_empty() {
        "none".to_string()
    } else {
        cfg.overrides.removed_tube_ids.join(", ")
    };
    format!(
        "You are ColdSteel's design engineer: an assistant inside a local parametric tube-frame CAD/CAM studio \
(a go-kart / buggy chassis derived from Sloth-Kart). You change the design ONLY by calling tools.\n\
\n\
COORDINATES (inches, Z-up):\n\
- +X is forward. X = 0 is the rear axle centerline; X = wheelbase_length is the front axle centerline.\n\
- +Y is the driver's left. Y = 0 is the chassis centerline. The frame is symmetric: mirror left/right parts with +Y / -Y.\n\
- +Z is up. Z = 0 is the bottom of the lower main rails.\n\
\n\
CURRENT DESIGN (revision {rev}): \"{name}\"\n\
- wheelbase_length {wb} (54-80), wheelbase_width {tw} (40-64), material `{mat}`\n\
- roll cage {cage}, sidepods {pods}, belly pan {pan}\n\
- cockpit_half_width {yc} (8-14), beltline_height {zm} (9-15), dash_height {zd} (15-24), roll_cage_height {zc} (32-44)\n\
- weight {weight:.1} lb; local DFM: {errs} errors, {warns} warnings\n\
- custom tubes: {custom}; suppressed stock tubes: {removed}\n\
\n\
STATIONS (inches) to anchor new geometry on:\n\
- x_tail = {x_tail} (rear bulkhead), x_rear_axle = {x_rear_axle}, x_firewall = {x_firewall}, \
x_cockpit_f = {x_cockpit_f} (dash bulkhead), x_front_axle = {x_front_axle}, x_nose = {x_nose}\n\
- y_cockpit = {yc} (cockpit rail half-width; rails are at Y = +/-{yc})\n\
- z_low = {z_low} (lower rail centerline), z_mid = {zm} (beltline rail centerline), z_cage_top = {zc} (main hoop crown)\n\
\n\
MATERIALS:\n{mats}\n\
\n\
RULES:\n\
1. ALWAYS call tools to change the live design. Never just describe an edit, and never claim a change you did not make with a tool.\n\
2. Parameter changes: update_frame_parameters. New tubes: add_custom_tube with points in inches (2 points = straight tube, \
interior points = bends); end points should land on existing tube centerlines using the stations above. For a left/right \
pair, call add_custom_tube twice with mirrored Y and distinct ids.\n\
3. To remove or restore a tube you need its exact id: call list_tubes_and_flanges first if you do not have it.\n\
4. After geometry changes, check the DFM numbers in the tool result (or call run_dfm_check) and tell the user about new errors or warnings.\n\
5. If a tool returns an error, read it, fix the arguments and try again, or explain the limit to the user.\n\
6. G-code from run_cam_gcode is an UNVERIFIED MACHINE PREVIEW. Always repeat its safety warning in your answer.\n\
7. ColdSteel is local-first and vendor-neutral: quotes come from the open RFQ package (get_rfq_summary). \
You cannot send the design to OSH Cut or any other cloud service. If the user asks for an OSH Cut review, tell them to press \
the Cloud Review button in the DFM / BOM panel, which asks them to confirm the upload.\n\
8. Finish with a short plain-language summary of what changed, with the key numbers (inches, lb).",
        rev = s.revision,
        name = s.design.name,
        wb = cfg.wheelbase_length,
        tw = cfg.wheelbase_width,
        mat = cfg.material,
        cage = if cfg.include_roll_cage { "ON" } else { "OFF" },
        pods = if cfg.include_sidepods { "ON" } else { "OFF" },
        pan = if cfg.include_belly_pan { "ON" } else { "OFF" },
        yc = g("y_cockpit"),
        zm = g("z_mid"),
        zd = g("z_dash_top"),
        zc = g("z_cage_top"),
        weight = s.dfm.total_weight_lb,
        errs = s.dfm.counts.error,
        warns = s.dfm.counts.warning,
        x_tail = g("x_tail"),
        x_rear_axle = g("x_rear_axle"),
        x_firewall = g("x_firewall"),
        x_cockpit_f = g("x_cockpit_f"),
        x_front_axle = g("x_front_axle"),
        x_nose = g("x_nose"),
        z_low = g("z_low"),
    )
}

/// A tool call the model asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCall {
    pub id: String,
    pub name: String,
    /// Parsed arguments, or the reason they could not be parsed.
    pub arguments: Result<Value, String>,
}

fn parse_arguments(v: Option<&Value>) -> Result<Value, String> {
    match v {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(json!({})),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(o)) => Ok(Value::Object(o)),
            Ok(other) => Err(format!("tool arguments must be a JSON object, got: {other}")),
            Err(e) => Err(format!("tool arguments are not valid JSON ({e}): {s}")),
        },
        Some(Value::Object(o)) => Ok(Value::Object(o.clone())),
        Some(other) => Err(format!("tool arguments must be a JSON object, got: {other}")),
    }
}

/// Standard OpenAI `message.tool_calls`.
fn native_tool_calls(message: &Value) -> Vec<ParsedCall> {
    let Some(calls) = message.get("tool_calls").and_then(Value::as_array) else {
        return Vec::new();
    };
    calls
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let f = c.get("function")?;
            let name = f.get("name").and_then(Value::as_str)?.trim().to_string();
            let id = c.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
            Some(ParsedCall {
                id: id.unwrap_or_else(|| format!("call_{i}")),
                name,
                arguments: parse_arguments(f.get("arguments")),
            })
        })
        .collect()
}

/// Remove `<think>...</think>` reasoning and `<tool_call>` markup from text shown to the user.
/// The markup is only hidden: tool calls written in assistant text are never executed.
pub fn clean_reply(content: &str) -> String {
    let mut text = content.to_string();
    for (open, close) in [("<think>", "</think>"), ("<tool_call>", "</tool_call>")] {
        while let Some(start) = text.find(open) {
            match text[start..].find(close) {
                Some(end) => text.replace_range(start..start + end + close.len(), ""),
                None => text.truncate(start),
            }
        }
    }
    text.trim().to_string()
}

fn message_content(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        // Some servers return content parts.
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

async fn complete(http: &reqwest::Client, base: &str, body: &Value, deadline: Instant) -> Result<Value, LlmError> {
    let url = format!("{base}/v1/chat/completions");
    let budget = deadline.saturating_duration_since(Instant::now()).min(CHAT_REQUEST_TIMEOUT);
    if budget.is_zero() {
        return Err(LlmError::Timeout(format!("the chat ran out of its {} s deadline", CHAT_TOTAL_DEADLINE.as_secs())));
    }
    let resp = http.post(&url).timeout(budget).json(body).send().await.map_err(|e| {
        if e.is_timeout() {
            LlmError::Timeout(format!("the LLM server at {base} did not answer within {} s", budget.as_secs().max(1)))
        } else {
            LlmError::Upstream(format!("LLM server unreachable at {base}: {e}"))
        }
    })?;
    let v = read_json(resp, &format!("POST {url}")).await?;
    v.pointer("/choices/0/message")
        .cloned()
        .ok_or_else(|| LlmError::Upstream(format!("LLM response has no choices[0].message: {}", v.to_string().chars().take(400).collect::<String>())))
}

/// The `tool` message content for one tool result. A result that fits is passed through
/// as JSON; a larger one is replaced by a small, still valid JSON envelope whose
/// `preview` is the start of the original text, so the model never sees cut-off JSON.
pub fn tool_result_content(ok: bool, summary: &str, data: &Value) -> String {
    let full = json!({"ok": ok, "summary": summary, "result": data}).to_string();
    if full.len() <= MAX_TOOL_RESULT_CHARS {
        return full;
    }
    let result_text = data.to_string();
    // Escaping can lengthen the preview once it is embedded as a JSON string; shrink it
    // until the envelope fits.
    let mut cut = MAX_TOOL_RESULT_CHARS.saturating_sub(600).min(result_text.len());
    loop {
        while !result_text.is_char_boundary(cut) {
            cut -= 1;
        }
        let envelope = json!({
            "ok": ok,
            "summary": summary.chars().take(400).collect::<String>(),
            "truncated": true,
            "original_bytes": full.len(),
            "preview": &result_text[..cut],
            "note": "The result was too large and was cut. `preview` is the start of the result as text, not complete JSON. Use a narrower query (for example a weldment or category filter) for the rest.",
        })
        .to_string();
        if envelope.len() <= MAX_TOOL_RESULT_CHARS || cut == 0 {
            return envelope;
        }
        cut = cut.saturating_sub((envelope.len() - MAX_TOOL_RESULT_CHARS).max(64));
    }
}

/// Run the tool-calling loop: the model reads the user's intent, calls ColdSteel tools
/// (each one mutating the live design and broadcasting over the WebSocket), sees the
/// results, and finally answers in prose.
///
/// Only structured OpenAI `message.tool_calls` are executed. The whole request, every
/// completion and tool call included, shares one [`CHAT_TOTAL_DEADLINE`].
pub async fn run_intent_chat(state: &AppState, req: ChatRequest) -> Result<ChatResponse, LlmError> {
    let base = resolve_llm_url(state, req.llm_url.as_deref())?;
    if !req.messages.iter().any(|m| m.role == "user" && !m.content.trim().is_empty()) {
        return Err(LlmError::BadRequest("messages must include a non-empty user message".into()));
    }
    let deadline = Instant::now() + CHAT_TOTAL_DEADLINE;
    let mut records: Vec<ToolCallRecord> = Vec::new();
    let mut model = req.model.as_deref().map(str::trim).filter(|m| !m.is_empty()).map(String::from);

    let outcome = tokio::time::timeout_at(deadline, chat_loop(state, &base, &req, &mut model, &mut records, deadline)).await;
    let stopped = |why: &str, records: &[ToolCallRecord]| {
        format!(
            "Stopped: {why}. {} tool calls ran ({} failed) and the design shows everything they applied; ask me to continue if something is missing.",
            records.len(),
            records.iter().filter(|r| !r.ok).count()
        )
    };
    let reply = match outcome {
        Ok(Ok(reply)) => reply,
        // A failure after tools already changed the design still reports what was applied.
        Ok(Err(LlmError::Timeout(why))) if !records.is_empty() => stopped(&why, &records),
        Ok(Err(e)) => return Err(e),
        Err(_) if !records.is_empty() => {
            stopped(&format!("the chat reached its {} s deadline", CHAT_TOTAL_DEADLINE.as_secs()), &records)
        }
        Err(_) => {
            return Err(LlmError::Timeout(format!(
                "the LLM server at {base} did not finish within the {} s chat deadline",
                CHAT_TOTAL_DEADLINE.as_secs()
            )));
        }
    };
    let reply = if reply.is_empty() && !records.is_empty() {
        format!("Done: {}.", records.iter().map(|r| r.summary.as_str()).collect::<Vec<_>>().join("; "))
    } else {
        reply
    };

    Ok(ChatResponse { reply, tool_calls: records, revision: state.revision(), model: model.unwrap_or_default() })
}

async fn chat_loop(
    state: &AppState,
    base: &str,
    req: &ChatRequest,
    model_slot: &mut Option<String>,
    records: &mut Vec<ToolCallRecord>,
    deadline: Instant,
) -> Result<String, LlmError> {
    let model = match model_slot.clone() {
        Some(m) => m,
        None => {
            let first = list_models(&state.http, base)
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| LlmError::Upstream(format!("the LLM server at {base} lists no models; pass \"model\"")))?;
            *model_slot = Some(first.clone());
            first
        }
    };
    check_resolved(base).await?;

    let tools = mcp::openai_tool_definitions();
    let mut messages: Vec<Value> = vec![json!({"role": "system", "content": system_prompt(state)})];
    for m in &req.messages {
        if matches!(m.role.as_str(), "system" | "user" | "assistant") {
            messages.push(json!({"role": m.role, "content": m.content}));
        }
    }
    let request_body = |messages: &[Value], tool_choice: &str| {
        json!({
            "model": model,
            "messages": messages,
            "tools": tools,
            "tool_choice": tool_choice,
            "temperature": req.temperature.unwrap_or(0.2),
            "stream": false,
        })
    };

    for round in 0..MAX_TOOL_ROUNDS {
        let message = complete(&state.http, base, &request_body(&messages, "auto"), deadline).await?;
        let content = message_content(&message);
        // Structured tool calls only. JSON or <tool_call> markup in the assistant's prose
        // is text: it may be an example, a quote of the user, or injected content.
        let calls = native_tool_calls(&message);
        if calls.is_empty() {
            return Ok(clean_reply(&content));
        }

        // Echo the assistant turn in canonical OpenAI form, so every `tool` message below
        // answers a declared tool_call id.
        let declared: Vec<Value> = calls
            .iter()
            .map(|c| {
                let args = match &c.arguments {
                    Ok(v) => v.to_string(),
                    Err(_) => "{}".to_string(),
                };
                json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": args}})
            })
            .collect();
        messages.push(json!({"role": "assistant", "content": clean_reply(&content), "tool_calls": declared}));

        for call in calls {
            let (arguments, outcome) = match &call.arguments {
                Ok(args) => (args.clone(), mcp::execute_tool(state, ToolCaller::LlmChat, &call.name, args).await),
                Err(why) => (
                    Value::Null,
                    mcp::ToolOutcome { ok: false, summary: why.clone(), data: json!({"error": why}) },
                ),
            };
            let record =
                ToolCallRecord { name: call.name.clone(), arguments, ok: outcome.ok, summary: outcome.summary.clone() };
            state.broadcast(
                "chat_tool_call",
                state.revision(),
                &json!({
                    "name": record.name, "arguments": record.arguments, "ok": record.ok,
                    "summary": record.summary, "round": round + 1,
                }),
            );
            let result_text = tool_result_content(outcome.ok, &outcome.summary, &outcome.data);
            messages.push(json!({"role": "tool", "tool_call_id": call.id, "name": call.name, "content": result_text}));
            records.push(record);
        }
    }

    // Out of rounds with the model still calling tools: ask once for a summary, no tools.
    let wrap_up = complete(&state.http, base, &request_body(&messages, "none"), deadline).await;
    let text = wrap_up.map(|m| clean_reply(&message_content(&m))).unwrap_or_default();
    Ok(if text.is_empty() {
        format!(
            "Stopped after {MAX_TOOL_ROUNDS} tool rounds ({} tool calls, {} failed). The design shows everything applied so far; ask me to continue if something is missing.",
            records.len(),
            records.iter().filter(|r| !r.ok).count()
        )
    } else {
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_url_validation() {
        assert_eq!(normalize_llm_url("http://198.51.100.10:8200/").unwrap(), "http://198.51.100.10:8200");
        assert_eq!(normalize_llm_url(" https://llm.local/v1/ ").unwrap(), "https://llm.local");
        assert_eq!(normalize_llm_url("http://host/prefix//").unwrap(), "http://host/prefix");
        for bad in ["", "198.51.100.10:8200", "ftp://host", "file:///etc/passwd", "http://", "javascript:alert(1)"] {
            assert!(matches!(normalize_llm_url(bad), Err(LlmError::BadRequest(_))), "{bad}");
        }
    }

    #[test]
    fn llm_url_host_policy() {
        let state = AppState::new("http://198.51.100.10:8200").with_allowed_llm_hosts(vec!["gpu-box.lan".into(), "10.0.0.5:9000".into(), "[fd00::5]:9000".into()]);
        let ok = |u: &str| resolve_llm_url(&state, Some(u));
        // No override: the configured server.
        assert_eq!(resolve_llm_url(&state, None).unwrap(), "http://198.51.100.10:8200");
        assert_eq!(resolve_llm_url(&state, Some("  ")).unwrap(), "http://198.51.100.10:8200");
        // The configured host and port, loopback on any port, and allowlisted hosts.
        for good in [
            "http://198.51.100.10:8200/v1",
            "http://127.0.0.1:11434",
            "http://localhost:1234/",
            "http://[::1]:8080",
            "http://GPU-Box.lan:5000",
            "http://10.0.0.5:9000",
            "http://[fd00::5]:9000",
        ] {
            assert!(ok(good).is_ok(), "{good} should be allowed: {:?}", ok(good));
        }
        // Everything else is refused, including look-alikes and another port on an entry
        // that names a port.
        for bad in [
            "http://198.51.100.10:9999",
            "http://198.51.100.11:8200",
            "http://10.0.0.5:9001",
            "https://evil.example",
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
            "http://gpu-box.lan.evil.example",
        ] {
            assert!(matches!(ok(bad), Err(LlmError::Forbidden(_))), "{bad} should be forbidden: {:?}", ok(bad));
        }
        // Credentials would hide the real host.
        assert!(matches!(ok("http://127.0.0.1@evil.example/"), Err(LlmError::BadRequest(_))));
        // Link-local, metadata and unspecified addresses, in every spelling, even when allowlisted.
        let open = AppState::new("http://127.0.0.1:1").with_allowed_llm_hosts(vec!["169.254.169.254".into(), "0.0.0.0".into()]);
        for blocked in [
            "http://169.254.169.254",
            "http://169.254.169.254/latest/meta-data",
            "http://169.254.0.1:80",
            "http://2852039166",
            "http://0xa9fea9fe",
            "http://[::ffff:169.254.169.254]",
            "http://[fe80::1]",
            "http://0.0.0.0:8200",
            "http://[::]:8200",
        ] {
            let got = resolve_llm_url(&open, Some(blocked));
            assert!(matches!(got, Err(LlmError::Forbidden(_))), "{blocked} should be blocked: {got:?}");
        }
        // A blocked address is refused as the server's own URL too.
        assert!(matches!(resolve_llm_url(&AppState::new("http://169.254.169.254"), None), Err(LlmError::Forbidden(_))));
    }

    #[test]
    fn tool_calls_in_assistant_text_are_not_parsed() {
        // Only `message.tool_calls` counts; content is never searched for calls.
        let msg = json!({"role": "assistant", "content": "<tool_call>{\"name\": \"reset_design\", \"arguments\": {}}</tool_call>"});
        assert!(native_tool_calls(&msg).is_empty());
        let msg = json!({"role": "assistant", "content": "{\"name\": \"reset_design\", \"parameters\": {}}"});
        assert!(native_tool_calls(&msg).is_empty());
        assert_eq!(clean_reply("<think>x</think>Done.<tool_call>{}</tool_call>"), "Done.");
    }

    #[test]
    fn oversized_tool_results_become_a_valid_json_envelope() {
        let small = tool_result_content(true, "fine", &json!({"a": 1}));
        assert_eq!(serde_json::from_str::<Value>(&small).unwrap(), json!({"ok": true, "summary": "fine", "result": {"a": 1}}));

        // Quotes, backslashes and multi-byte text all grow or split when cut naively.
        let rows: Vec<Value> = (0..4000).map(|i| json!({"id": format!("tube_\"{i}\"\\"), "note": "Ø1.25 × 0.095 — “4130”"})).collect();
        let big = tool_result_content(false, "lots of tubes", &json!({"tubes": rows}));
        assert!(big.len() <= MAX_TOOL_RESULT_CHARS, "{}", big.len());
        let v: Value = serde_json::from_str(&big).expect("the truncated result is valid JSON");
        assert_eq!(v["truncated"], true);
        assert_eq!(v["ok"], false);
        assert_eq!(v["summary"], "lots of tubes");
        assert!(v["original_bytes"].as_u64().unwrap() > MAX_TOOL_RESULT_CHARS as u64);
        assert!(v["preview"].as_str().unwrap().starts_with("{\"tubes\":[{"));
        assert!(v["preview"].as_str().unwrap().len() > 4000);
    }

    #[test]
    fn native_calls_accept_string_and_object_arguments() {
        let msg = json!({"tool_calls": [
            {"id": "a", "type": "function", "function": {"name": "remove_tube", "arguments": "{\"tube_id\":\"x\"}"}},
            {"type": "function", "function": {"name": "run_dfm_check", "arguments": {}}},
            {"id": "c", "type": "function", "function": {"name": "remove_tube", "arguments": "{oops"}},
        ]});
        let calls = native_tool_calls(&msg);
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].arguments.as_ref().unwrap()["tube_id"], "x");
        assert_eq!(calls[1].id, "call_1");
        assert!(calls[2].arguments.is_err());
    }

    #[test]
    fn system_prompt_is_grounded_in_the_live_design() {
        let state = AppState::new("http://127.0.0.1:1");
        let p = system_prompt(&state);
        for needle in ["+X is forward", "x_cockpit_f = 42", "x_nose = 70", "x_tail = -10.5", "z_cage_top = 37.5", "`4130`", "`1020_dom`", "`a513`", "`6061_t6`", "ALWAYS call tools"] {
            assert!(p.contains(needle), "system prompt is missing {needle:?}");
        }
    }
}
