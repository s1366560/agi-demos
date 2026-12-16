//! M2 mutation tools: navigation, element actions, and tab leases.
//!
//! Seven tools are implemented here as methods on
//! [`BrowserToolHost`](crate::host::BrowserToolHost) (dispatch lives in
//! `host.rs`). They share three seams:
//!
//! - **Cached isolated world** — element refs (`e12` from `browser_snapshot`)
//!   resolve against the `window.__agistackSnapshotRefs` stash, which only
//!   survives because the host reuses one isolated world per tab frame
//!   ([`BrowserToolHost::world_context`]).
//! - **Virtual cursor** — `browser_click` awaits `moveMouse` before the real
//!   `Input.dispatchMouseEvent` sequence; all cursor errors are swallowed so
//!   the cursor can never block an action.
//! - **Tab leases** — `browser_new_tab` / `browser_claim_tab` /
//!   `browser_mark_tab` maintain a per-run lease registry; the run wrapper
//!   calls [`BrowserToolHost::turn_ended`] to ship the leases to the
//!   extension (`turnEnded`) and drop them locally.
//!
//! All tools are `ToolEffect::Mutate` (registration in the sidecar is a
//! separate workstream; the metadata in `host.rs` marks them "mutating").
//! Outputs are kept compact (fields clipped, no pretty-printing) and stay
//! well under the 2000-char budget.

mod helpers;
mod keys;
#[cfg(test)]
mod tests_common;
#[cfg(test)]
mod tests_interaction;
#[cfg(test)]
mod tests_navigation;

use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::broadcast;

use agistack_core::ports::CoreResult;

use crate::host::{
    backend_of, required_tab_id, tool_err, Backend, BridgeEndpoint, BrowserToolHost,
};
use crate::protocol::{
    BridgeNotification, LeaseOrigin, OnCdpEventParams, TabMark, METHOD_ASSIGN_TAB,
    METHOD_CREATE_TAB, METHOD_ENSURE_TAB_GROUP, NOTIFY_ON_CDP_EVENT,
};
use helpers::{
    bad_ref_err, clip, is_browser_internal_url, required_ref, required_str, stale_ref_output,
    valid_ref, validate_navigable_url,
};
use keys::{key_events_for_text, TypeMode};

/// Registered tool names (exact — the agent engine matches on these strings).
pub const TOOL_NAVIGATE: &str = "browser_navigate";
pub const TOOL_CLICK: &str = "browser_click";
pub const TOOL_TYPE: &str = "browser_type";
pub const TOOL_SCROLL: &str = "browser_scroll";
pub const TOOL_NEW_TAB: &str = "browser_new_tab";
pub const TOOL_CLAIM_TAB: &str = "browser_claim_tab";
pub const TOOL_MARK_TAB: &str = "browser_mark_tab";

/// Cap on waiting for `Page.loadEventFired` after `Page.navigate`.
const LOAD_EVENT_TIMEOUT: Duration = Duration::from_secs(15);
/// Clip for free-text output fields (url, title) so tool results stay far
/// below the 2000-char budget.
const MAX_FIELD_CHARS: usize = 500;
/// Tab-group title for agent-created tabs (one group per run).
const AGENT_GROUP_TITLE: &str = "AGI Stack Agent";
/// Group key used when the run wrapper did not inject `_run_id`.
const DEFAULT_GROUP_KEY: &str = "default";

/// Scroll the element into view and report its viewport rect (CSS px).
const SCROLL_INTO_VIEW_RECT_FN: &str = "function () {\
     this.scrollIntoView({ block: 'center' });\
     var r = this.getBoundingClientRect();\
     return { x: r.x, y: r.y, width: r.width, height: r.height };\
 }";
/// Focus the element.
const FOCUS_FN: &str = "function () { this.focus(); }";
/// Clear an input/textarea/contenteditable and notify the page.
const CLEAR_FN: &str = "function () {\
     if ('value' in this) { this.value = ''; }\
     else if (this.isContentEditable) { this.textContent = ''; }\
     this.dispatchEvent(new Event('input', { bubbles: true }));\
 }";

impl<E: BridgeEndpoint> BrowserToolHost<E> {
    /// `browser_navigate {tabId, url} → {url, title}`.
    pub(crate) async fn navigate(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let url = required_str(input, "url")?;
        validate_navigable_url(url)?;

        self.ensure_attached(backend, tab_id).await?;
        self.ensure_page_enabled(backend, tab_id).await?;
        // Subscribe *before* navigating so a fast load event cannot be missed.
        let mut load_events = self.endpoint.subscribe_notifications();
        self.execute_cdp(backend, tab_id, "Page.navigate", json!({ "url": url }))
            .await?;
        self.wait_for_load_event(backend, tab_id, &mut load_events)
            .await;

        let (_frame_id, context_id) = self.world_context(backend, tab_id).await?;
        let cdp = self
            .execute_cdp(
                backend,
                tab_id,
                "Runtime.evaluate",
                json!({
                    "expression": "document.title",
                    "returnByValue": true,
                    "contextId": context_id,
                }),
            )
            .await?;
        let title = cdp
            .pointer("/result/value")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.set_tab_url(backend, tab_id, url);
        Ok(json!({
            "url": clip(url, MAX_FIELD_CHARS),
            "title": clip(title, MAX_FIELD_CHARS),
        }))
    }

    /// `browser_click {tabId, ref} → {clicked, x, y}`.
    pub(crate) async fn click(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let ref_ = required_ref(input)?;
        let Some(object_id) = self.resolve_ref_object(backend, tab_id, ref_).await? else {
            return Ok(stale_ref_output(ref_));
        };
        let (x, y) = self.element_center(backend, tab_id, &object_id).await?;

        // Cursor first (errors swallowed inside), then the real click.
        self.move_mouse_on(backend, tab_id, x, y, true).await;
        let sequence = [
            json!({ "type": "mouseMoved", "x": x, "y": y }),
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        ];
        for params in sequence {
            self.execute_cdp(backend, tab_id, "Input.dispatchMouseEvent", params)
                .await?;
        }
        Ok(json!({ "clicked": true, "x": x, "y": y }))
    }

    /// `browser_type {tabId, ref, text, mode?, clear?, pressEnter?} → {typed}`.
    pub(crate) async fn type_text(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let ref_ = required_ref(input)?;
        let text = input
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| tool_err("missing or invalid 'text' (expected a string)"))?;
        let mode = match input.get("mode").and_then(Value::as_str) {
            None | Some("insert") => TypeMode::Insert,
            Some("keys") => TypeMode::Keys,
            Some(other) => {
                return Err(tool_err(format!(
                    "invalid 'mode': {other:?} (expected \"insert\" or \"keys\")"
                )))
            }
        };
        let clear = input.get("clear").and_then(Value::as_bool).unwrap_or(false);
        let press_enter = input
            .get("pressEnter")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let Some(object_id) = self.resolve_ref_object(backend, tab_id, ref_).await? else {
            return Ok(stale_ref_output(ref_));
        };
        self.call_on_element(backend, tab_id, &object_id, FOCUS_FN)
            .await?;
        if clear {
            self.call_on_element(backend, tab_id, &object_id, CLEAR_FN)
                .await?;
        }
        match mode {
            TypeMode::Insert => {
                self.execute_cdp(backend, tab_id, "Input.insertText", json!({ "text": text }))
                    .await?;
            }
            TypeMode::Keys => {
                // Resolved up front so an unmappable char fails before any
                // key event is dispatched.
                for params in key_events_for_text(text)? {
                    self.execute_cdp(backend, tab_id, "Input.dispatchKeyEvent", params)
                        .await?;
                }
            }
        }
        if press_enter {
            for event_type in ["rawKeyDown", "keyUp"] {
                self.execute_cdp(
                    backend,
                    tab_id,
                    "Input.dispatchKeyEvent",
                    json!({
                        "type": event_type,
                        "windowsVirtualKeyCode": 13,
                        "key": "Enter",
                        "code": "Enter",
                    }),
                )
                .await?;
            }
        }
        Ok(json!({ "typed": text.chars().count() }))
    }

    /// `browser_scroll {tabId, ref?, deltaY} → {scrolled: deltaY}`.
    pub(crate) async fn scroll(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let delta_y = input
            .get("deltaY")
            .and_then(Value::as_f64)
            .ok_or_else(|| tool_err("missing or invalid 'deltaY' (expected a number)"))?;

        let (x, y) = match input.get("ref").and_then(Value::as_str) {
            Some(ref_) => {
                if !valid_ref(ref_) {
                    return Err(bad_ref_err(ref_));
                }
                match self.resolve_ref_object(backend, tab_id, ref_).await? {
                    Some(object_id) => self.element_center(backend, tab_id, &object_id).await?,
                    None => return Ok(stale_ref_output(ref_)),
                }
            }
            None => self.viewport_center(backend, tab_id).await?,
        };
        self.execute_cdp(
            backend,
            tab_id,
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": delta_y }),
        )
        .await?;
        Ok(json!({ "scrolled": delta_y }))
    }

    /// `browser_new_tab {url?, activate?=false} → {tabId, groupId}`.
    pub(crate) async fn new_tab(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let url = input.get("url").and_then(Value::as_str);
        if let Some(url) = url {
            validate_navigable_url(url)?;
        }
        let activate = input
            .get("activate")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let run_id = run_id_of(input).unwrap_or(DEFAULT_GROUP_KEY);
        let session_name = input
            .get("sessionName")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                self.state
                    .facade_sessions
                    .lock()
                    .ok()?
                    .get(&(backend, run_id.to_string()))
                    .cloned()
            })
            .unwrap_or_else(|| AGENT_GROUP_TITLE.to_string());
        crate::facade::validate_session_name(&session_name)?;

        let mut params = json!({ "active": activate });
        if let Some(url) = url {
            params["url"] = json!(url);
        }
        let created = self
            .backend_request(backend, METHOD_CREATE_TAB, params)
            .await?;
        let tab_id = created
            .get("tabId")
            .and_then(Value::as_u64)
            .ok_or_else(|| tool_err("createTab returned no tabId"))?;

        let group = self
            .backend_request(
                backend,
                METHOD_ENSURE_TAB_GROUP,
                json!({ "key": run_id, "title": session_name }),
            )
            .await?;
        let group_id = group
            .get("groupId")
            .and_then(Value::as_u64)
            .ok_or_else(|| tool_err("ensureTabGroup returned no groupId"))?;
        self.backend_request(
            backend,
            METHOD_ASSIGN_TAB,
            json!({ "tabId": tab_id, "groupId": group_id }),
        )
        .await?;

        self.record_lease(run_id, backend, tab_id, LeaseOrigin::Agent);
        if let Some(url) = url {
            self.set_tab_url(backend, tab_id, url);
        }
        Ok(json!({ "tabId": tab_id, "groupId": group_id }))
    }

    /// `browser_claim_tab {tabId} → {tabId}` — user-origin lease, no grouping.
    pub(crate) async fn claim_tab(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let url = self.current_url_on(backend, tab_id as i64).await?;
        if is_browser_internal_url(&url) {
            return Err(tool_err(format!(
                "refusing to claim browser-internal tab {tab_id} ({url})"
            )));
        }
        let run_id = run_id_of(input).unwrap_or(DEFAULT_GROUP_KEY);
        if matches!(backend.family(), "iab" | "dot") {
            self.backend_request(backend, "claimUserTab", json!({"tabId":tab_id}))
                .await?;
        }
        self.record_lease(run_id, backend, tab_id, LeaseOrigin::User);
        Ok(json!({ "tabId": tab_id }))
    }

    /// `browser_mark_tab {tabId, mark} → {tabId, mark}`.
    pub(crate) async fn mark_tab(&self, input: &Value) -> CoreResult<Value> {
        let backend = backend_of(input)?;
        let tab_id = required_tab_id(input)?;
        let mark = match required_str(input, "mark")? {
            "handoff" => TabMark::Handoff,
            "deliverable" => TabMark::Deliverable,
            other => {
                return Err(tool_err(format!(
                    "invalid 'mark': {other:?} (expected \"handoff\" or \"deliverable\")"
                )))
            }
        };
        if !self.mark_lease(run_id_of(input), backend, tab_id, mark) {
            return Err(tool_err(format!(
                "no lease for tab {tab_id}; call browser_new_tab or browser_claim_tab first"
            )));
        }
        if matches!(backend.family(), "iab" | "dot") {
            self.backend_request(backend, "markTab", json!({"tabId":tab_id,"mark":mark}))
                .await?;
        }
        Ok(json!({ "tabId": tab_id, "mark": mark }))
    }

    /// Send `Page.enable` once per tab (load/navigation events).
    pub(crate) async fn ensure_page_enabled(
        &self,
        backend: Backend,
        tab_id: u64,
    ) -> CoreResult<()> {
        if self
            .state
            .page_enabled
            .lock()
            .unwrap()
            .contains(&(backend, tab_id))
        {
            return Ok(());
        }
        self.execute_cdp(backend, tab_id, "Page.enable", json!({}))
            .await?;
        self.state
            .page_enabled
            .lock()
            .unwrap()
            .insert((backend, tab_id));
        Ok(())
    }

    /// Wait for the tab's `Page.loadEventFired`, capped at
    /// [`LOAD_EVENT_TIMEOUT`]; a timeout is logged and treated as success
    /// (some navigations never fire a load event).
    async fn wait_for_load_event(
        &self,
        backend: Backend,
        tab_id: u64,
        events: &mut broadcast::Receiver<BridgeNotification>,
    ) {
        let wait = async {
            loop {
                match events.recv().await {
                    Ok(notification) => {
                        if notification.method != NOTIFY_ON_CDP_EVENT {
                            continue;
                        }
                        let Ok(event) =
                            serde_json::from_value::<OnCdpEventParams>(notification.params)
                        else {
                            continue;
                        };
                        if crate::host::Backend::from_wire(event.backend.as_deref()) == backend
                            && event.tab_id == tab_id
                            && event.method == "Page.loadEventFired"
                        {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        };
        if tokio::time::timeout(LOAD_EVENT_TIMEOUT, wait)
            .await
            .is_err()
        {
            tracing::debug!("load event wait timed out for tab {tab_id}; continuing anyway");
        }
    }

    /// Resolve a snapshot ref (`e12`) to a CDP `objectId` inside the cached
    /// isolated world. `Ok(None)` means the stash is gone or the WeakRef
    /// deref'd to null — the caller turns that into a `stale_ref` tool
    /// *result* (recoverable by re-snapshotting), not an exception.
    async fn resolve_ref_object(
        &self,
        backend: Backend,
        tab_id: u64,
        ref_: &str,
    ) -> CoreResult<Option<String>> {
        let (_frame_id, context_id) = self.world_context(backend, tab_id).await?;
        let ref_literal = serde_json::to_string(ref_).unwrap_or_else(|_| "\"\"".to_string());
        let expression = format!(
            "(function () {{\
                 var refs = window.__agistackSnapshotRefs;\
                 if (!refs) return null;\
                 var entry = refs.get({ref_literal});\
                 if (!entry) return null;\
                 var el = (typeof entry.deref === 'function') ? entry.deref() : entry;\
                 return el || null;\
             }})();"
        );
        let cdp = self
            .execute_cdp(
                backend,
                tab_id,
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": false,
                    "contextId": context_id,
                }),
            )
            .await?;
        if let Some(exception) = cdp.get("exceptionDetails") {
            let detail = exception
                .pointer("/exception/description")
                .or_else(|| exception.pointer("/text"))
                .and_then(Value::as_str)
                .unwrap_or("ref lookup raised");
            return Err(tool_err(format!("ref lookup failed for {ref_}: {detail}")));
        }
        Ok(cdp
            .pointer("/result/objectId")
            .and_then(Value::as_str)
            .map(str::to_string))
    }

    /// Run a `Runtime.callFunctionOn` against a resolved element object.
    async fn call_on_element(
        &self,
        backend: Backend,
        tab_id: u64,
        object_id: &str,
        function_declaration: &str,
    ) -> CoreResult<Value> {
        let cdp = self
            .execute_cdp(
                backend,
                tab_id,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": function_declaration,
                    "returnByValue": true,
                }),
            )
            .await?;
        if let Some(exception) = cdp.get("exceptionDetails") {
            let detail = exception
                .pointer("/exception/description")
                .or_else(|| exception.pointer("/text"))
                .and_then(Value::as_str)
                .unwrap_or("element call raised");
            return Err(tool_err(format!("element call failed: {detail}")));
        }
        Ok(cdp)
    }

    /// Scroll the element into view and return its center point in viewport
    /// CSS px (the coordinate system of both `Input.*` and the cursor).
    async fn element_center(
        &self,
        backend: Backend,
        tab_id: u64,
        object_id: &str,
    ) -> CoreResult<(f64, f64)> {
        let cdp = self
            .call_on_element(backend, tab_id, object_id, SCROLL_INTO_VIEW_RECT_FN)
            .await?;
        let rect = cdp.pointer("/result/value").cloned().unwrap_or(Value::Null);
        let get = |key: &str| {
            rect.get(key).and_then(Value::as_f64).ok_or_else(|| {
                tool_err("element rect unavailable (callFunctionOn returned no rect)")
            })
        };
        Ok((
            get("x")? + get("width")? / 2.0,
            get("y")? + get("height")? / 2.0,
        ))
    }

    /// Center of the layout viewport in CSS px.
    async fn viewport_center(&self, backend: Backend, tab_id: u64) -> CoreResult<(f64, f64)> {
        self.ensure_attached(backend, tab_id).await?;
        let metrics = self
            .execute_cdp(backend, tab_id, "Page.getLayoutMetrics", json!({}))
            .await?;
        let viewport = metrics
            .get("cssLayoutViewport")
            .cloned()
            .unwrap_or(Value::Null);
        let width = viewport
            .get("clientWidth")
            .and_then(Value::as_f64)
            .ok_or_else(|| tool_err("Page.getLayoutMetrics returned no viewport size"))?;
        let height = viewport
            .get("clientHeight")
            .and_then(Value::as_f64)
            .ok_or_else(|| tool_err("Page.getLayoutMetrics returned no viewport size"))?;
        Ok((width / 2.0, height / 2.0))
    }
}

/// The `_run_id` the run wrapper injects into tool input for lease
/// bookkeeping; absent input is tolerated (`None`).
fn run_id_of(input: &Value) -> Option<&str> {
    input
        .get("_run_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}
