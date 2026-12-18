//! Per-session CUA handle table, AX snapshot freshness, and held-input tracking.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::dsh_protocol::DshCuaRequest;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One retained application handle bound to a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuaSessionHandle {
    pub app_handle: String,
    pub app_id: String,
    pub app_name: String,
    pub latest_snapshot_id: Option<String>,
    pub latest_window_id: Option<String>,
}

/// One held keyboard key or mouse button tracked for safety cleanup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CuaHeldInput {
    pub kind: String,
    pub code: String,
    pub app_handle: String,
    pub window_id: Option<String>,
    pub use_system_input: bool,
}

impl CuaHeldInput {
    pub(crate) fn from_request(req: &DshCuaRequest) -> Self {
        let string = |key: &str| req.params.get(key).and_then(Value::as_str);
        let (kind, code) = match req.method.as_str() {
            "toggleMouse" => ("mouse", string("mouseButton").unwrap_or("left")),
            _ => ("key", string("key").unwrap_or_default()),
        };
        Self {
            kind: kind.into(),
            code: code.into(),
            app_handle: string("appHandle").unwrap_or_default().into(),
            window_id: string("windowId").map(str::to_owned),
            use_system_input: req
                .params
                .get("useSystemInput")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

#[derive(Debug, Default)]
struct SessionEntry {
    handles: BTreeMap<String, CuaSessionHandle>,
    held_inputs: Vec<CuaHeldInput>,
    // A missing receipt requires cleanup but does not prove an input is held.
    unconfirmed_down: bool,
}

impl SessionEntry {
    fn needs_input_cleanup(&self) -> bool {
        self.unconfirmed_down || !self.held_inputs.is_empty()
    }
}

/// Thread-safe per-session handle and held-input registry.
#[derive(Debug, Default)]
pub struct CuaSessionState {
    sessions: Mutex<BTreeMap<String, SessionEntry>>,
    operations: Mutex<BTreeMap<String, Weak<AsyncMutex<()>>>>,
}

impl CuaSessionState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Serialize one session's resolve, dispatch and bookkeeping, including reset.
    /// Different sessions still dispatch independently.
    pub(crate) async fn begin_operation(&self, session_id: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut operations = self.operations.lock().expect("session operations lock");
            operations.retain(|_, lock| lock.strong_count() != 0);
            operations
                .get(session_id)
                .and_then(Weak::upgrade)
                .unwrap_or_else(|| {
                    let lock = Arc::new(AsyncMutex::new(()));
                    operations.insert(session_id.into(), Arc::downgrade(&lock));
                    lock
                })
        };
        lock.lock_owned().await
    }

    pub fn active_session_count(&self) -> usize {
        self.sessions.lock().expect("session state lock").len()
    }

    pub fn register_handle(
        &self,
        session_id: &str,
        app_handle: String,
        app_id: String,
        app_name: String,
    ) {
        let mut guard = self.sessions.lock().expect("session state lock");
        let entry = guard.entry(session_id.to_string()).or_default();
        entry.handles.insert(
            app_handle.clone(),
            CuaSessionHandle {
                app_handle,
                app_id,
                app_name,
                latest_snapshot_id: None,
                latest_window_id: None,
            },
        );
    }

    pub(crate) fn retire_handles(&self, session_id: &str, retired: &[serde_json::Value]) {
        let mut guard = self.sessions.lock().expect("session state lock");
        if let Some(entry) = guard.get_mut(session_id) {
            for key in retired.iter().filter_map(serde_json::Value::as_str) {
                entry.handles.remove(key);
            }
        }
    }

    pub fn lookup_handle(&self, session_id: &str, app_handle: &str) -> Option<CuaSessionHandle> {
        let guard = self.sessions.lock().expect("session state lock");
        guard
            .get(session_id)
            .and_then(|entry| entry.handles.get(app_handle).cloned())
    }

    pub fn set_snapshot(
        &self,
        session_id: &str,
        app_handle: &str,
        snapshot_id: String,
        window_id: Option<String>,
    ) {
        let mut guard = self.sessions.lock().expect("session state lock");
        if let Some(handle) = guard
            .get_mut(session_id)
            .and_then(|entry| entry.handles.get_mut(app_handle))
        {
            handle.latest_snapshot_id = Some(snapshot_id);
            handle.latest_window_id = window_id;
        }
    }

    pub fn invalidate_snapshot(&self, session_id: &str, app_handle: &str) {
        let mut guard = self.sessions.lock().expect("session state lock");
        if let Some(handle) = guard
            .get_mut(session_id)
            .and_then(|entry| entry.handles.get_mut(app_handle))
        {
            handle.latest_snapshot_id = None;
            handle.latest_window_id = None;
        }
    }

    pub fn needs_input_cleanup(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .expect("session state lock")
            .get(session_id)
            .is_some_and(SessionEntry::needs_input_cleanup)
    }

    /// The per-session operation lock ensures only the dispatch that first
    /// set this flag can clear it on a definite rejection or acknowledgment.
    pub(crate) fn begin_input_down(&self, session_id: &str) -> bool {
        let mut guard = self.sessions.lock().expect("session state lock");
        let entry = guard.entry(session_id.into()).or_default();
        !std::mem::replace(&mut entry.unconfirmed_down, true)
    }

    pub(crate) fn resolve_input_down(&self, session_id: &str) {
        let mut guard = self.sessions.lock().expect("session state lock");
        if let Some(entry) = guard.get_mut(session_id) {
            entry.unconfirmed_down = false;
            if entry.handles.is_empty() && entry.held_inputs.is_empty() {
                guard.remove(session_id);
            }
        }
    }

    pub fn record_held_input(&self, session_id: &str, held: CuaHeldInput) {
        let mut guard = self.sessions.lock().expect("session state lock");
        let entry = guard.entry(session_id.to_string()).or_default();
        if !entry.held_inputs.contains(&held) {
            entry.held_inputs.push(held);
        }
    }

    pub fn release_matching_input(&self, session_id: &str, input: &CuaHeldInput) {
        let mut guard = self.sessions.lock().expect("session state lock");
        if let Some(entry) = guard.get_mut(session_id) {
            entry.held_inputs.retain(|h| h != input);
        }
    }

    pub fn held_inputs(&self, session_id: &str) -> Vec<CuaHeldInput> {
        let guard = self.sessions.lock().expect("session state lock");
        guard
            .get(session_id)
            .map(|entry| entry.held_inputs.clone())
            .unwrap_or_default()
    }

    pub fn clear_held_inputs(&self, session_id: &str) -> Vec<CuaHeldInput> {
        let mut guard = self.sessions.lock().expect("session state lock");
        let Some(entry) = guard.get_mut(session_id) else {
            return Vec::new();
        };
        entry.unconfirmed_down = false;
        let held = std::mem::take(&mut entry.held_inputs);
        if entry.handles.is_empty() {
            guard.remove(session_id);
        }
        held
    }

    /// Remove all handles for a revoked application across all sessions.
    pub fn invalidate_app(&self, app_id: &str) {
        let mut guard = self.sessions.lock().expect("session state lock");
        // Revocation does not release native input. Keep tracking it until cleanup.
        guard.retain(|_, entry| {
            entry.handles.retain(|_, handle| handle.app_id != app_id);
            !entry.handles.is_empty() || entry.needs_input_cleanup()
        });
    }

    /// Fence stale handles immediately, retaining held inputs until native confirmation.
    pub(crate) fn invalidate_handles(&self, session_id: &str) {
        let mut guard = self.sessions.lock().expect("session state lock");
        if let Some(entry) = guard.get_mut(session_id) {
            entry.handles.clear();
            if !entry.needs_input_cleanup() {
                guard.remove(session_id);
            }
        }
    }

    /// Clear all handles and held inputs for one session (called by `cua_reset`).
    pub fn reset_session(&self, session_id: &str) -> Vec<CuaHeldInput> {
        let mut guard = self.sessions.lock().expect("session state lock");
        guard
            .remove(session_id)
            .map(|entry| entry.held_inputs)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_handles_snapshots_and_held_inputs_with_reset() {
        let state = CuaSessionState::new();
        state.register_handle("s1", "app-1".into(), "com.demo.App".into(), "Demo".into());
        state.set_snapshot("s1", "app-1", "snap-1".into(), Some("win-1".into()));
        assert_eq!(
            state
                .lookup_handle("s1", "app-1")
                .unwrap()
                .latest_snapshot_id
                .as_deref(),
            Some("snap-1")
        );

        state.record_held_input(
            "s1",
            CuaHeldInput {
                kind: "mouse".into(),
                code: "left".into(),
                app_handle: "app-1".into(),
                window_id: Some("win-1".into()),
                use_system_input: false,
            },
        );
        assert_eq!(state.held_inputs("s1").len(), 1);

        let released = state.reset_session("s1");
        assert_eq!(released.len(), 1);
        assert!(state.lookup_handle("s1", "app-1").is_none());
        assert!(state.held_inputs("s1").is_empty());
    }
}

#[cfg(test)]
#[path = "input_cleanup_tests.rs"]
mod input_cleanup_tests;
