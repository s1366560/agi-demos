//! Structured Agent-First Audit & Telemetry Ledger recording `AutoBroker`
//! routing choices, `LlmSupervisor` loop verdicts, memory distillation runs,
//! and workspace/capability transitions with optional SQLite write-through.

use std::collections::VecDeque;
use std::sync::{Arc, RwLock};

use agistack_core::ports::CoreResult;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

const MAX_IN_MEMORY_AUDIT: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: String,
    /// `"model_route" | "supervisor_verdict" | "memory_distill" | "workspace_switch" | "capability"`
    pub kind: String,
    pub session_id: Option<String>,
    pub agent_id: String,
    pub tool_name: String,
    pub verdict: String,
    pub rationale: String,
    pub latency_ms: u64,
    pub payload: Value,
    pub created_at_ms: i64,
}

pub trait AuditPersistencePort: Send + Sync {
    fn save_audit_entry(&self, entry: &AuditEntry) -> CoreResult<()>;
    fn load_audit_entries(&self, limit: usize) -> CoreResult<Vec<AuditEntry>>;
}

#[derive(Default)]
struct AuditState {
    entries: VecDeque<AuditEntry>,
    persistence: Option<Arc<dyn AuditPersistencePort>>,
}

#[derive(Clone, Default)]
pub struct AuditLogService {
    inner: Arc<RwLock<AuditState>>,
}

#[derive(Debug, Clone)]
pub struct AuditRecordInput {
    pub kind: String,
    pub session_id: Option<String>,
    pub agent_id: String,
    pub tool_name: String,
    pub verdict: String,
    pub rationale: String,
    pub latency_ms: u64,
    pub payload: Value,
}

impl AuditLogService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_persistence(&self, store: Arc<dyn AuditPersistencePort>) -> CoreResult<()> {
        let existing = store.load_audit_entries(MAX_IN_MEMORY_AUDIT)?;
        if let Ok(mut guard) = self.inner.write() {
            guard.entries.clear();
            for row in existing {
                guard.entries.push_back(row);
            }
            guard.persistence = Some(store);
        }
        Ok(())
    }

    pub fn record(&self, input: AuditRecordInput) -> AuditEntry {
        let entry = AuditEntry {
            id: format!("aud-{}", &Uuid::new_v4().simple().to_string()[..12]),
            kind: input.kind,
            session_id: input.session_id,
            agent_id: input.agent_id,
            tool_name: input.tool_name,
            verdict: input.verdict,
            rationale: input.rationale,
            latency_ms: input.latency_ms,
            payload: input.payload,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        let persist = if let Ok(mut guard) = self.inner.write() {
            guard.entries.push_front(entry.clone());
            while guard.entries.len() > MAX_IN_MEMORY_AUDIT {
                guard.entries.pop_back();
            }
            guard.persistence.clone()
        } else {
            None
        };
        if let Some(store) = persist {
            let _ = store.save_audit_entry(&entry);
        }
        entry
    }

    pub fn list(
        &self,
        kind_filter: Option<&str>,
        session_filter: Option<&str>,
        limit: usize,
    ) -> Vec<AuditEntry> {
        let cap = limit.clamp(1, MAX_IN_MEMORY_AUDIT);
        self.inner
            .read()
            .map(|g| {
                g.entries
                    .iter()
                    .filter(|e| kind_filter.is_none_or(|k| e.kind == k))
                    .filter(|e| session_filter.is_none_or(|s| e.session_id.as_deref() == Some(s)))
                    .take(cap)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn count(&self) -> usize {
        self.inner.read().map(|g| g.entries.len()).unwrap_or(0)
    }

    /// Evict all in-memory audit records belonging to `session_id`, keeping
    /// sibling sessions and global (`session_id == None`) records intact.
    pub fn remove_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard
                .entries
                .retain(|e| e.session_id.as_deref() != Some(session_id));
        }
    }

    pub fn record_routing(
        &self,
        chosen_target_id: &str,
        rationale: &str,
        delegated: bool,
        latency_ms: u64,
    ) {
        self.record(AuditRecordInput {
            kind: "model_route".into(),
            session_id: None,
            agent_id: if delegated {
                "auto_broker_router".into()
            } else {
                "auto_broker_policy".into()
            },
            tool_name: "route_request".into(),
            verdict: chosen_target_id.to_string(),
            rationale: rationale.to_string(),
            latency_ms,
            payload: json!({ "delegated_to_router_agent": delegated }),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_session_evicts_only_target_session_entries() {
        let audit = AuditLogService::new();
        audit.record(AuditRecordInput {
            kind: "memory_distill".into(),
            session_id: Some("sess-del".into()),
            agent_id: "memory-distiller".into(),
            tool_name: "skip_distillation".into(),
            verdict: "skipped".into(),
            rationale: "SECRET_TO_WIPE".into(),
            latency_ms: 4,
            payload: json!({}),
        });
        audit.record(AuditRecordInput {
            kind: "memory_distill".into(),
            session_id: Some("sess-keep".into()),
            agent_id: "memory-distiller".into(),
            tool_name: "skip_distillation".into(),
            verdict: "skipped".into(),
            rationale: "SIBLING_KEEP".into(),
            latency_ms: 5,
            payload: json!({}),
        });
        audit.record_routing("primary", "GLOBAL_KEEP", false, 1);

        assert_eq!(audit.count(), 3);
        audit.remove_session("sess-del");

        assert_eq!(audit.count(), 2);
        assert!(audit.list(None, Some("sess-del"), 10).is_empty());
        let sibling = audit.list(None, Some("sess-keep"), 10);
        assert_eq!(sibling.len(), 1);
        assert_eq!(sibling[0].rationale, "SIBLING_KEEP");
        let global = audit.list(Some("model_route"), None, 10);
        assert_eq!(global.len(), 1);
        assert_eq!(global[0].rationale, "GLOBAL_KEEP");
    }
}
