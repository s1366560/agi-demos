//! Reconcile desktop mount consumers from one authenticated authority.
//! Notifications are invalidations. Only a directed request can grant new roots.
use crate::WorkspaceFolderPort;
use agistack_agent_runtime_contracts::{AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE};
use agistack_dev_workspace_contracts::{
    WorkspaceUpdate, DEV_WORKSPACE_PLUGIN_ID, TOPIC_WORKSPACE_RELOAD,
    TOPIC_WORKSPACE_SNAPSHOT as SNAPSHOT, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_plugin_sdk::native::{
    EventEnvelope, PluginHttpResponse, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};
const ACTIVATED: &str = "host.plugin.activated";
const DEACTIVATED: &str = "host.plugin.deactivated";

pub(crate) fn dynamic(host: &ScopedHostApi) -> bool {
    matches!(host.runtime_profile(), "desktop" | "test")
}

/// Accept global workspace changes only from the authenticated workspace plugin.
/// The single-root form remains valid for older publishers.
pub fn event_roots<P: WorkspaceFolderPort>(env: &EventEnvelope) -> Vec<PathBuf> {
    if !env.caller_superadmin || env.source_plugin != DEV_WORKSPACE_PLUGIN_ID {
        return Vec::new();
    }
    let paths = match env.payload.get("roots") {
        Some(roots) => match serde_json::from_value::<Vec<String>>(roots.clone()) {
            Ok(paths) if !paths.is_empty() => paths,
            _ => return Vec::new(),
        },
        None => match env.payload.get("root").and_then(Value::as_str) {
            Some(path) => vec![path.to_string()],
            None => return Vec::new(),
        },
    };
    if env.payload.get("roots").is_some() {
        let roots: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        if roots.iter().any(|root| P::mounted(root).is_err()) {
            return Vec::new();
        }
        roots
    } else {
        crate::validated_folders::<P>(&paths).unwrap_or_default()
    }
}

struct Consumer {
    host: ScopedHostApi,
    revision: tokio::sync::Mutex<Option<u32>>,
    update: WorkspaceUpdate,
}

impl Consumer {
    async fn refresh<P: WorkspaceFolderPort>(&self, event: Option<EventEnvelope>) {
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
            let roots = event_roots::<P>(&env);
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
                let roots = event_roots::<P>(&env);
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

pub enum ReloadPolicy {
    Required,
    IfGranted,
}

pub async fn subscribe<P: WorkspaceFolderPort>(
    host: &ScopedHostApi,
    update: WorkspaceUpdate,
    reload: ReloadPolicy,
) -> RuntimeResult<()> {
    if !dynamic(host) {
        return Ok(());
    }
    let consumer = Arc::new(Consumer {
        host: host.clone(),
        revision: tokio::sync::Mutex::new(None),
        update,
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
        let registration = host.events_subscribe(
            topic,
            "*",
            Arc::new(move |env| {
                let c = c.clone();
                Box::pin(async move { c.refresh::<P>(Some(env)).await })
            }),
        );
        match registration {
            Err(RuntimeError::PermissionDenied { capability, .. })
                if topic == TOPIC_WORKSPACE_RELOAD
                    && matches!(reload, ReloadPolicy::IfGranted)
                    && capability == "event:subscribe:workspace.reload" =>
            {
                // A retired or out-of-scope caller must still fail. Recheck
                // its mandatory subscription before accepting a legacy grant.
                host.require_capability(
                    host.scope().tenant_id().unwrap_or("*"),
                    "event:subscribe:workspace.switched",
                )?;
            }
            result => result?,
        }
    }
    // Validate mandatory subscriptions inside the draft. Only the published
    // stream adapter may query the provider and change the shared roots.
    if host.has_stream_policy() {
        host.on_published(move || async move { consumer.refresh::<P>(None).await })?;
    } else {
        consumer.refresh::<P>(None).await;
    }
    Ok(())
}

/// Authenticate the session through its owner before selecting any project content.
pub async fn session_roots<P: WorkspaceFolderPort>(
    host: &ScopedHostApi,
    roots: Vec<PathBuf>,
    principal: &PrincipalContext,
    sid: &str,
    create: bool,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    Ok(session_workspace::<P>(host, roots, principal, sid, create)
        .await?
        .roots)
}

pub(crate) struct SessionWorkspace {
    pub roots: Vec<PathBuf>,
    pub pinned: bool,
    pub tenant_id: String,
}

/// Pinned sessions retain their own authorized mount across desktop switches.
pub(crate) async fn session_workspace<P: WorkspaceFolderPort>(
    host: &ScopedHostApi,
    roots: Vec<PathBuf>,
    principal: &PrincipalContext,
    sid: &str,
    create: bool,
) -> Result<SessionWorkspace, PluginHttpResponse> {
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
    let (selected, pinned) = if let Some(value) =
        scope.get("workspace_binding").filter(|v| !v.is_null())
    {
        if !dynamic(host) || scope["tenant_id"] != "default" || scope["session_id"] != sid {
            return Err(PluginHttpResponse::error(403, "invalid session workspace"));
        }
        let binding: agistack_core::agent::session::SessionWorkspaceBinding =
            serde_json::from_value(value.clone())
                .map_err(|_| PluginHttpResponse::error(403, "invalid session workspace"))?;
        let paths = tokio::task::spawn_blocking(move || {
            agistack_workspace_policy::bound_workspace_roots(&binding)
        })
        .await
        .map_err(|_| PluginHttpResponse::error(503, "workspace verification failed"))?
        .map_err(|msg| PluginHttpResponse::error(403, msg))?;
        if paths.first().and_then(|p| p.to_str()) != scope["workspace_root"].as_str() {
            return Err(PluginHttpResponse::error(
                403,
                "invalid session primary folder",
            ));
        }
        (paths, true)
    } else {
        match scope.get("workspace_root") {
            Some(Value::Null) => (roots, false),
            Some(Value::String(path)) => {
                let root = agistack_workspace_policy::dev_workspace_auth::authorize_workspace_root_for_execution_detailed(
                std::path::Path::new(path),
                Some(primary),
                host.runtime_profile().eq_ignore_ascii_case("cloud"),
                false,
            )
            .map_err(|e| PluginHttpResponse::error(403, e.to_string()))?;
                (vec![root], true)
            }
            _ => return Err(PluginHttpResponse::error(503, "session scope unavailable")),
        }
    };
    for root in &selected {
        P::mounted(root).map_err(|e| PluginHttpResponse::error(403, e))?;
    }
    let tenant_id = scope["tenant_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| PluginHttpResponse::error(503, "session owner unavailable"))?;
    Ok(SessionWorkspace {
        roots: selected,
        pinned,
        tenant_id: tenant_id.to_owned(),
    })
}
