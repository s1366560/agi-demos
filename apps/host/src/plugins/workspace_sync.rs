//! Reconcile desktop mount consumers from one authenticated authority.
//! Notifications are invalidations. Only a directed request can grant new roots.
use super::agent_runtime::AGENT_RUNTIME_PLUGIN_ID;
use super::{dev_workspace::DEV_WORKSPACE_PLUGIN_ID, dev_workspace_registry::event_roots};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_WORKSPACE_RELOAD, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_runtime::{
    EventEnvelope, EventSubscribeSpec, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

pub(super) use agistack_dev_workspace_contracts::TOPIC_WORKSPACE_SNAPSHOT as SNAPSHOT;
const ACTIVATED: &str = "host.plugin.activated";
const DEACTIVATED: &str = "host.plugin.deactivated";

pub(super) fn dynamic(host: &ScopedHostApi) -> bool {
    matches!(host.runtime_profile(), "desktop" | "test")
}

pub(super) fn declare(m: &mut PluginManifestV2) {
    m.permissions
        .required
        .push(format!("event:request:{SNAPSHOT}"));
    for topic in [ACTIVATED, DEACTIVATED] {
        if !m.events.subscribes.iter().any(|s| s.topic == topic) {
            m.permissions
                .required
                .push(format!("event:subscribe:{topic}"));
            m.events.subscribes.push(EventSubscribeSpec {
                topic: topic.into(),
                description: "Reconcile the workspace provider lifecycle".into(),
            });
        }
    }
}

type Update = dyn Fn(Vec<PathBuf>, u32) + Send + Sync;
struct Consumer {
    host: ScopedHostApi,
    revision: tokio::sync::Mutex<Option<u32>>,
    update: Box<Update>,
}

impl Consumer {
    async fn refresh(&self, event: Option<EventEnvelope>) {
        let mut last = self.revision.lock().await;
        let mut reload = false;
        if let Some(env) = &event {
            match env.topic.as_str() {
                ACTIVATED | DEACTIVATED
                    if env.source_plugin == "host"
                        && env.payload["plugin_id"] == DEV_WORKSPACE_PLUGIN_ID => {}
                TOPIC_WORKSPACE_SWITCHED | TOPIC_WORKSPACE_RELOAD
                    if env.source_plugin == DEV_WORKSPACE_PLUGIN_ID && env.caller_superadmin =>
                {
                    reload = env.topic == TOPIC_WORKSPACE_RELOAD;
                    if !reload
                        && last.is_some_and(|r| {
                            env.payload["revision"]
                                .as_u64()
                                .is_some_and(|n| n <= u64::from(r))
                        })
                    {
                        return;
                    }
                }
                _ => return,
            }
        }
        let principal = PrincipalContext::system();
        let result = self
            .host
            .events_request_to(&principal, DEV_WORKSPACE_PLUGIN_ID, SNAPSHOT, json!({}))
            .await;
        if let Ok(payload) = result {
            let env = EventEnvelope::new(SNAPSHOT, DEV_WORKSPACE_PLUGIN_ID, &principal, payload);
            let roots = event_roots(&env);
            if let Some(revision) = env.payload["revision"]
                .as_u64()
                .and_then(|r| u32::try_from(r).ok())
            {
                if !roots.is_empty() && revision > 0 {
                    if last.is_none_or(|r| r < revision || (reload && r == revision)) {
                        (self.update)(roots, revision);
                        *last = Some(revision);
                    }
                    return;
                }
            }
        }
        // Legacy, authenticated publishers predate the versioned protocol.
        // Never accept this path after switching to an authoritative snapshot.
        if last.is_none() {
            let Some(env) = event else { return };
            if env.payload.get("revision").is_none() {
                let roots = event_roots(&env);
                if !roots.is_empty() {
                    (self.update)(roots, 0);
                    return;
                }
            }
        }
        (self.update)(Vec::new(), 0);
        *last = Some(last.unwrap_or_default());
    }
}

pub(super) async fn bind(
    host: &ScopedHostApi,
    update: impl Fn(Vec<PathBuf>, u32) + Send + Sync + 'static,
) -> RuntimeResult<()> {
    if !dynamic(host) {
        return Ok(());
    }
    let consumer = Arc::new(Consumer {
        host: host.clone(),
        revision: tokio::sync::Mutex::new(None),
        update: Box::new(update),
    });
    for topic in [
        ACTIVATED,
        DEACTIVATED,
        TOPIC_WORKSPACE_SWITCHED,
        TOPIC_WORKSPACE_RELOAD,
    ] {
        if !host
            .manifest()
            .events
            .subscribes
            .iter()
            .any(|s| s.topic == topic)
        {
            continue;
        }
        let c = consumer.clone();
        host.events_subscribe(
            topic,
            "*",
            Arc::new(move |env| {
                let c = c.clone();
                Box::pin(async move { c.refresh(Some(env)).await })
            }),
        )?;
    }
    consumer.refresh(None).await;
    Ok(())
}

/// Authenticate the session through its owner before selecting any project content.
pub(super) async fn session_roots(
    host: &ScopedHostApi,
    roots: Vec<PathBuf>,
    principal: &PrincipalContext,
    sid: &str,
    create: bool,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    let scope = host
        .events_request_to(
            principal,
            AGENT_RUNTIME_PLUGIN_ID,
            TOPIC_AGENT_CMD_AUTHORIZE,
            json!({"session_id":sid,"create_if_missing":create,"include_workspace":true}),
        )
        .await
        .map_err(|err| match err {
            RuntimeError::PermissionDenied { reason, .. } => PluginHttpResponse::error(403, reason),
            RuntimeError::Other(msg) if msg.contains("not found") => {
                PluginHttpResponse::error(404, msg)
            }
            err => PluginHttpResponse::error(503, err.to_string()),
        })?;
    let Some(primary) = roots.first() else {
        return Err(PluginHttpResponse::error(503, "workspace unavailable"));
    };
    let selected = match scope.get("workspace_root") {
        Some(Value::Null) => roots,
        Some(Value::String(path)) => {
            let root = super::dev_workspace_auth::authorize_workspace_root_for_execution_detailed(
                std::path::Path::new(path),
                Some(primary),
                host.runtime_profile().eq_ignore_ascii_case("cloud"),
                false,
            )
            .map_err(|e| PluginHttpResponse::error(403, e.to_string()))?;
            vec![root]
        }
        _ => return Err(PluginHttpResponse::error(503, "session scope unavailable")),
    };
    for root in &selected {
        super::dev_workspace_fs::validate_mounted_root(root)
            .map_err(|e| PluginHttpResponse::error(403, e))?;
    }
    Ok(selected)
}
