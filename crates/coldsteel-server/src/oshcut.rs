//! Optional, opt-in OSH Cut adapter.
//!
//! A minimal client for OSH Cut's hosted Tube Designer MCP server
//! (`https://app.oshcut.com/api/mcp`), ported from Sloth-Kart's `oshcut_mcp.py` /
//! `oshcut_workflow.py`. Nothing in ColdSteel calls this unless the user asks: the open
//! RFQ package (OTSF / STEP / DXF / BOM / CAM) never needs a vendor account.

use anyhow::{Context, anyhow, bail};
use serde_json::{Value, json};

pub const OSHCUT_MCP_URL: &str = "https://app.oshcut.com/api/mcp";

/// The review projection Sloth-Kart's workflow requests (keeps the response small).
pub const REVIEW_JMESPATH: &str = "{name: name, ok: ok, counts: counts, bounds: bounds, \
totalWeight: totalWeight, totalStockLength: totalStockLength, issues: issues, \
weldments: weldments[].{name: name, count: count, weight: weight, size: size, kitCount: length(kit)}, \
bolted: bolted, partCount: length(parts), flangeCount: length(flanges), coverCount: length(covers), \
bomCount: length(bom)}";

/// Why a design cannot go to OSH Cut, if it cannot. `export_oshcut_json` marks materials
/// without OSH Cut catalog ids (today: `6061_t6`) with a `_coldsteel_note` and null profiles.
pub fn unsupported_reason(oshcut_json: &Value) -> Option<String> {
    let null_profile = oshcut_json
        .get("tubes")
        .and_then(Value::as_object)
        .is_some_and(|tubes| tubes.values().any(|t| t.get("profile").is_some_and(Value::is_null)));
    if oshcut_json.get("_coldsteel_note").is_none() && !null_profile {
        return None;
    }
    Some(
        "This design's material has no OSH Cut Tube Designer catalog mapping (ColdSteel does not map \
         6061_t6 tube or sheet to OSH Cut catalog ids), so it cannot be reviewed or published there. \
         Nothing was sent. Use ColdSteel's open, vendor-neutral exports instead: the RFQ package \
         (/api/export/zip) with OTSF JSON, STEP, DXF flat patterns, BOM and local camlib CAM, which any \
         tube or sheet shop can quote. To use the OSH Cut adapter, switch to 4130, 1020_dom or a513."
            .to_string(),
    )
}

/// Parse an MCP HTTP response body: plain JSON, or `text/event-stream` whose last
/// `data:` line carries the JSON-RPC message.
pub fn parse_mcp_body(raw: &str) -> anyhow::Result<Value> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).context("OSH Cut MCP returned invalid JSON");
    }
    let mut msg = None;
    for line in raw.lines() {
        if let Some(data) = line.strip_prefix("data:")
            && let Ok(v) = serde_json::from_str::<Value>(data.trim())
        {
            msg = Some(v);
        }
    }
    msg.ok_or_else(|| anyhow!("unexpected OSH Cut MCP response format: {}", raw.chars().take(300).collect::<String>()))
}

/// Unwrap a `tools/call` result: `structuredContent`, else JSON parsed from the text
/// content, else the raw text.
fn unwrap_tool_result(name: &str, result: &Value) -> anyhow::Result<Value> {
    let texts: Vec<&str> = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|c| c.get("text").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let combined = texts.join("\n");
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        bail!("OSH Cut tool '{name}' returned an error: {combined}");
    }
    if let Some(sc) = result.get("structuredContent").filter(|v| !v.is_null()) {
        return Ok(sc.clone());
    }
    Ok(serde_json::from_str(&combined).unwrap_or(Value::String(combined)))
}

pub struct OshCutClient {
    http: reqwest::Client,
    url: String,
}

impl OshCutClient {
    pub fn new(http: reqwest::Client, url: impl Into<String>) -> Self {
        Self { http, url: url.into() }
    }

    /// The hosted endpoint, or `COLDSTEEL_OSHCUT_MCP_URL` (a proxy or a test double).
    pub fn from_env(http: reqwest::Client) -> Self {
        let url = std::env::var("COLDSTEEL_OSHCUT_MCP_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| OSHCUT_MCP_URL.to_string());
        Self::new(http, url)
    }

    async fn request(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let resp = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .timeout(std::time::Duration::from_secs(120))
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .with_context(|| format!("OSH Cut MCP unreachable at {}", self.url))?;
        let status = resp.status();
        let raw = resp.text().await.context("reading the OSH Cut MCP response")?;
        if !status.is_success() {
            bail!("HTTP {} from OSH Cut MCP: {}", status.as_u16(), raw.chars().take(500).collect::<String>());
        }
        let msg = parse_mcp_body(&raw)?;
        if let Some(err) = msg.get("error") {
            bail!("OSH Cut MCP error: {err}");
        }
        msg.get("result").cloned().ok_or_else(|| anyhow!("OSH Cut MCP response has no result"))
    }

    pub async fn call_tool(&self, name: &str, arguments: Value) -> anyhow::Result<Value> {
        let result = self.request("tools/call", json!({"name": name, "arguments": arguments})).await?;
        unwrap_tool_result(name, &result)
    }

    /// Run OSH Cut's `review_tube_design` on an `export_oshcut_json` document.
    pub async fn review_design(&self, oshcut_json: &Value) -> anyhow::Result<Value> {
        if let Some(why) = unsupported_reason(oshcut_json) {
            bail!(why);
        }
        self.call_tool("review_tube_design", json!({"design": oshcut_json, "jmespath": REVIEW_JMESPATH})).await
    }

    /// Save the design to OSH Cut Tube Designer: `create_tube_design`, or
    /// `update_tube_design` on `update_id` at its current revision. Like Sloth-Kart's
    /// workflow, a design whose review has errors is not published.
    /// Returns OSH Cut's record (`id`, `revision`, `editorUrl`, ...) plus the `review`.
    pub async fn publish_design(&self, oshcut_json: &Value, update_id: Option<&str>) -> anyhow::Result<Value> {
        let review = self.review_design(oshcut_json).await?;
        if review.get("ok").and_then(Value::as_bool) == Some(false) {
            bail!(
                "refusing to publish: the OSH Cut review reported errors: {}",
                review.get("issues").map(|i| i.to_string()).unwrap_or_else(|| review.to_string())
            );
        }
        let mut saved = match update_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => {
                let existing =
                    self.call_tool("get_tube_design", json!({"id": id, "jmespath": "{id: id, revision: revision}"})).await?;
                let base = existing
                    .get("revision")
                    .cloned()
                    .ok_or_else(|| anyhow!("OSH Cut design {id} has no revision: {existing}"))?;
                self.call_tool("update_tube_design", json!({"id": id, "baseRevision": base, "design": oshcut_json})).await?
            }
            None => self.call_tool("create_tube_design", json!({"design": oshcut_json})).await?,
        };
        if let Some(obj) = saved.as_object_mut() {
            obj.insert("review".into(), review);
        }
        Ok(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_and_sse_bodies() {
        let direct = parse_mcp_body(r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#).unwrap();
        assert_eq!(direct["result"]["a"], 1);
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"a\":2}}\n\n";
        assert_eq!(parse_mcp_body(sse).unwrap()["result"]["a"], 2);
        assert!(parse_mcp_body("<html>nope</html>").is_err());
    }

    #[test]
    fn unwraps_structured_text_and_error_results() {
        let structured = json!({"structuredContent": {"ok": true}, "content": []});
        assert_eq!(unwrap_tool_result("t", &structured).unwrap()["ok"], true);
        let text = json!({"content": [{"type": "text", "text": "{\"id\": \"abc\"}"}]});
        assert_eq!(unwrap_tool_result("t", &text).unwrap()["id"], "abc");
        let plain = json!({"content": [{"type": "text", "text": "hello"}]});
        assert_eq!(unwrap_tool_result("t", &plain).unwrap(), "hello");
        let err = json!({"isError": true, "content": [{"type": "text", "text": "bad profile"}]});
        assert!(unwrap_tool_result("t", &err).unwrap_err().to_string().contains("bad profile"));
    }
}
