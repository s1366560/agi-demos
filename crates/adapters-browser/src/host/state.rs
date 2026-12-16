use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;

use crate::protocol::{
    BridgeNotification, LeaseOrigin, OnCdpDetachParams, OnCdpEventParams, TabMark,
    NOTIFY_ON_CDP_DETACH, NOTIFY_ON_CDP_EVENT,
};

use super::Backend;

pub(super) const CONSOLE_RING_CAPACITY: usize = 500;

/// One captured console entry.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ConsoleEntry {
    level: String,
    text: String,
    timestamp: f64,
}

/// One tab lease: a tab bound to a run until [`BrowserToolHost::turn_ended`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabLease {
    pub backend: Backend,
    pub tab_id: u64,
    pub origin: LeaseOrigin,
    pub mark: Option<TabMark>,
}

/// Mutable host state shared with the notification feeder task. Every
/// per-tab dimension is keyed by `(backend, tabId)`: the same tab id on two
/// backends refers to different tabs.
type InputStateMap =
    HashMap<(Backend, u64), Arc<tokio::sync::Mutex<crate::input_visibility::InputState>>>;

pub(crate) struct HostState {
    pub(crate) input_states: Mutex<InputStateMap>,
    /// Tabs we have already sent `attach` for (attach is idempotent, but the
    /// memo avoids a round trip per tool call).
    pub(crate) attached: Mutex<HashSet<(Backend, u64)>>,
    /// Tabs for which `Runtime.enable` + `Log.enable` were already sent.
    pub(crate) console_enabled: Mutex<HashSet<(Backend, u64)>>,
    /// Per-tab console ring buffers.
    pub(crate) console_buffers: Mutex<HashMap<(Backend, u64), VecDeque<ConsoleEntry>>>,
    pub(crate) facade_events: Mutex<HashMap<(Backend, u64), crate::facade_events::EventBuffer>>,
    pub(crate) facade_artifacts: Mutex<crate::facade_artifacts::ArtifactState>,
    pub(crate) facade_sessions: Mutex<HashMap<(Backend, String), String>>,
    pub(crate) browser_auth: Mutex<HashMap<(Backend, u64), crate::browser_auth::Protection>>,
    /// Isolated-world cache: `(backend, tabId, frameId)` →
    /// `executionContextId`. The world is created once and reused for
    /// snapshots and ref resolution (same-name `Page.createIsolatedWorld`
    /// calls do NOT reuse a world, so without this cache the
    /// `window.__agistackSnapshotRefs` stash is lost).
    pub(crate) worlds: Mutex<HashMap<(Backend, u64, String), u64>>,
    /// Tabs for which `Page.enable` was already sent (load/navigation events).
    pub(crate) page_enabled: Mutex<HashSet<(Backend, u64)>>,
    /// Last known URL per tab (set by `browser_navigate` and main-frame
    /// `Page.frameNavigated` events); backs [`BrowserToolHost::current_url`].
    pub(crate) tab_urls: Mutex<HashMap<(Backend, u64), String>>,
    /// Tab leases per run id, cleaned up by [`BrowserToolHost::turn_ended`].
    pub(crate) leases: Mutex<HashMap<String, Vec<TabLease>>>,
}

impl HostState {
    pub(super) fn handle_notification(&self, notification: &BridgeNotification) {
        match notification.method.as_str() {
            "onBrowserDisconnected" => {
                let Some(identity) = notification.params["backend"].as_str() else {
                    return;
                };
                let Ok(backend) = Backend::parse(identity) else {
                    return;
                };
                self.attached
                    .lock()
                    .unwrap()
                    .retain(|(owner, _)| *owner != backend);
                self.console_enabled
                    .lock()
                    .unwrap()
                    .retain(|(owner, _)| *owner != backend);
                self.page_enabled
                    .lock()
                    .unwrap()
                    .retain(|(owner, _)| *owner != backend);
                self.console_buffers
                    .lock()
                    .unwrap()
                    .retain(|(owner, _), _| *owner != backend);
                self.tab_urls
                    .lock()
                    .unwrap()
                    .retain(|(owner, _), _| *owner != backend);
                self.facade_events
                    .lock()
                    .unwrap()
                    .retain(|(owner, _), _| *owner != backend);
                self.browser_auth
                    .lock()
                    .unwrap()
                    .retain(|(owner, _), _| *owner != backend);
                self.input_states
                    .lock()
                    .unwrap()
                    .retain(|(owner, _), _| *owner != backend);
                self.worlds
                    .lock()
                    .unwrap()
                    .retain(|(owner, _, _), _| *owner != backend);
                self.facade_sessions
                    .lock()
                    .unwrap()
                    .retain(|(owner, _), _| *owner != backend);
                self.leases
                    .lock()
                    .unwrap()
                    .values_mut()
                    .for_each(|leases| leases.retain(|lease| lease.backend != backend));
            }
            NOTIFY_ON_CDP_EVENT => {
                let Ok(event) =
                    serde_json::from_value::<OnCdpEventParams>(notification.params.clone())
                else {
                    return;
                };
                let backend = Backend::from_wire(event.backend.as_deref());
                if let Ok(mut buffers) = self.facade_events.lock() {
                    buffers
                        .entry((backend, event.tab_id))
                        .or_default()
                        .push(&event);
                }
                if let Some(entry) = console_entry(&event) {
                    let mut buffers = self.console_buffers.lock().unwrap();
                    let buffer = buffers.entry((backend, event.tab_id)).or_default();
                    if buffer.len() >= CONSOLE_RING_CAPACITY {
                        buffer.pop_front();
                    }
                    buffer.push_back(entry);
                }
                self.handle_world_lifecycle(backend, &event);
            }
            NOTIFY_ON_CDP_DETACH => {
                let Ok(detach) =
                    serde_json::from_value::<OnCdpDetachParams>(notification.params.clone())
                else {
                    return;
                };
                let backend = Backend::from_wire(detach.backend.as_deref());
                let key = (backend, detach.tab_id);
                self.attached.lock().unwrap().remove(&key);
                self.console_enabled.lock().unwrap().remove(&key);
                self.page_enabled.lock().unwrap().remove(&key);
                self.tab_urls.lock().unwrap().remove(&key);
                self.facade_events.lock().unwrap().remove(&key);
                self.worlds
                    .lock()
                    .unwrap()
                    .retain(|(b, tab, _), _| !(*b == backend && *tab == detach.tab_id));
            }
            _ => {}
        }
    }

    /// Isolated-world cache invalidation driven by CDP lifecycle events.
    fn handle_world_lifecycle(&self, backend: Backend, event: &OnCdpEventParams) {
        match event.method.as_str() {
            // All contexts of the tab are gone (navigation, crash, ...).
            "Runtime.executionContextsCleared" => {
                self.worlds
                    .lock()
                    .unwrap()
                    .retain(|(b, tab, _), _| !(*b == backend && *tab == event.tab_id));
            }
            // A single context died; drop any cache entry of this backend
            // pointing at it.
            "Runtime.executionContextDestroyed" => {
                if let Some(id) = event
                    .params
                    .get("executionContextId")
                    .and_then(Value::as_u64)
                {
                    self.worlds
                        .lock()
                        .unwrap()
                        .retain(|(b, _, _), ctx| !(*b == backend && *ctx == id));
                }
            }
            // Main-frame navigation destroys every isolated world of the tab
            // and is also our cheapest URL tracking signal.
            "Page.frameNavigated" => {
                let Some(frame) = event.params.get("frame") else {
                    return;
                };
                if frame.get("parentId").is_some() {
                    return; // sub-frame navigation: main world survives
                }
                self.worlds
                    .lock()
                    .unwrap()
                    .retain(|(b, tab, _), _| !(*b == backend && *tab == event.tab_id));
                if let Some(url) = frame.get("url").and_then(Value::as_str) {
                    self.tab_urls
                        .lock()
                        .unwrap()
                        .insert((backend, event.tab_id), url.to_string());
                }
            }
            _ => {}
        }
    }
}

/// Translate one CDP event into a console entry, if it is a console event.
fn console_entry(event: &OnCdpEventParams) -> Option<ConsoleEntry> {
    match event.method.as_str() {
        "Runtime.consoleAPICalled" => {
            let level = event
                .params
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("log")
                .to_string();
            let text = event
                .params
                .get("args")
                .and_then(Value::as_array)
                .map(|args| {
                    args.iter()
                        .map(remote_object_text)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let timestamp = event
                .params
                .get("timestamp")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            Some(ConsoleEntry {
                level,
                text,
                timestamp,
            })
        }
        "Log.entryAdded" => {
            let entry = event.params.get("entry")?;
            Some(ConsoleEntry {
                level: entry
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or("info")
                    .to_string(),
                text: entry
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                timestamp: entry
                    .get("timestamp")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            })
        }
        _ => None,
    }
}

/// Best-effort text form of a CDP `Runtime.RemoteObject`.
fn remote_object_text(object: &Value) -> String {
    if let Some(value) = object.get("value") {
        return match value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
    }
    object
        .get("description")
        .or_else(|| object.get("unserializableValue"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}
