//! Bidirectional `runtime_inspect(scope: "client_slots")` broker.
//!
//! Lives in `agistack-plugins` (not `agistack-runtime`) so `agistack-runtime`
//! remains strictly wasm32-clean with zero `tokio` or `std::time` dependencies.
//! Keeps `/api/v1/ws` strictly on its 3 canonical wire frames by routing
//! inspection requests over `HostEventBus` (`host.ui.client_slots.request`) and
//! receiving browser snapshots over `POST /api/v1/ui/client-slots/reply`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use uuid::Uuid;

pub const TOPIC_HOST_UI_CLIENT_SLOTS_REQUEST: &str = "host.ui.client_slots.request";
pub const DEFAULT_CLIENT_SLOTS_TIMEOUT_MS: u64 = 5_000;
pub const MAX_CLIENT_SLOTS_TIMEOUT_MS: u64 = 5_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientSlotEntry {
    pub id: String,
    pub plugin_id: String,
    pub rev: Option<String>,
    pub scope: String,
    pub order: i32,
    pub match_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientSlotNode {
    pub name: String,
    pub mode: String,
    pub entries: Vec<ClientSlotEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientSlotErrorSummary {
    pub slot: String,
    pub entry_id: String,
    pub plugin_id: String,
    pub rev: Option<String>,
    pub session_id: Option<String>,
    pub error_name: String,
    pub message: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientSlotsSnapshot {
    pub session_id: Option<String>,
    pub slots: Vec<ClientSlotNode>,
    pub errors: Vec<ClientSlotErrorSummary>,
}

struct PendingInspect {
    tenant_id: String,
    expected_session_id: Option<String>,
    tx: oneshot::Sender<ClientSlotsSnapshot>,
}

/// In-memory request/reply broker for `runtime_inspect(scope: "client_slots")`.
#[derive(Default)]
pub struct ClientSlotsBroker {
    pending: Mutex<HashMap<String, PendingInspect>>,
}

impl ClientSlotsBroker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Broadcast a read-only `client_slots` query for `session_id` and await
    /// the browser client's reply within `timeout_ms` (capped at 5000ms).
    pub async fn request_snapshot(
        &self,
        kernel: &HostKernel,
        tenant_id: &str,
        session_id: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<Value, String> {
        let clamped_ms = timeout_ms
            .unwrap_or(DEFAULT_CLIENT_SLOTS_TIMEOUT_MS)
            .clamp(50, MAX_CLIENT_SLOTS_TIMEOUT_MS);
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .pending
                .lock()
                .map_err(|_| "client_slots broker lock poisoned".to_string())?;
            guard.insert(
                request_id.clone(),
                PendingInspect {
                    tenant_id: tenant_id.to_string(),
                    expected_session_id: session_id.map(ToString::to_string),
                    tx,
                },
            );
        }

        let mut principal = PrincipalContext::system();
        principal.tenant_id = tenant_id.to_string();
        let env = EventEnvelope::new(
            TOPIC_HOST_UI_CLIENT_SLOTS_REQUEST,
            "host",
            &principal,
            json!({
                "request_id": request_id,
                "tenant_id": tenant_id,
                "session_id": session_id,
                "timeout_ms": clamped_ms,
            }),
        );
        let _ = kernel.events().publish(env).await;

        match tokio::time::timeout(Duration::from_millis(clamped_ms), rx).await {
            Ok(Ok(snapshot)) => Ok(json!({
                "scope": "client_slots",
                "session_id": snapshot.session_id,
                "slot_count": snapshot.slots.len(),
                "error_count": snapshot.errors.len(),
                "slots": snapshot.slots,
                "errors": snapshot.errors,
            })),
            Ok(Err(_)) => {
                self.remove_pending(&request_id);
                Err("client_slots inspection channel closed before client replied".to_string())
            }
            Err(_) => {
                self.remove_pending(&request_id);
                Err(format!(
                    "client_slots inspection timed out after {clamped_ms}ms (no active browser client responded)"
                ))
            }
        }
    }

    /// Complete a pending `client_slots` query from an authenticated browser client.
    /// Enforces tenant matching and optional session matching fail-closed.
    pub fn submit_reply(
        &self,
        request_id: &str,
        caller_tenant_id: &str,
        snapshot: ClientSlotsSnapshot,
    ) -> Result<(), String> {
        let mut guard = self
            .pending
            .lock()
            .map_err(|_| "client_slots broker lock poisoned".to_string())?;
        let Some(entry) = guard.get(request_id) else {
            return Err(format!(
                "no pending client_slots inspection request '{request_id}'"
            ));
        };
        if entry.tenant_id != caller_tenant_id {
            return Err("cross-tenant client_slots inspection reply denied".to_string());
        }
        if let Some(expected_sid) = &entry.expected_session_id {
            if snapshot.session_id.as_deref() != Some(expected_sid.as_str()) {
                return Err(format!(
                    "session_id mismatch on client_slots reply: expected '{expected_sid}'"
                ));
            }
        }
        if snapshot
            .errors
            .iter()
            .any(|error| error.session_id.is_some() && error.session_id != snapshot.session_id)
        {
            return Err("session_id mismatch in client_slots render errors".into());
        }
        let pending = guard
            .remove(request_id)
            .ok_or_else(|| format!("request '{request_id}' already completed"))?;
        drop(guard);
        pending
            .tx
            .send(snapshot)
            .map_err(|_| "client_slots inspection waiter dropped".to_string())
    }

    fn remove_pending(&self, request_id: &str) {
        if let Ok(mut guard) = self.pending.lock() {
            guard.remove(request_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_foreign_error_without_consuming_pending_inspection() {
        let broker = ClientSlotsBroker::new();
        let (tx, mut rx) = oneshot::channel();
        broker.pending.lock().unwrap().insert(
            "request".to_string(),
            PendingInspect {
                tenant_id: "default".to_string(),
                expected_session_id: Some("a".to_string()),
                tx,
            },
        );
        let error = |session_id: Option<&str>| ClientSlotErrorSummary {
            slot: "conversation.composer".into(),
            entry_id: "entry".into(),
            plugin_id: "demo".into(),
            rev: None,
            session_id: session_id.map(str::to_owned),
            error_name: "Error".into(),
            message: "render failed".into(),
            timestamp_ms: 1,
        };
        let mut snapshot = ClientSlotsSnapshot {
            session_id: Some("a".into()),
            slots: vec![],
            errors: vec![error(None), error(Some("a")), error(Some("b"))],
        };
        assert!(broker
            .submit_reply("request", "default", snapshot.clone())
            .is_err());
        snapshot.errors.pop();
        broker
            .submit_reply("request", "default", snapshot.clone())
            .unwrap();
        assert_eq!(rx.try_recv().unwrap(), snapshot);
    }
}
