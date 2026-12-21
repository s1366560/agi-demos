use std::sync::LazyLock;

use async_trait::async_trait;
use serde_json::{json, Value};

use agistack_core::ports::{CoreResult, ToolDefinition, ToolHost};

use crate::actions::{
    TOOL_CLAIM_TAB, TOOL_CLICK, TOOL_MARK_TAB, TOOL_NAVIGATE, TOOL_NEW_TAB, TOOL_SCROLL, TOOL_TYPE,
};
use crate::cdp_policy::{check_cdp_allowed_with_mode, CdpPolicyMode};
use crate::protocol::METHOD_GET_TABS;
use crate::snapshot::{self, PLACEHOLDER_CONTEXT_ID, PLACEHOLDER_FRAME_ID};

use super::state::ConsoleEntry;
use super::{
    backend_of, tool_err, Backend, BridgeEndpoint, BrowserToolHost, TOOL_CDP_RAW,
    TOOL_CONSOLE_LOGS, TOOL_LIST_TABS, TOOL_SCREENSHOT, TOOL_SNAPSHOT,
};

pub(super) const DEFAULT_MAX_CHARS: usize = 20_000;
pub(super) const DEFAULT_CONSOLE_LIMIT: usize = 100;
/// Serialized-output cap for `browser_cdp_raw`; oversized results are
/// truncated with a marker.
pub(super) const CDP_RAW_MAX_OUTPUT_CHARS: usize = 4000;

impl<E: BridgeEndpoint> BrowserToolHost<E> {
    /// `browser_list_tabs`: with an explicit `backend`, that backend's tabs;
    /// without one, chrome + iab aggregated. Every entry is annotated with
    /// its `"backend"`. Aggregation tolerates an offline iab backend (the
    /// sidecar fails closed with `... is not connected` when no iab bridge
    /// is registered): it contributes an empty list. Chrome-branch errors
    /// and any other iab error still propagate.
    async fn list_tabs(&self, input: &Value) -> CoreResult<Value> {
        let aggregate = matches!(input.get("backend"), None | Some(Value::Null));
        let backends = if aggregate {
            if let Some(browsers) = self.endpoint.scoped_browsers() {
                browsers
                    .as_array()
                    .ok_or_else(|| tool_err("invalid browser inventory"))?
                    .iter()
                    .map(|browser| Backend::parse(browser["id"].as_str().unwrap_or_default()))
                    .collect::<CoreResult<Vec<_>>>()?
            } else {
                vec![Backend::Chrome, Backend::Iab]
            }
        } else {
            vec![backend_of(input)?]
        };
        let mut tabs = Vec::new();
        for backend in backends {
            let result = match self
                .backend_request(backend, METHOD_GET_TABS, json!({}))
                .await
            {
                Ok(result) => result,
                Err(e)
                    if aggregate
                        && backend == Backend::Iab
                        && e.to_string().contains("is not connected") =>
                {
                    tracing::debug!("iab backend not connected; aggregating chrome tabs only");
                    continue;
                }
                Err(e) => return Err(e),
            };
            if let Some(list) = result.get("tabs").and_then(Value::as_array) {
                for tab in list {
                    let mut tab = tab.clone();
                    if let Some(obj) = tab.as_object_mut() {
                        obj.insert("backend".to_string(), json!(backend.as_str()));
                    }
                    tabs.push(tab);
                }
            }
        }
        Ok(json!({ "tabs": tabs }))
    }

    pub(crate) async fn snapshot(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let max_chars = input
            .get("maxChars")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_MAX_CHARS as u64) as usize;

        // The snapshot plan's evaluate step runs inside the *cached* isolated
        // world so the `window.__agistackSnapshotRefs` stash it leaves behind
        // stays resolvable by later action-tool calls.
        let plan = snapshot::build_snapshot_request(max_chars as u32);
        let (frame_id, context_id) = self.world_context(backend, tab_id).await?;
        let (_, evaluate_params) = plan
            .into_iter()
            .find(|(method, _)| method == "Runtime.evaluate")
            .expect("snapshot plan always ends with Runtime.evaluate");
        let params = substitute_placeholders(&evaluate_params, &frame_id, context_id);
        let cdp = self
            .execute_cdp(backend, tab_id, "Runtime.evaluate", params)
            .await?;
        if let Some(exception) = cdp.get("exceptionDetails") {
            let detail = exception
                .pointer("/exception/description")
                .or_else(|| exception.pointer("/text"))
                .and_then(Value::as_str)
                .unwrap_or("snapshot script raised");
            return Err(tool_err(format!("snapshot evaluation failed: {detail}")));
        }
        let snapshot_text = cdp
            .pointer("/result/value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let (snapshot, truncated) = snapshot::truncate_snapshot(&snapshot_text, max_chars);
        Ok(json!({ "snapshot": snapshot, "truncated": truncated }))
    }

    pub(crate) async fn screenshot(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let full_page = input
            .get("fullPage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.ensure_attached(backend, tab_id).await?;

        let metrics = self
            .execute_cdp(backend, tab_id, "Page.getLayoutMetrics", json!({}))
            .await?;
        let (width, height) = if full_page {
            let size = metrics.get("cssContentSize").unwrap_or(&Value::Null);
            (
                size.get("width").and_then(Value::as_f64).unwrap_or(0.0),
                size.get("height").and_then(Value::as_f64).unwrap_or(0.0),
            )
        } else {
            let viewport = metrics.get("cssLayoutViewport").unwrap_or(&Value::Null);
            (
                viewport
                    .get("clientWidth")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                viewport
                    .get("clientHeight")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            )
        };

        let mut params = json!({ "format": "jpeg", "quality": 80 });
        if full_page {
            params["clip"] = json!({
                "x": 0, "y": 0, "width": width, "height": height, "scale": 1,
            });
            params["captureBeyondViewport"] = json!(true);
        }
        let capture = self
            .execute_cdp(backend, tab_id, "Page.captureScreenshot", params)
            .await?;
        let data = capture
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| tool_err("Page.captureScreenshot returned no image data"))?;

        Ok(json!({
            "mimeType": "image/jpeg",
            "dataBase64": data,
            "width": width.round() as u64,
            "height": height.round() as u64,
        }))
    }

    pub(crate) async fn console_logs(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_CONSOLE_LIMIT as u64) as usize;
        self.ensure_attached(backend, tab_id).await?;

        let key = (backend, tab_id);
        if !self.state.console_enabled.lock().unwrap().contains(&key) {
            self.execute_cdp(backend, tab_id, "Runtime.enable", json!({}))
                .await?;
            self.execute_cdp(backend, tab_id, "Log.enable", json!({}))
                .await?;
            self.state.console_enabled.lock().unwrap().insert(key);
        }

        let entries: Vec<ConsoleEntry> = self
            .state
            .console_buffers
            .lock()
            .unwrap()
            .get(&key)
            .map(|buffer| {
                let skip = buffer.len().saturating_sub(limit);
                buffer.iter().skip(skip).cloned().collect()
            })
            .unwrap_or_default();
        Ok(json!({ "entries": entries }))
    }

    /// M3 raw-CDP escape hatch: run one CDP method under FullAccess policy.
    /// Consent gating (desktop full-CDP enablement, per-origin approval) lives
    /// in the sidecar wrapper; this crate only enforces the policy deny-list.
    async fn cdp_raw(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        if tab_id == 0 {
            return Err(tool_err("invalid 'tabId' (expected a positive integer)"));
        }
        let method = input
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| tool_err("missing or invalid 'method' (expected a string)"))?;
        if !is_valid_cdp_method_name(method) {
            return Err(tool_err(format!(
                "invalid 'method' (expected '<Domain>.<method>', e.g. \"Runtime.evaluate\"): {method}"
            )));
        }
        let params = input.get("params").cloned().unwrap_or(Value::Null);

        self.ensure_attached(backend, tab_id).await?;
        check_cdp_allowed_with_mode(CdpPolicyMode::FullAccess, method, &params)
            .map_err(|e| tool_err(e.to_string()))?;
        let result = self.execute_cdp(backend, tab_id, method, params).await?;

        let serialized = result.to_string();
        if let Some(truncated) = truncate_cdp_raw_output(&serialized) {
            Ok(json!({ "result": truncated, "truncated": true }))
        } else {
            Ok(json!({ "result": result }))
        }
    }
}

/// `browser_cdp_raw` accepts only `<Domain>.<method>` CDP names matching
/// `^[A-Z][A-Za-z]+\.[A-Za-z]+$`.
fn is_valid_cdp_method_name(method: &str) -> bool {
    let Some((domain, name)) = method.split_once('.') else {
        return false;
    };
    let mut chars = domain.chars();
    let valid_domain = matches!(chars.next(), Some(c) if c.is_ascii_uppercase())
        && matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphabetic());
    let valid_name = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphabetic());
    valid_domain && valid_name
}

/// Cap a serialized `browser_cdp_raw` result at [`CDP_RAW_MAX_OUTPUT_CHARS`],
/// returning the truncated string (with marker) or `None` when it fits.
fn truncate_cdp_raw_output(serialized: &str) -> Option<String> {
    if serialized.len() <= CDP_RAW_MAX_OUTPUT_CHARS {
        return None;
    }
    let mut end = CDP_RAW_MAX_OUTPUT_CHARS;
    while !serialized.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!(
        "{}\n… [truncated at {CDP_RAW_MAX_OUTPUT_CHARS} chars]",
        &serialized[..end]
    ))
}

pub(crate) fn required_tab_id(input: &Value) -> CoreResult<u64> {
    input
        .get("tabId")
        .and_then(Value::as_u64)
        .ok_or_else(|| tool_err("missing or invalid 'tabId' (expected a number)"))
}

/// Replace snapshot-plan placeholders with the values learned from earlier
/// steps.
fn substitute_placeholders(params: &Value, frame_id: &str, context_id: u64) -> Value {
    match params {
        Value::String(s) if s == PLACEHOLDER_FRAME_ID => Value::String(frame_id.to_string()),
        Value::String(s) if s == PLACEHOLDER_CONTEXT_ID => json!(context_id),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| substitute_placeholders(v, frame_id, context_id))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), substitute_placeholders(v, frame_id, context_id)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[async_trait]
impl<E: BridgeEndpoint> ToolHost for BrowserToolHost<E> {
    fn list_tools(&self) -> Vec<String> {
        vec![
            TOOL_LIST_TABS.to_string(),
            TOOL_SNAPSHOT.to_string(),
            TOOL_SCREENSHOT.to_string(),
            TOOL_CONSOLE_LOGS.to_string(),
            TOOL_NAVIGATE.to_string(),
            TOOL_CLICK.to_string(),
            TOOL_TYPE.to_string(),
            TOOL_SCROLL.to_string(),
            TOOL_NEW_TAB.to_string(),
            TOOL_CLAIM_TAB.to_string(),
            TOOL_MARK_TAB.to_string(),
            TOOL_CDP_RAW.to_string(),
            crate::facade::TOOL_READ.to_string(),
            crate::facade::TOOL_WRITE.to_string(),
            crate::facade::TOOL_CDP.to_string(),
        ]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        // The default ToolHost catalog requests one definition per advertised
        // name. Build the static browser schemas only once across those lookups.
        static METADATA: LazyLock<Vec<Value>> = LazyLock::new(super::list_tool_metadata);
        let item = METADATA.iter().find(|entry| entry["name"] == name)?;
        Some(ToolDefinition::new(
            name,
            item["description"].as_str()?,
            item.get("inputSchema")?.clone(),
        ))
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let input: Value = if input_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(input_json)
                .map_err(|e| tool_err(format!("invalid tool input json: {e}")))?
        };
        let input = self.bind_input(tool, &input).await?;
        let navigation = self.auth_guard(tool, &input)?;
        let output = match tool {
            TOOL_LIST_TABS => self.list_tabs(&input).await?,
            TOOL_SNAPSHOT => self.snapshot(&input).await?,
            TOOL_SCREENSHOT => self.screenshot(&input).await?,
            TOOL_CONSOLE_LOGS => self.console_logs(&input).await?,
            TOOL_NAVIGATE => self.navigate(&input).await?,
            TOOL_CLICK => self.click(&input).await?,
            TOOL_TYPE => self.type_text(&input).await?,
            TOOL_SCROLL => self.scroll(&input).await?,
            TOOL_NEW_TAB => self.new_tab(&input).await?,
            TOOL_CLAIM_TAB => self.claim_tab(&input).await?,
            TOOL_MARK_TAB => self.mark_tab(&input).await?,
            TOOL_CDP_RAW => self.cdp_raw(&input).await?,
            crate::facade::TOOL_READ | crate::facade::TOOL_WRITE | crate::facade::TOOL_CDP => {
                self.facade_operation(tool, &input).await?
            }
            other => return Err(tool_err(format!("unknown browser tool: {other}"))),
        };
        if let Some((backend, tab, previous)) = navigation {
            self.auth_after_navigation(backend, tab, &previous).await?;
        }
        Ok(output.to_string())
    }
}
