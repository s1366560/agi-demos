//! Host-owned event-driven IPC & event management bus (`wasm32-clean`).
//!
//! All inter-plugin communication flows exclusively through [`HostEventBus`]:
//! 1. **Pub/Sub Domain Events** (`publish` / `subscribe`) with `.` wildcard
//!    matching and strict tenant isolation.
//! 2. **Request/Reply Command Dispatch** (`request` / `handle`) decoupling
//!    callers from concrete plugin implementations.
//! 3. **Intercept Waterfall** (`intercept` / `run_intercept`) allowing plugins
//!    to enrich, guard, or short-circuit shared pipelines (e.g. `prompt.assemble`,
//!    `tools.catalog`, `tools.pipeline`).
//!
//! Every registration is bound to the owning plugin's [`EffectStack`] so
//! unloading a plugin immediately removes all of its subscriptions, handlers,
//! interceptors, and topic schemas.

use crate::registry::Registry;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::EffectStack;
use crate::security::PrincipalContext;
use crate::waterfall::{Next, Waterfall, WaterfallTerminal};
use crate::{DispatchMode, ScopePath, ScopedLayers};

mod bail;
mod catalog;
pub(crate) mod execution;
pub use execution::{ExecutionBinding, ExecutionIdentity};
mod intercept;
mod projections;
mod publish;
pub use projections::RegisteredProjection;
mod request;
pub use request::{BoundRequest, RequestSnapshot, ToolRejection};

pub use bail::EventBailHandler;
pub use publish::SubscriptionOptions;

const MAX_EVENT_LOG_ENTRIES: usize = 512;

fn bus_poisoned<T>(_: std::sync::PoisonError<T>) -> RuntimeError {
    RuntimeError::Other("event bus lock poisoned".into())
}

/// Canonical tenant-scoped, trace-correlated event envelope traversing [`HostEventBus`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    #[serde(skip)]
    request_scope: Option<ScopePath>,
    #[serde(skip)]
    tool_request: Option<request::ToolRequest>,
    #[serde(skip)]
    pub(crate) metadata_only: bool,
    // Set only by the native task pipeline. Never accepted from a guest,
    // event payload or a (possibly user-chosen) Agent session identifier.
    #[serde(skip)]
    pub(crate) task_policy: bool,
    pub event_id: String,
    pub seq: u64,
    pub topic: String,
    pub source_plugin: String,
    pub tenant_id: String,
    pub user_id: String,
    #[serde(default)]
    pub caller_superadmin: bool,
    #[serde(default)]
    pub caller_role: String,
    #[serde(default)]
    pub caller_auth_method: String,
    pub trace_id: String,
    pub timestamp_ms: i64,
    pub payload: Value,
}

impl From<EventEnvelope> for agistack_plugin_abi::EventEnvelope {
    fn from(event: EventEnvelope) -> Self {
        Self {
            event_id: event.event_id,
            seq: event.seq,
            topic: event.topic,
            source_plugin: event.source_plugin,
            tenant_id: event.tenant_id,
            user_id: event.user_id,
            caller_superadmin: event.caller_superadmin,
            caller_role: event.caller_role,
            caller_auth_method: event.caller_auth_method,
            trace_id: event.trace_id,
            timestamp_ms: event.timestamp_ms,
            payload: event.payload,
        }
    }
}

impl EventEnvelope {
    /// A guest may propose a topic and payload. Rebind identity and correlation
    /// metadata at the host after checking the publisher's grant for that topic.
    pub fn from_guest(
        event: agistack_plugin_abi::EventEnvelope,
        source_plugin: impl Into<String>,
        principal: &PrincipalContext,
    ) -> Self {
        Self::new(event.topic, source_plugin, principal, event.payload)
    }

    pub fn new(
        topic: impl Into<String>,
        source_plugin: impl Into<String>,
        principal: &PrincipalContext,
        payload: Value,
    ) -> Self {
        Self {
            request_scope: None,
            tool_request: None,
            metadata_only: false,
            task_policy: false,
            event_id: String::new(),
            seq: 0,
            topic: topic.into(),
            source_plugin: source_plugin.into(),
            tenant_id: principal.tenant_id.clone(),
            user_id: principal.user_id.clone(),
            caller_superadmin: principal.is_platform_superadmin(),
            caller_role: principal.role.clone(),
            caller_auth_method: principal.auth_method.clone(),
            trace_id: String::new(),
            timestamp_ms: 0,
            payload,
        }
    }

    /// Reconstruct a caller [`PrincipalContext`] from this event envelope while
    /// preserving the strict anti-escalation invariant:
    /// `env.to_principal().is_platform_superadmin() == env.caller_superadmin`.
    pub fn to_principal(&self) -> PrincipalContext {
        let mut permissions = std::collections::BTreeSet::new();
        if self.caller_superadmin {
            permissions.insert("*".to_string());
            let role = if self.caller_role.trim().is_empty() {
                "superadmin".to_string()
            } else {
                self.caller_role.clone()
            };
            let auth_method = if role == "superadmin" {
                "event_bus_superadmin".to_string()
            } else {
                "system".to_string()
            };
            PrincipalContext {
                tenant_id: self.tenant_id.clone(),
                user_id: self.user_id.clone(),
                email: String::new(),
                role,
                permissions,
                auth_method,
            }
        } else {
            let safe_role =
                if self.caller_role.trim().is_empty() || self.caller_role == "superadmin" {
                    "member".to_string()
                } else {
                    self.caller_role.clone()
                };
            PrincipalContext {
                tenant_id: self.tenant_id.clone(),
                user_id: self.user_id.clone(),
                email: String::new(),
                role: safe_role,
                permissions,
                auth_method: "event_bus".to_string(),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopicKind {
    Publish,
    Subscribe,
    RequestReply,
    Intercept,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopicCatalogEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<DispatchMode>,
    pub topic: String,
    pub kind: TopicKind,
    pub owner_plugin: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventAuditEntry {
    pub seq: u64,
    pub event_id: String,
    pub topic: String,
    pub kind: TopicKind,
    pub source_plugin: String,
    pub tenant_id: String,
    pub user_id: String,
    pub delivered_count: usize,
    #[serde(default)]
    pub duration_ms: u64,
    pub error: Option<String>,
    pub payload_preview: String,
}

pub type EventSubscriber = Arc<dyn Fn(EventEnvelope) -> BoxFuture<'static, ()> + Send + Sync>;
pub type EventRequestHandler =
    Arc<dyn Fn(EventEnvelope) -> BoxFuture<'static, RuntimeResult<Value>> + Send + Sync>;
pub type EventInterceptor = Arc<
    dyn Fn(
            EventEnvelope,
            Next<EventEnvelope, Value, RuntimeError>,
        ) -> BoxFuture<'static, RuntimeResult<Value>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub(crate) struct SubscriptionEntry {
    local_publisher: Option<String>,
    priority: i32,
    owner_plugin: String,
    pattern: String,
    /// When `Some(t)`, only events whose `tenant_id == t` are delivered.
    /// `"*"` receives system/all-tenant events (only granted when authorized).
    tenant_scope: String,
    handler: EventSubscriber,
}

/// Task handles retain an opaque token, never the callback itself. Numeric
/// sequences may repeat across activations and cannot authorize a request.
#[derive(Clone, Default)]
pub(crate) struct Registration(Arc<()>);

impl PartialEq for Registration {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone)]
struct HandlerEntry {
    id: Registration,
    owner_plugin: String,
    // The scoped handler closure owns this API. A request snapshot may
    // inspect its authority but must never retain the plugin through it.
    authority: std::sync::Weak<crate::ScopedHostApi>,
    handler: EventRequestHandler,
}

/// Segment-aware topic matcher (`a.b.*` matches `a.b.c` and `a.b.c.d`; `*` matches all).
pub fn topic_matches(pattern: &str, topic: &str) -> bool {
    if pattern == "*" || pattern == topic {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix(".*") {
        return topic.starts_with(prefix)
            && topic
                .as_bytes()
                .get(prefix.len())
                .is_some_and(|b| *b == b'.');
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return topic.starts_with(prefix);
    }
    false
}

#[derive(Clone)]
struct InterceptorEntry {
    owner: Option<Arc<str>>,
    handler: EventInterceptor,
}

#[derive(Default, Clone)]
struct EventLayer {
    catalog: BTreeMap<u64, TopicCatalogEntry>,
    policies: BTreeMap<u64, (String, Vec<String>)>,
    subscriptions: BTreeMap<u64, SubscriptionEntry>,
    handlers: BTreeMap<String, HandlerEntry>,
    waterfalls: BTreeMap<String, BTreeMap<(i32, u64), InterceptorEntry>>,
    bail: BTreeMap<String, BTreeMap<(i32, u64), bail::BailEntry>>,
}

#[derive(Default, Clone)]
pub(crate) struct EventBusInner {
    projections: BTreeMap<String, Arc<RegisteredProjection>>,
    layers: ScopedLayers<EventLayer>,
    host_hooks: BTreeMap<u64, (String, EventSubscriber)>,
    audit_log: VecDeque<EventAuditEntry>,
}

impl EventBusInner {
    fn prune(&mut self, scope: &ScopePath) {
        if self.layers.get(scope).is_some_and(|layer| {
            layer.handlers.is_empty()
                && layer.subscriptions.is_empty()
                && layer.waterfalls.is_empty()
                && layer.bail.is_empty()
                && layer.catalog.is_empty()
                && layer.policies.is_empty()
        }) {
            self.layers.remove(scope);
        }
    }
}

#[derive(Clone, Copy)]
struct AuditScope {
    start_ms: u64,
    private: bool,
}

/// Shared Host Event Bus managing Pub/Sub, Request/Reply, Waterfall Interception,
/// topic catalog, and bounded audit history.
#[derive(Clone, Default)]
pub struct HostEventBus {
    pub(crate) execution_grants: Arc<std::sync::OnceLock<crate::PermissionGrantTable>>,
    pub(crate) upgrade_slots: Arc<std::sync::Mutex<crate::upgrade::Executions>>,
    executions: execution::Executions,
    pub(crate) model_source: std::sync::Weak<Registry<Option<crate::HostModelBinding>>>,
    next_id: Arc<AtomicU64>,
    emit_spawner: Arc<std::sync::OnceLock<publish::EmitSpawner>>,
    cleanup_spawner: Arc<std::sync::OnceLock<publish::EmitSpawner>>,
    pub(crate) inner: Arc<Registry<EventBusInner>>,
    clock: Arc<std::sync::OnceLock<Box<dyn Fn() -> u64 + Send + Sync>>>,
}

impl std::fmt::Debug for HostEventBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (subs, handlers) = self
            .inner
            .read()
            .map(|g| {
                g.layers.values().fold((0, 0), |(subs, handlers), layer| {
                    (
                        subs + layer.subscriptions.len(),
                        handlers + layer.handlers.len(),
                    )
                })
            })
            .unwrap_or((0, 0));
        f.debug_struct("HostEventBus")
            .field("subscriptions", &subs)
            .field("handlers", &handlers)
            .finish()
    }
}

impl HostEventBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Supply a monotonic clock without pulling a native timer into the kernel.
    pub fn set_audit_clock(&self, clock: impl Fn() -> u64 + Send + Sync + 'static) {
        let _ = self.clock.set(Box::new(clock));
    }

    fn now_ms(&self) -> u64 {
        self.clock.get().map_or(0, |clock| clock())
    }

    fn stamp_envelope(&self, mut env: EventEnvelope) -> EventEnvelope {
        // A fresh dispatch (including bail and publish) cannot inherit
        // another request's journal authority, proof of rejection, or privacy stamp.
        env.tool_request = None;
        env.metadata_only = false;
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        // Session ownership accepts whitespace-padded tenant IDs. Normalize
        // the identity before lookup, without creating a broadcast sentinel.
        let tenant = env.tenant_id.trim();
        if tenant != "*" && tenant.len() != env.tenant_id.len() {
            env.tenant_id = tenant.to_owned();
        }
        env.seq = seq;
        if env.event_id.is_empty() {
            env.event_id = format!("evt-{seq}");
        }
        if env.trace_id.is_empty() {
            env.trace_id = format!("trc-{seq}");
        }
        env
    }

    /// Bind the authenticated tenant before descending into any registration table.
    fn lineage(scope: &ScopePath, env: &EventEnvelope) -> RuntimeResult<Vec<ScopePath>> {
        let fallback;
        let resolved = if scope == &ScopePath::Global {
            fallback = ScopePath::for_tenant(&env.tenant_id);
            &fallback
        } else {
            scope
        };
        resolved.validate().map_err(RuntimeError::Other)?;
        if resolved
            .tenant_id()
            .is_some_and(|tenant| tenant != env.tenant_id)
        {
            return Err(RuntimeError::Other(
                "event tenant does not match scope".into(),
            ));
        }
        Ok(resolved.ancestors())
    }

    fn audit_scope(&self) -> AuditScope {
        AuditScope {
            start_ms: self.now_ms(),
            private: true,
        }
    }

    fn record_result<T>(
        &self,
        audit: AuditScope,
        env: &EventEnvelope,
        kind: TopicKind,
        count: usize,
        result: &RuntimeResult<T>,
    ) {
        self.record_audit(
            audit,
            env,
            kind,
            count,
            result.as_ref().err().map(ToString::to_string),
        );
    }

    /// Query recent audited events filtered by optional `tenant_id` (pass `None` for all).
    pub fn recent_events(&self, tenant_id: Option<&str>, limit: usize) -> Vec<EventAuditEntry> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let filtered: Vec<EventAuditEntry> = guard
            .audit_log
            .iter()
            .filter(|e| {
                tenant_id.is_none_or(|t| {
                    e.tenant_id == t || (e.tenant_id == "*" && e.source_plugin == "host")
                })
            })
            .cloned()
            .collect();
        let skip = filtered.len().saturating_sub(limit);
        filtered.into_iter().skip(skip).collect()
    }

    pub fn active_subscribers_summary(&self) -> Vec<(String, String, String)> {
        self.inner
            .read()
            .map(|g| {
                g.layers
                    .get(&ScopePath::Global)
                    .into_iter()
                    .flat_map(|layer| layer.subscriptions.values())
                    .map(|s| {
                        (
                            s.owner_plugin.clone(),
                            s.pattern.clone(),
                            s.tenant_scope.clone(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn record_audit(
        &self,
        audit: AuditScope,
        env: &EventEnvelope,
        kind: TopicKind,
        delivered_count: usize,
        error: Option<String>,
    ) {
        let duration_ms = self.now_ms().saturating_sub(audit.start_ms);
        let (raw, error) = if audit.private {
            ("[REDACTED]".into(), error.map(|_| "[REDACTED]".into()))
        } else {
            (redact_event_payload(&env.payload).to_string(), error)
        };
        let preview = if raw.chars().count() > 240 {
            let truncated: String = raw.chars().take(240).collect();
            format!("{truncated}...")
        } else {
            raw
        };
        self.inner.edit_untracked(|guard| {
            guard.audit_log.push_back(EventAuditEntry {
                seq: env.seq,
                event_id: env.event_id.clone(),
                topic: env.topic.clone(),
                kind,
                source_plugin: env.source_plugin.clone(),
                tenant_id: env.tenant_id.clone(),
                user_id: env.user_id.clone(),
                delivered_count,
                duration_ms,
                error: error.clone(),
                payload_preview: preview.clone(),
            });
            while guard.audit_log.len() > MAX_EVENT_LOG_ENTRIES {
                guard.audit_log.pop_front();
            }
        });
    }
}

fn is_sensitive_event_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("apikey")
        || lower.contains("private_key")
        || lower.contains("private-key")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("authorization")
        || lower.contains("credential")
        || lower == "cookie"
        || lower == "set-cookie"
        || lower == "token"
        || lower == "access_token"
        || lower == "refresh_token"
        || lower == "bearer_token"
        || lower == "id_token"
        || lower == "auth_token"
        || lower == "session_token"
        || lower == "api_token"
        || lower.ends_with("_access_token")
        || lower.ends_with("_refresh_token")
        || lower.ends_with("_bearer_token")
        || lower.ends_with("_auth_token")
        || lower.ends_with("_session_token")
        || lower.ends_with("_api_token")
}

/// Recursively redact sensitive credential/secret keys in an event JSON payload
/// while preserving non-secret telemetry counters such as `prompt_tokens`,
/// `completion_tokens`, `cached_tokens`, and `cache_write_tokens`.
pub fn redact_event_payload(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_event_key(k) {
                    out.insert(k.clone(), Value::String("[REDACTED]".into()));
                } else {
                    out.insert(k.clone(), redact_event_payload(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_event_payload).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
#[path = "event_bus_tests.rs"]
mod tests;

#[cfg(test)]
mod scope_tests;

#[cfg(test)]
mod mode_tests;
