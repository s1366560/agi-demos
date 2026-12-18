//! Per-session CUA handle table, AX snapshot freshness, and held-input tracking.
use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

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

#[derive(Debug, Default)]
struct SessionEntry {
    handles: BTreeMap<String, CuaSessionHandle>,
    held_inputs: Vec<CuaHeldInput>,
}

/// Thread-safe per-session handle and held-input registry.
#[derive(Debug, Default)]
pub struct CuaSessionState {
    sessions: Mutex<BTreeMap<String, SessionEntry>>,
}

impl CuaSessionState {
    pub fn new() -> Self {
        Self::default()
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
        }
    }

    pub fn record_held_input(&self, session_id: &str, held: CuaHeldInput) {
        let mut guard = self.sessions.lock().expect("session state lock");
        let entry = guard.entry(session_id.to_string()).or_default();
        if !entry.held_inputs.contains(&held) {
            entry.held_inputs.push(held);
        }
    }

    pub fn release_matching_input(
        &self,
        session_id: &str,
        kind: &str,
        code: &str,
        app_handle: &str,
    ) {
        let mut guard = self.sessions.lock().expect("session state lock");
        if let Some(entry) = guard.get_mut(session_id) {
            entry
                .held_inputs
                .retain(|h| !(h.kind == kind && h.code == code && h.app_handle == app_handle));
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
        guard
            .get_mut(session_id)
            .map(|entry| std::mem::take(&mut entry.held_inputs))
            .unwrap_or_default()
    }

    /// Remove all handles for a revoked application across all sessions.
    pub fn invalidate_app(&self, app_id: &str) {
        let mut guard = self.sessions.lock().expect("session state lock");
        for entry in guard.values_mut() {
            let removed: Vec<String> = entry
                .handles
                .values()
                .filter(|h| h.app_id == app_id)
                .map(|h| h.app_handle.clone())
                .collect();
            for handle in &removed {
                entry.handles.remove(handle);
            }
            entry
                .held_inputs
                .retain(|h| !removed.contains(&h.app_handle));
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
