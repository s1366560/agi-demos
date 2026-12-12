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

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::EffectStack;
use crate::security::PrincipalContext;
use crate::waterfall::{Next, Waterfall, WaterfallMiddleware, WaterfallTerminal};

const MAX_EVENT_LOG_ENTRIES: usize = 512;

/// Canonical tenant-scoped, trace-correlated event envelope traversing [`HostEventBus`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub event_id: String,
    pub seq: u64,
    pub topic: String,
    pub source_plugin: String,
    pub tenant_id: String,
    pub user_id: String,
    #[serde(default)]
    pub caller_superadmin: bool,
    pub trace_id: String,
    pub timestamp_ms: i64,
    pub payload: Value,
}

impl EventEnvelope {
    pub fn new(
        topic: impl Into<String>,
        source_plugin: impl Into<String>,
        principal: &PrincipalContext,
        payload: Value,
    ) -> Self {
        Self {
            event_id: String::new(),
            seq: 0,
            topic: topic.into(),
            source_plugin: source_plugin.into(),
            tenant_id: principal.tenant_id.clone(),
            user_id: principal.user_id.clone(),
            caller_superadmin: principal.is_platform_superadmin(),
            trace_id: String::new(),
            timestamp_ms: 0,
            payload,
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

struct SubscriptionEntry {
    id: u64,
    owner_plugin: String,
    pattern: String,
    /// When `Some(t)`, only events whose `tenant_id == t` are delivered.
    /// `"*"` receives system/all-tenant events (only granted when authorized).
    tenant_scope: String,
    handler: EventSubscriber,
}

struct HandlerEntry {
    owner_plugin: String,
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

#[derive(Default)]
struct EventBusInner {
    subscriptions: Vec<SubscriptionEntry>,
    handlers: BTreeMap<String, HandlerEntry>,
    waterfalls: BTreeMap<String, Arc<Waterfall<EventEnvelope, Value, RuntimeError>>>,
    catalog: Vec<TopicCatalogEntry>,
    audit_log: VecDeque<EventAuditEntry>,
}

/// Shared Host Event Bus managing Pub/Sub, Request/Reply, Waterfall Interception,
/// topic catalog, and bounded audit history.
#[derive(Clone, Default)]
pub struct HostEventBus {
    next_id: Arc<AtomicU64>,
    inner: Arc<RwLock<EventBusInner>>,
}

impl std::fmt::Debug for HostEventBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (subs, handlers) = self
            .inner
            .read()
            .map(|g| (g.subscriptions.len(), g.handlers.len()))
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

    fn stamp_envelope(&self, mut env: EventEnvelope) -> EventEnvelope {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        env.seq = seq;
        if env.event_id.is_empty() {
            env.event_id = format!("evt-{seq}");
        }
        if env.trace_id.is_empty() {
            env.trace_id = format!("trc-{seq}");
        }
        env
    }

    /// Register a topic schema entry in the Host Event Catalog (bound to `effects`).
    pub fn register_catalog_entry(&self, entry: TopicCatalogEntry, effects: &EffectStack) {
        let owner = entry.owner_plugin.clone();
        let topic = entry.topic.clone();
        let kind = entry.kind;
        if let Ok(mut guard) = self.inner.write() {
            guard
                .catalog
                .retain(|e| !(e.owner_plugin == owner && e.topic == topic && e.kind == kind));
            guard.catalog.push(entry);
        }
        let inner = Arc::clone(&self.inner);
        effects.push_sync(move || {
            if let Ok(mut guard) = inner.write() {
                guard
                    .catalog
                    .retain(|e| !(e.owner_plugin == owner && e.topic == topic && e.kind == kind));
            }
        });
    }

    /// Subscribe to domain events matching `pattern`. Unsubscribes automatically on `effects.dispose()`.
    pub fn subscribe(
        &self,
        owner_plugin: impl Into<String>,
        pattern: impl Into<String>,
        tenant_scope: impl Into<String>,
        handler: EventSubscriber,
        effects: &EffectStack,
    ) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let owner_plugin = owner_plugin.into();
        let pattern = pattern.into();
        let tenant_scope = tenant_scope.into();
        if let Ok(mut guard) = self.inner.write() {
            guard.subscriptions.push(SubscriptionEntry {
                id,
                owner_plugin,
                pattern,
                tenant_scope,
                handler,
            });
        }
        let inner = Arc::clone(&self.inner);
        effects.push_sync(move || {
            if let Ok(mut guard) = inner.write() {
                guard.subscriptions.retain(|s| s.id != id);
            }
        });
    }

    /// Publish a domain event to all matching subscribers respecting strict tenant isolation.
    pub async fn publish(&self, envelope: EventEnvelope) -> usize {
        let env = self.stamp_envelope(envelope);
        let targets: Vec<EventSubscriber> = self
            .inner
            .read()
            .map(|g| {
                g.subscriptions
                    .iter()
                    .filter(|sub| {
                        let tenant_ok = sub.tenant_scope == "*"
                            || env.tenant_id == "*"
                            || sub.tenant_scope == env.tenant_id;
                        tenant_ok && topic_matches(&sub.pattern, &env.topic)
                    })
                    .map(|sub| Arc::clone(&sub.handler))
                    .collect()
            })
            .unwrap_or_default();

        let delivered = targets.len();
        self.record_audit(&env, TopicKind::Publish, delivered, None);
        for handler in targets {
            handler(env.clone()).await;
        }
        delivered
    }

    /// Register a single authoritative request/reply handler for `topic`.
    pub fn handle(
        &self,
        owner_plugin: impl Into<String>,
        topic: impl Into<String>,
        handler: EventRequestHandler,
        effects: &EffectStack,
    ) -> RuntimeResult<()> {
        let owner_plugin = owner_plugin.into();
        let topic = topic.into();
        {
            let mut guard = self
                .inner
                .write()
                .map_err(|_| RuntimeError::Other("event bus lock poisoned".into()))?;
            if let Some(existing) = guard.handlers.get(&topic) {
                return Err(RuntimeError::Other(format!(
                    "event topic '{}' is already handled by plugin '{}'",
                    topic, existing.owner_plugin
                )));
            }
            guard.handlers.insert(
                topic.clone(),
                HandlerEntry {
                    owner_plugin: owner_plugin.clone(),
                    handler,
                },
            );
        }

        let inner = Arc::clone(&self.inner);
        effects.push_sync(move || {
            if let Ok(mut guard) = inner.write() {
                if guard
                    .handlers
                    .get(&topic)
                    .is_some_and(|e| e.owner_plugin == owner_plugin)
                {
                    guard.handlers.remove(&topic);
                }
            }
        });
        Ok(())
    }

    /// Dispatch a decoupled event-driven request to the plugin handling `envelope.topic`.
    pub async fn request(&self, envelope: EventEnvelope) -> RuntimeResult<Value> {
        let env = self.stamp_envelope(envelope);
        let handler = self.inner.read().ok().and_then(|g| {
            g.handlers
                .get(&env.topic)
                .or_else(|| {
                    g.handlers
                        .iter()
                        .find(|(pat, _)| pat.ends_with('*') && topic_matches(pat, &env.topic))
                        .map(|(_, entry)| entry)
                })
                .map(|e| Arc::clone(&e.handler))
        });

        let Some(handler) = handler else {
            let msg = format!("no active plugin handles event topic '{}'", env.topic);
            self.record_audit(&env, TopicKind::RequestReply, 0, Some(msg.clone()));
            return Err(RuntimeError::Other(msg));
        };

        let result = handler(env.clone()).await;
        match &result {
            Ok(_) => self.record_audit(&env, TopicKind::RequestReply, 1, None),
            Err(err) => self.record_audit(&env, TopicKind::RequestReply, 1, Some(err.to_string())),
        }
        result
    }

    /// Check whether an active plugin currently handles a request/reply topic.
    pub fn has_handler(&self, topic: &str) -> bool {
        self.inner
            .read()
            .map(|g| {
                g.handlers.contains_key(topic)
                    || g.handlers
                        .keys()
                        .any(|pat| pat.ends_with('*') && topic_matches(pat, topic))
            })
            .unwrap_or(false)
    }

    /// List all currently handled request/reply topics with their owning plugin ID.
    pub fn handled_topics(&self) -> Vec<(String, String)> {
        self.inner
            .read()
            .map(|g| {
                g.handlers
                    .iter()
                    .map(|(t, h)| (t.clone(), h.owner_plugin.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Attach a reversible [`Waterfall`] interceptor onto `topic`.
    pub fn intercept(
        &self,
        topic: impl Into<String>,
        priority: i32,
        middleware: EventInterceptor,
        effects: &EffectStack,
    ) {
        let topic = topic.into();
        let wf = {
            let Ok(mut guard) = self.inner.write() else {
                return;
            };
            Arc::clone(
                guard
                    .waterfalls
                    .entry(topic)
                    .or_insert_with(|| Arc::new(Waterfall::new())),
            )
        };
        let mw: WaterfallMiddleware<EventEnvelope, Value, RuntimeError> = middleware;
        let disposer = wf.use_middleware(priority, mw);
        effects.push_sync(disposer);
    }

    /// Run an interceptable waterfall event around `terminal`.
    pub async fn run_intercept(
        &self,
        envelope: EventEnvelope,
        terminal: WaterfallTerminal<EventEnvelope, Value, RuntimeError>,
    ) -> RuntimeResult<Value> {
        let env = self.stamp_envelope(envelope);
        let wf = self
            .inner
            .read()
            .ok()
            .and_then(|g| g.waterfalls.get(&env.topic).map(Arc::clone));

        let result = match wf {
            Some(chain) => chain.run(env.clone(), terminal).await,
            None => terminal(env.clone()).await,
        };
        match &result {
            Ok(_) => self.record_audit(&env, TopicKind::Intercept, 1, None),
            Err(err) => self.record_audit(&env, TopicKind::Intercept, 1, Some(err.to_string())),
        }
        result
    }

    /// Return `true` when at least one active interceptor is registered for `topic`.
    pub fn has_interceptors(&self, topic: &str) -> bool {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.waterfalls.get(topic).map(|wf| !wf.is_empty()))
            .unwrap_or(false)
    }

    pub fn catalog(&self) -> Vec<TopicCatalogEntry> {
        self.inner
            .read()
            .map(|g| g.catalog.clone())
            .unwrap_or_default()
    }

    /// Query recent audited events filtered by optional `tenant_id` (pass `None` for all).
    pub fn recent_events(&self, tenant_id: Option<&str>, limit: usize) -> Vec<EventAuditEntry> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let filtered: Vec<EventAuditEntry> = guard
            .audit_log
            .iter()
            .filter(|e| tenant_id.is_none_or(|t| e.tenant_id == t || e.tenant_id == "*"))
            .cloned()
            .collect();
        let skip = filtered.len().saturating_sub(limit);
        filtered.into_iter().skip(skip).collect()
    }

    pub fn active_subscribers_summary(&self) -> Vec<(String, String, String)> {
        self.inner
            .read()
            .map(|g| {
                g.subscriptions
                    .iter()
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
        env: &EventEnvelope,
        kind: TopicKind,
        delivered_count: usize,
        error: Option<String>,
    ) {
        let sanitized = redact_audit_value(&env.payload);
        let raw = sanitized.to_string();
        let preview = if raw.chars().count() > 240 {
            let truncated: String = raw.chars().take(240).collect();
            format!("{truncated}...")
        } else {
            raw
        };
        if let Ok(mut guard) = self.inner.write() {
            guard.audit_log.push_back(EventAuditEntry {
                seq: env.seq,
                event_id: env.event_id.clone(),
                topic: env.topic.clone(),
                kind,
                source_plugin: env.source_plugin.clone(),
                tenant_id: env.tenant_id.clone(),
                user_id: env.user_id.clone(),
                delivered_count,
                error,
                payload_preview: preview,
            });
            while guard.audit_log.len() > MAX_EVENT_LOG_ENTRIES {
                guard.audit_log.pop_front();
            }
        }
    }
}

fn is_sensitive_audit_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("token")
        || lower.contains("authorization")
        || lower.contains("credential")
        || lower == "cookie"
}

fn redact_audit_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_audit_key(k) {
                    out.insert(k.clone(), Value::String("[REDACTED]".into()));
                } else {
                    out.insert(k.clone(), redact_audit_value(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_audit_value).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    #[test]
    fn pubsub_enforces_tenant_isolation_and_effect_cleanup() {
        let bus = HostEventBus::new();
        let fx = EffectStack::new();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));

        let seen_clone = Arc::clone(&seen);
        bus.subscribe(
            "plugin-b",
            "plan.*",
            "tenant-a",
            Arc::new(move |env| {
                let s = Arc::clone(&seen_clone);
                Box::pin(async move {
                    s.lock()
                        .unwrap()
                        .push(format!("{}:{}", env.tenant_id, env.topic));
                })
            }),
            &fx,
        );

        let mut p_a = PrincipalContext::system();
        p_a.tenant_id = "tenant-a".into();
        let mut p_b = PrincipalContext::system();
        p_b.tenant_id = "tenant-b".into();

        futures::executor::block_on(async {
            bus.publish(EventEnvelope::new(
                "plan.updated",
                "plugin-a",
                &p_a,
                json!({}),
            ))
            .await;
            bus.publish(EventEnvelope::new(
                "plan.updated",
                "plugin-a",
                &p_b,
                json!({}),
            ))
            .await;
            assert_eq!(*seen.lock().unwrap(), vec!["tenant-a:plan.updated"]);

            fx.dispose().await;
            bus.publish(EventEnvelope::new(
                "plan.updated",
                "plugin-a",
                &p_a,
                json!({}),
            ))
            .await;
            assert_eq!(seen.lock().unwrap().len(), 1);
        });
    }

    #[test]
    fn request_reply_and_waterfall_intercept_unwind_cleanly() {
        let bus = HostEventBus::new();
        let fx = EffectStack::new();
        bus.handle(
            "math-plugin",
            "math.double",
            Arc::new(|env| {
                Box::pin(async move {
                    let n = env.payload.get("n").and_then(Value::as_i64).unwrap_or(0);
                    Ok(json!({ "result": n * 2 }))
                })
            }),
            &fx,
        )
        .unwrap();

        bus.intercept(
            "prompt.assemble",
            10,
            Arc::new(|mut env, next| {
                Box::pin(async move {
                    let mut arr = env
                        .payload
                        .get("sections")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    arr.push(json!("from-plugin"));
                    env.payload["sections"] = Value::Array(arr);
                    next(env).await
                })
            }),
            &fx,
        );

        let principal = PrincipalContext::system();
        futures::executor::block_on(async {
            let out = bus
                .request(EventEnvelope::new(
                    "math.double",
                    "caller",
                    &principal,
                    json!({ "n": 21 }),
                ))
                .await
                .unwrap();
            assert_eq!(out["result"], 42);

            let assembled = bus
                .run_intercept(
                    EventEnvelope::new(
                        "prompt.assemble",
                        "agent",
                        &principal,
                        json!({ "sections": ["base"] }),
                    ),
                    Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
                )
                .await
                .unwrap();
            assert_eq!(assembled["sections"], json!(["base", "from-plugin"]));

            fx.dispose().await;
            assert!(bus
                .request(EventEnvelope::new(
                    "math.double",
                    "caller",
                    &principal,
                    json!({ "n": 21 }),
                ))
                .await
                .is_err());
        });
    }

    #[test]
    fn audit_log_recursively_redacts_sensitive_payload_keys() {
        let bus = HostEventBus::new();
        let principal = PrincipalContext::system();
        futures::executor::block_on(async {
            bus.publish(EventEnvelope::new(
                "llm.configure",
                "caller",
                &principal,
                json!({
                    "provider": "openai",
                    "api_key": "sk-live-super-secret",
                    "nested": {
                        "authorization": "Bearer jwt-secret",
                        "password": "my-password",
                        "safe": "visible"
                    }
                }),
            ))
            .await;
        });
        let recent = bus.recent_events(None, 5);
        assert_eq!(recent.len(), 1);
        let preview = &recent[0].payload_preview;
        assert!(!preview.contains("sk-live-super-secret"));
        assert!(!preview.contains("jwt-secret"));
        assert!(!preview.contains("my-password"));
        assert!(preview.contains("[REDACTED]"));
        assert!(preview.contains("visible"));
    }
}
