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
