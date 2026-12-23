//! Durable append-only platform audit trail with recursive secret redaction.

use std::collections::VecDeque;
use std::sync::{Arc, RwLock};

use agistack_admin_contracts::{
    PlatformAuditAccessKind, PlatformAuditEventDto, PlatformAuditOutcome,
};
use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;

use crate::error::{now_ms, GovernanceError, GovernanceResult};

const REDACTED: &str = "[REDACTED]";
const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "secret",
    "token",
    "api_key",
    "apikey",
    "authorization",
    "kubeconfig",
    "private_key",
    "vault_master_key",
    "access_key",
];

/// Input parameters for recording a durable platform audit event.
#[derive(Debug, Clone)]
pub struct NewAuditEvent {
    pub trace_id: String,
    pub actor_user_id: String,
    pub actor_role: String,
    pub actor_tenant_id: String,
    pub target_tenant_id: Option<String>,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub access_kind: PlatformAuditAccessKind,
    pub outcome: PlatformAuditOutcome,
    pub reason: Option<String>,
    pub summary: Value,
}

/// Filter criteria for querying durable audit records.
#[derive(Debug, Clone, Default)]
pub struct AuditQueryFilter {
    pub target_tenant_id: Option<String>,
    pub actor_user_id: Option<String>,
    pub action: Option<String>,
    pub access_kind: Option<PlatformAuditAccessKind>,
    pub outcome: Option<PlatformAuditOutcome>,
    pub limit: usize,
    pub offset: usize,
}

/// Recursively scrub sensitive keys from any JSON audit summary payload.
pub fn redact_audit_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if SENSITIVE_KEYS.iter().any(|needle| lower.contains(needle)) {
                    out.insert(k.clone(), Value::String(REDACTED.to_string()));
                } else {
                    out.insert(k.clone(), redact_audit_json(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_audit_json).collect()),
        other => other.clone(),
    }
}

/// Authoritative durable audit port backed by PostgreSQL or an in-memory test store.
#[async_trait]
pub trait PlatformAuditStore: Send + Sync {
    async fn record(&self, event: NewAuditEvent) -> GovernanceResult<PlatformAuditEventDto>;

    async fn query(
        &self,
        filter: &AuditQueryFilter,
    ) -> GovernanceResult<(Vec<PlatformAuditEventDto>, u64)>;
}

/// Thread-safe in-memory [`PlatformAuditStore`] for unit, contract, and synthetic tests.
#[derive(Clone, Default)]
pub struct InMemoryPlatformAuditStore {
    events: Arc<RwLock<VecDeque<PlatformAuditEventDto>>>,
}

impl InMemoryPlatformAuditStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl PlatformAuditStore for InMemoryPlatformAuditStore {
    async fn record(&self, event: NewAuditEvent) -> GovernanceResult<PlatformAuditEventDto> {
        let dto = PlatformAuditEventDto {
            event_id: format!("aud_{}", Uuid::new_v4().simple()),
            occurred_at_ms: now_ms(),
            trace_id: if event.trace_id.trim().is_empty() {
                format!("tr_{}", Uuid::new_v4().simple())
            } else {
                event.trace_id
            },
            actor_user_id: event.actor_user_id,
            actor_role: event.actor_role,
            actor_tenant_id: event.actor_tenant_id,
            target_tenant_id: event.target_tenant_id,
            action: event.action,
            resource_type: event.resource_type,
            resource_id: event.resource_id,
            access_kind: event.access_kind,
            outcome: event.outcome,
            reason: event.reason,
            summary: redact_audit_json(&event.summary),
        };
        let mut guard = self
            .events
            .write()
            .map_err(|_| GovernanceError::Storage("audit store lock poisoned".into()))?;
        guard.push_front(dto.clone());
        if guard.len() > 10_000 {
            guard.pop_back();
        }
        Ok(dto)
    }

    async fn query(
        &self,
        filter: &AuditQueryFilter,
    ) -> GovernanceResult<(Vec<PlatformAuditEventDto>, u64)> {
        let guard = self
            .events
            .read()
            .map_err(|_| GovernanceError::Storage("audit store lock poisoned".into()))?;
        let filtered: Vec<PlatformAuditEventDto> = guard
            .iter()
            .filter(|ev| {
                if let Some(ref tid) = filter.target_tenant_id {
                    let matches_target = ev.target_tenant_id.as_deref() == Some(tid.as_str());
                    let matches_actor = ev.actor_tenant_id == *tid;
                    if !matches_target && !matches_actor {
                        return false;
                    }
                }
                if let Some(ref actor) = filter.actor_user_id {
                    if ev.actor_user_id != *actor {
                        return false;
                    }
                }
                if let Some(ref act) = filter.action {
                    if !ev.action.contains(act.as_str()) {
                        return false;
                    }
                }
                if let Some(kind) = filter.access_kind {
                    if ev.access_kind != kind {
                        return false;
                    }
                }
                if let Some(outcome) = filter.outcome {
                    if ev.outcome != outcome {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        let total = filtered.len() as u64;
        let limit = filter.limit.clamp(1, 500);
        let page = filtered
            .into_iter()
            .skip(filter.offset)
            .take(limit)
            .collect();
        Ok((page, total))
    }
}
