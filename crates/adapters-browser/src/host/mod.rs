//! [`ToolHost`] implementation exposing browser tools over the extension bridge.
//!
//! [`BrowserToolHost`] wraps any [`BridgeEndpoint`] (the real
//! [`BridgeWsClient`](crate::ws_client::BridgeWsClient), or a mock in tests)
//! and exposes read-only tools plus M2 mutation tools to the agent engine:
//!
//! | tool | bridge/CDP calls | output |
//! |---|---|---|
//! | `browser_list_tabs` | `getTabs` | `{tabs: [...]}` |
//! | `browser_snapshot` | `attach` → snapshot CDP sequence (cached isolated world) | `{snapshot, truncated}` |
//! | `browser_screenshot` | `attach` → `Page.captureScreenshot` | `{mimeType, dataBase64, width, height}` |
//! | `browser_console_logs` | `attach` → `Runtime/Log.enable` → ring buffer | `{entries: [...]}` |
//! | `browser_navigate` / `browser_click` / `browser_type` / `browser_scroll` | see [`crate::actions`] | compact JSON |
//! | `browser_new_tab` / `browser_claim_tab` / `browser_mark_tab` | tab-group bridge methods + leases | compact JSON |
//! | `browser_cdp_raw` | `attach` → full-access policy check → `executeCdp` | `{result}` (capped at 4000 chars) |
//!
//! Console events are collected continuously from `onCDPEvent` notifications
//! into a per-tab ring buffer (capacity 500) by a background feeder task. The
//! same feeder invalidates the isolated-world cache on navigation/context
//! teardown (see [`crate::actions`]).
//!
//! Every tool accepts an optional `backend` input (`"chrome"` | `"iab"`,
//! default chrome): chrome calls go through [`BridgeEndpoint::request`], iab
//! calls through [`BridgeEndpoint::request_on`], and all per-tab host state
//! (attach memos, world cache, console buffers, URL cache, leases) is keyed
//! by `(backend, tabId)`.

mod metadata;
mod state;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
mod tools;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use agistack_core::ports::{CoreError, CoreResult};

pub use crate::browser_identity::browser_family;
pub(crate) use crate::browser_identity::Backend;
use crate::protocol::{
    BridgeNotification, LeaseOrigin, TabMark, METHOD_ATTACH, METHOD_EXECUTE_CDP, METHOD_GET_TABS,
    METHOD_MOVE_MOUSE, METHOD_TURN_ENDED,
};
use crate::snapshot::SNAPSHOT_WORLD_NAME;

pub use metadata::list_tool_metadata;
pub(crate) use state::{HostState, TabLease};
pub(crate) use tools::required_tab_id;

/// Registered tool names (exact — the agent engine matches on these strings).
pub const TOOL_LIST_TABS: &str = "browser_list_tabs";
pub const TOOL_SNAPSHOT: &str = "browser_snapshot";
pub const TOOL_SCREENSHOT: &str = "browser_screenshot";
pub const TOOL_CONSOLE_LOGS: &str = "browser_console_logs";
pub const TOOL_CDP_RAW: &str = "browser_cdp_raw";

pub(crate) fn tool_err(message: impl Into<String>) -> CoreError {
    CoreError::Tool(message.into())
}

/// The bridge surface the host needs: request/response plus a notification
/// stream. Implemented by
/// [`BridgeWsClient`](crate::ws_client::BridgeWsClient) in production.
#[async_trait]
pub trait BridgeEndpoint: Send + Sync + 'static {
    /// Issue one bridge request, returning the JSON-RPC `result` payload.
    async fn request(&self, method: &str, params: Value) -> CoreResult<Value>;
    /// Issue one bridge request against a named non-default backend (e.g.
    /// `"iab"`). The default implementation supports Chrome only.
    /// Multi-backend endpoints override it.
    async fn request_on(&self, backend: &str, method: &str, params: Value) -> CoreResult<Value> {
        if matches!(backend, "chrome" | "chrome-extension") {
            self.request(method, params).await
        } else {
            Err(tool_err(format!("unsupported backend: {backend}")))
        }
    }
    /// Resolve a family alias once, before authorization. Production endpoints
    /// return an opaque connection identity and reject missing/ambiguous aliases.
    async fn resolve_browser(&self, selector: &str) -> CoreResult<String> {
        Backend::parse(selector).map(|backend| backend.as_str())
    }
    /// Select from the current inventory using an explicit identity or default.
    async fn select_browser(&self, options: &Value) -> CoreResult<Value> {
        crate::browser_selection::select_browser(&self.browsers().await?, "iab", options)
    }
    fn scoped_browsers(&self) -> Option<Value> {
        None
    }
    /// Connected browser instances. Single-provider transports keep their legacy
    /// family identity; the desktop bridge overrides this with scoped identities.
    async fn browsers(&self) -> CoreResult<Value> {
        if let Some(browsers) = self.scoped_browsers() {
            return Ok(browsers);
        }
        let mut browsers = Vec::new();
        for backend in [Backend::Chrome, Backend::Edge, Backend::Iab] {
            let result = if backend == Backend::Chrome {
                self.request("getTabs", json!({})).await
            } else {
                self.request_on(&backend.wire_name(), "getTabs", json!({}))
                    .await
            };
            match result {
                Ok(_) => browsers.push(json!({"id":backend.as_str(),"type":backend.family(),"backend":backend.family()})),
                Err(error) if error.to_string().contains("is not connected") || error.to_string().contains("unsupported backend") => {},
                Err(error) => return Err(error),
            }
        }
        Ok(json!(browsers))
    }
    /// Subscribe to extension notifications (`onCDPEvent` / `onCDPDetach`).
    fn subscribe_notifications(&self) -> broadcast::Receiver<BridgeNotification>;
}

/// Extract the optional `backend` tool input (`"chrome"` | `"iab"`, default
/// chrome); any other value is a tool error.
pub(crate) fn backend_of(input: &Value) -> CoreResult<Backend> {
    match input.get("backend") {
        None | Some(Value::Null) => Ok(Backend::Chrome),
        Some(Value::String(s)) => Backend::parse(s),
        Some(_) => Err(tool_err(
            "invalid 'backend' (expected \"chrome\" or \"iab\")",
        )),
    }
}

#[async_trait]
impl BridgeEndpoint for crate::ws_client::BridgeWsClient {
    // A direct WebSocket has a single Chrome transport. Do not probe IAB
    // when aggregating tabs, or silently reroute an explicit IAB request.
    fn scoped_browsers(&self) -> Option<Value> {
        Some(json!([{"id":"chrome","type":"chrome","backend":"chrome"}]))
    }

    async fn request(&self, method: &str, params: Value) -> CoreResult<Value> {
        self.request(method, params).await
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<BridgeNotification> {
        self.subscribe_notifications()
    }
}

/// A [`ToolHost`] exposing the browser tools over a bridge endpoint.
pub struct BrowserToolHost<E: BridgeEndpoint> {
    pub(crate) endpoint: Arc<E>,
    pub(crate) state: Arc<HostState>,
}

impl<E: BridgeEndpoint> BrowserToolHost<E> {
    /// Create the host and spawn the console-notification feeder task.
    pub fn new(endpoint: E) -> Self {
        let endpoint = Arc::new(endpoint);
        let state = Arc::new(HostState {
            input_states: Mutex::new(HashMap::new()),
            attached: Mutex::new(HashSet::new()),
            console_enabled: Mutex::new(HashSet::new()),
            console_buffers: Mutex::new(HashMap::new()),
            facade_events: Mutex::new(HashMap::new()),
            facade_artifacts: Mutex::new(crate::facade_artifacts::ArtifactState::default()),
            facade_sessions: Mutex::new(HashMap::new()),
            browser_auth: Mutex::new(HashMap::new()),
            worlds: Mutex::new(HashMap::new()),
            page_enabled: Mutex::new(HashSet::new()),
            tab_urls: Mutex::new(HashMap::new()),
            leases: Mutex::new(HashMap::new()),
        });
        let mut notifications = endpoint.subscribe_notifications();
        let feeder_state = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                match notifications.recv().await {
                    Ok(notification) => feeder_state.handle_notification(&notification),
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!("browser console feeder lagged, dropped {skipped} events");
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        Self { endpoint, state }
    }

    /// Route one bridge request to a backend: chrome goes through the
    /// default `request`, every other backend through `request_on`.
    pub(crate) async fn backend_request(
        &self,
        backend: Backend,
        method: &str,
        mut params: Value,
    ) -> CoreResult<Value> {
        let _input_lock = self
            .serialize_input_request(backend, method, &params)
            .await?;
        if matches!(backend.family(), "iab" | "dot") {
            crate::caller::attach(&mut params);
            // Persistent handles re-claim on first use in a fresh turn. Remember
            // every tab-bound request so cleanup also covers read-only re-use.
            if let (Some(caller), Some(tab_id)) =
                (crate::caller::current(), params["tabId"].as_u64())
            {
                self.record_lease(&caller.turn_id, backend, tab_id, LeaseOrigin::User);
            }
        }
        match backend {
            Backend::Chrome => self.endpoint.request(method, params).await,
            Backend::Iab
            | Backend::Dot
            | Backend::Edge
            | Backend::Cdp
            | Backend::Instance { .. } => {
                self.endpoint
                    .request_on(&backend.wire_name(), method, params)
                    .await
            }
        }
    }

    /// Pin the target before looking up its URL or requesting permission. A
    /// connection replacement must fail rather than select another profile.
    pub async fn bind_input(&self, tool: &str, input: &Value) -> CoreResult<Value> {
        if matches!(
            input["operation"].as_str(),
            Some("browsers.list" | "browsers.resolve")
        ) || (tool == TOOL_LIST_TABS && input.get("backend").is_none())
        {
            return Ok(input.clone());
        }
        let mut bound = input.clone();
        let object = bound
            .as_object_mut()
            .ok_or_else(|| tool_err("browser input must be an object"))?;
        let selector = match object.get("browserId").or_else(|| object.get("backend")) {
            None | Some(Value::Null) => "chrome",
            Some(Value::String(selector)) => selector.as_str(),
            Some(_) => return Err(tool_err("invalid browser selector")),
        };
        let identity = self.endpoint.resolve_browser(selector).await?;
        Backend::parse(&identity)?;
        object.insert("backend".into(), json!(identity));
        if object.contains_key("browserId") {
            object.insert("browserId".into(), json!(identity));
        }
        Ok(bound)
    }

    /// Send `attach` for `tab_id` unless already attached.
    pub(crate) async fn ensure_attached(&self, backend: Backend, tab_id: u64) -> CoreResult<()> {
        // IAB and Dot share native pages across callers. Even a cached read
        // must revalidate the current claim before exposing cached page data.
        if !matches!(backend.family(), "iab" | "dot")
            && self
                .state
                .attached
                .lock()
                .unwrap()
                .contains(&(backend, tab_id))
        {
            return Ok(());
        }
        self.backend_request(backend, METHOD_ATTACH, json!({ "tabId": tab_id }))
            .await?;
        self.state
            .attached
            .lock()
            .unwrap()
            .insert((backend, tab_id));
        Ok(())
    }

    /// Run one CDP command on an attached tab, returning the CDP response
    /// body (the `result` field of the `executeCdp` result).
    pub(crate) async fn execute_cdp(
        &self,
        backend: Backend,
        tab_id: u64,
        method: &str,
        params: Value,
    ) -> CoreResult<Value> {
        let response = self
            .backend_request(
                backend,
                METHOD_EXECUTE_CDP,
                json!({ "tabId": tab_id, "method": method, "params": params }),
            )
            .await?;
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Get or create the cached isolated world for the tab's main frame,
    /// returning `(frameId, executionContextId)`. The world persists across
    /// calls so the snapshot's `window.__agistackSnapshotRefs` stash stays
    /// resolvable by the action tools; the notification feeder invalidates
    /// the cache on context/navigation teardown.
    pub(crate) async fn world_context(
        &self,
        backend: Backend,
        tab_id: u64,
    ) -> CoreResult<(String, u64)> {
        self.ensure_attached(backend, tab_id).await?;
        let tree = self
            .execute_cdp(backend, tab_id, "Page.getFrameTree", json!({}))
            .await?;
        let frame_id = tree
            .pointer("/frameTree/frame/id")
            .and_then(Value::as_str)
            .ok_or_else(|| tool_err("Page.getFrameTree returned no main frame id"))?
            .to_string();

        let key = (backend, tab_id, frame_id.clone());
        if let Some(&context_id) = self.state.worlds.lock().unwrap().get(&key) {
            return Ok((frame_id, context_id));
        }
        let world = self
            .execute_cdp(
                backend,
                tab_id,
                "Page.createIsolatedWorld",
                json!({
                    "frameId": frame_id,
                    "worldName": SNAPSHOT_WORLD_NAME,
                    "grantUniveralAccess": true,
                }),
            )
            .await?;
        let context_id = world
            .get("executionContextId")
            .and_then(Value::as_u64)
            .ok_or_else(|| tool_err("Page.createIsolatedWorld returned no executionContextId"))?;
        self.state.worlds.lock().unwrap().insert(key, context_id);
        Ok((frame_id, context_id))
    }

    /// Record (or refresh) a tab lease for `run_id`.
    pub(crate) fn record_lease(
        &self,
        run_id: &str,
        backend: Backend,
        tab_id: u64,
        origin: LeaseOrigin,
    ) {
        let mut leases = self.state.leases.lock().unwrap();
        let run = leases.entry(run_id.to_string()).or_default();
        if let Some(existing) = run
            .iter_mut()
            .find(|l| l.backend == backend && l.tab_id == tab_id)
        {
            // Binding a freshly created tab must not turn it into a user tab.
            if origin == LeaseOrigin::Agent {
                existing.origin = origin;
            }
            return;
        }
        run.push(TabLease {
            backend,
            tab_id,
            origin,
            mark: None,
        });
    }

    /// Set the end-of-turn mark on the lease for `tab_id` (scoped to
    /// `run_id` when given). Returns false when no lease covers the tab.
    pub(crate) fn mark_lease(
        &self,
        run_id: Option<&str>,
        backend: Backend,
        tab_id: u64,
        mark: TabMark,
    ) -> bool {
        let mut leases = self.state.leases.lock().unwrap();
        let found = match run_id {
            Some(run_id) => leases.get_mut(run_id).and_then(|run| {
                run.iter_mut()
                    .find(|l| l.backend == backend && l.tab_id == tab_id)
            }),
            None => leases
                .values_mut()
                .flat_map(|run| run.iter_mut())
                .find(|l| l.backend == backend && l.tab_id == tab_id),
        };
        match found {
            Some(lease) => {
                lease.mark = Some(mark);
                true
            }
            None => false,
        }
    }

    /// Remember the current URL of a tab (also fed by navigation events).
    pub(crate) fn set_tab_url(&self, backend: Backend, tab_id: u64, url: &str) {
        self.state
            .tab_urls
            .lock()
            .unwrap()
            .insert((backend, tab_id), url.to_string());
    }

    /// Move the virtual cursor over a chrome-backend tab. Kept for the
    /// sidecar consent wrapper; tool code calls
    /// [`BrowserToolHost::move_mouse_on`].
    pub async fn move_mouse(&self, tab_id: u64, x: f64, y: f64, wait_for_arrival: bool) {
        self.move_mouse_on(Backend::Chrome, tab_id, x, y, wait_for_arrival)
            .await;
    }

    /// Move the virtual cursor over a tab. The bridge handler always
    /// succeeds; any error (cursor invisible, overlay missing, bridge down)
    /// is swallowed so the cursor can never block a real action.
    pub(crate) async fn move_mouse_on(
        &self,
        backend: Backend,
        tab_id: u64,
        x: f64,
        y: f64,
        wait_for_arrival: bool,
    ) {
        let result = self
            .backend_request(
                backend,
                METHOD_MOVE_MOUSE,
                json!({
                    "tabId": tab_id,
                    "x": x,
                    "y": y,
                    "waitForArrival": wait_for_arrival,
                }),
            )
            .await;
        if let Err(e) = result {
            tracing::debug!(
                "moveMouse failed and was swallowed (backend {}, tab {tab_id}): {e}",
                backend.as_str()
            );
        }
    }

    /// End-of-turn cleanup for a run: ship the run's leases to the extension
    /// (`turnEnded` decides close/ungroup/keep per mark and origin), then
    /// drop the local lease state. Leases are grouped per backend — one
    /// `turnEnded` bridge call each. Bridge errors are tolerated — local
    /// state is cleaned up regardless. (Stage B's consent wrapper also drops
    /// any per-run cached consent here; M2 holds none.)
    pub async fn turn_ended(&self, run_id: &str) {
        if let Ok(mut sessions) = self.state.facade_sessions.lock() {
            sessions.retain(|(_, owner), _| owner != run_id);
        }
        let leases = self
            .state
            .leases
            .lock()
            .unwrap()
            .remove(run_id)
            .unwrap_or_default();
        if leases.is_empty() {
            return;
        }
        // Group by backend, preserving first-seen order.
        let mut by_backend: Vec<(Backend, Vec<Value>)> = Vec::new();
        for lease in &leases {
            let mut entry = json!({ "tabId": lease.tab_id, "origin": lease.origin });
            if let Some(mark) = lease.mark {
                entry["mark"] = json!(mark);
            }
            match by_backend
                .iter_mut()
                .find(|(backend, _)| *backend == lease.backend)
            {
                Some((_, payloads)) => payloads.push(entry),
                None => by_backend.push((lease.backend, vec![entry])),
            }
        }
        for (backend, payloads) in by_backend {
            let mut params = json!({ "leases": payloads });
            if matches!(backend.family(), "iab" | "dot") {
                params["turnId"] = json!(run_id);
            }
            if let Err(e) = self
                .backend_request(backend, METHOD_TURN_ENDED, params)
                .await
            {
                tracing::warn!(
                    "turnEnded bridge request failed (run {run_id}, backend {}); \
                     local state already cleaned: {e}",
                    backend.as_str()
                );
            }
        }
    }

    /// Current URL of a chrome-backend tab for the origin-consent wrapper
    /// (Stage B). Delegates to [`BrowserToolHost::current_url_on`].
    pub async fn current_url(&self, tab_id: i64) -> CoreResult<String> {
        self.current_url_on(Backend::Chrome, tab_id).await
    }

    /// Resolve the exact backend's live URL for an authorization decision.
    /// Inventory is refreshed because a user navigation can precede debugger events.
    pub async fn current_url_for_input(&self, input: &Value, tab_id: i64) -> CoreResult<String> {
        let backend = backend_of(input)?;
        if tab_id <= 0 {
            return Err(tool_err("tab id must be a positive integer"));
        }
        let method = if matches!(backend.family(), "iab" | "dot") {
            "getUserTabs"
        } else {
            METHOD_GET_TABS
        };
        let result = self.backend_request(backend, method, json!({})).await?;
        let url = result
            .get("tabs")
            .and_then(Value::as_array)
            .and_then(|tabs| {
                tabs.iter()
                    .find(|tab| tab.get("tabId").and_then(Value::as_i64) == Some(tab_id))
            })
            .and_then(|tab| tab.get("url"))
            .and_then(Value::as_str)
            .ok_or_else(|| tool_err(format!("tab {tab_id} not found on {}", backend.as_str())))?;
        self.set_tab_url(backend, tab_id as u64, url);
        Ok(url.to_owned())
    }

    /// Current URL of a tab on one backend. Uses the cheapest available
    /// source: the navigate/event-tracked URL cache, falling back to a
    /// bridge `getTabs` lookup.
    pub(crate) async fn current_url_on(&self, backend: Backend, tab_id: i64) -> CoreResult<String> {
        if tab_id < 0 {
            return Err(tool_err(format!("invalid tab id: {tab_id}")));
        }
        let tab_id = tab_id as u64;
        if let Some(url) = self.state.tab_urls.lock().unwrap().get(&(backend, tab_id)) {
            return Ok(url.clone());
        }
        let tabs = self
            .backend_request(
                backend,
                if matches!(backend.family(), "iab" | "dot") {
                    "getUserTabs"
                } else {
                    METHOD_GET_TABS
                },
                json!({}),
            )
            .await?;
        let url = tabs
            .get("tabs")
            .and_then(Value::as_array)
            .and_then(|tabs| {
                tabs.iter()
                    .find(|t| t.get("tabId").and_then(Value::as_u64) == Some(tab_id))
            })
            .and_then(|t| t.get("url"))
            .and_then(Value::as_str)
            .ok_or_else(|| tool_err(format!("tab {tab_id} not found")))?;
        self.set_tab_url(backend, tab_id, url);
        Ok(url.to_string())
    }
}
