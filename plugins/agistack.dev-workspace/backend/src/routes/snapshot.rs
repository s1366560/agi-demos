//! Desktop owns its scoped settings, including upgrades from path-keyed profiles.
use std::sync::Arc;

use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_dev_workspace_contracts::{
    TOPIC_WORKSPACE_SNAPSHOT as SNAPSHOT, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_plugin_sdk::native::{
    PluginHttpResponse, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::json;

use super::WorkspaceRoutes;
use crate::{validated_folders, WorkspaceFolderPort, WorkspaceRegistryState};

impl<P: WorkspaceFolderPort> WorkspaceRoutes<P> {
    pub(super) async fn restore(
        &self,
        host: &ScopedHostApi,
        initial: Option<WorkspaceRegistryState<P>>,
    ) -> RuntimeResult<()> {
        let poison = || RuntimeError::Other("workspace lock poisoned".into());
        // A hot successor must not replay an older snapshot across a live write.
        if let Some(mut state) = initial {
            let _serial = self.mutations.write().await;
            if let Some(saved) = host.storage_get("default", "workspaces").await? {
                state = state.restore(saved).map_err(RuntimeError::Other)?;
            }
            if host.has_stream_policy() {
                let routes = self.clone();
                let api = host.clone();
                host.on_published(move || async move {
                    let _serial = routes.mutations.write().await;
                    let Some(data) = routes.state.read().ok().map(|s| s.persist_json()) else {
                        return;
                    };
                    if api.is_current()
                        && api
                            .storage_set("default", "workspaces", data)
                            .await
                            .is_err()
                    {
                        tracing::warn!("workspace settings unavailable after publication");
                    }
                })?;
            } else {
                host.storage_set("default", "workspaces", state.persist_json())
                    .await?;
            }
            (self.set_terminal_roots)(state.active_roots());
            *self.state.write().map_err(|_| poison())? = state;
        }
        let registry = self.state.clone();
        let api = host.clone();
        host.events_handle(
            SNAPSHOT,
            Arc::new(move |env| {
                let registry = registry.clone();
                let api = api.clone();
                Box::pin(async move {
                    if !env.caller_superadmin || env.tenant_id != "default" {
                        return Err(RuntimeError::PermissionDenied {
                            plugin: env.source_plugin,
                            capability: SNAPSHOT.into(),
                            reason: "desktop workspace requires platform authorization".into(),
                        });
                    }
                    if env.payload["bot_workspaces"] == true {
                        if env.source_plugin != "agistack.tools-workspace" {
                            return Err(RuntimeError::PermissionDenied {
                                plugin: env.source_plugin,
                                capability: SNAPSHOT.into(),
                                reason: "workspace candidate caller denied".into(),
                            });
                        }
                        api.check_principal_permission(
                            &env.to_principal(),
                            "agistack.dev-workspace:read",
                        )?;
                        return super::selection::bot_snapshot(
                            &registry,
                            env.payload.get("binding"),
                        )
                        .await;
                    }
                    if let Some(value) = env.payload.get("selection") {
                        if !matches!(
                            env.source_plugin.as_str(),
                            AGENT_RUNTIME_PLUGIN_ID | "agistack.skills-rules"
                        ) {
                            return Err(RuntimeError::PermissionDenied {
                                plugin: env.source_plugin,
                                capability: SNAPSHOT.into(),
                                reason: "workspace selection caller denied".into(),
                            });
                        }
                        let Ok(selection) = serde_json::from_value(value.clone()) else {
                            return Ok(
                                json!({"status": 400, "error": "invalid workspace selection"}),
                            );
                        };
                        return Ok(
                            match super::selection::resolve(&registry, selection).await {
                                Ok(binding) => json!({"binding": binding}),
                                Err((status, error)) => json!({"status": status, "error": error}),
                            },
                        );
                    }
                    let state = registry.read().map_err(|_| poison())?;
                    for root in state.active_roots() {
                        P::mounted(&root).map_err(RuntimeError::Other)?;
                    }
                    Ok(state.event_payload())
                })
            }),
        )
    }

    // Serialize updates through publication so slow storage cannot reorder
    // root changes observed by the tool, skill, workflow or deliverable plugins.
    pub(super) async fn update_workspace(
        &self,
        host: &ScopedHostApi,
        principal: &PrincipalContext,
        revision: Option<u32>,
        update: impl FnOnce(&mut WorkspaceRegistryState<P>) -> Result<bool, (u16, String)>,
    ) -> PluginHttpResponse {
        if !principal.is_platform_superadmin() || principal.tenant_id != "default" {
            return PluginHttpResponse::error(403, "workspace changes require platform superadmin");
        }
        let _serial = self.mutations.write().await;
        if !host.is_current() {
            return PluginHttpResponse::error(409, "workspace replaced");
        }
        let mut next = match self.state.read() {
            Ok(state) => state.clone(),
            Err(_) => return PluginHttpResponse::error(500, "workspace lock poisoned"),
        };
        if revision.is_some_and(|v| v != next.revision) {
            return PluginHttpResponse::error(409, "workspace revision changed");
        }
        let Some(revision) = next.revision.checked_add(1) else {
            return PluginHttpResponse::error(409, "workspace revision exhausted");
        };
        next.revision = revision;
        let active = match update(&mut next) {
            Ok(active) => active,
            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
        };
        let roots = next.active_roots();
        if active {
            match validated_folders::<P>(&next.active_root_strings()) {
                Ok(canonical) if canonical == roots => (),
                Ok(_) => return PluginHttpResponse::error(403, "workspace folder target changed"),
                Err((code, msg)) => return PluginHttpResponse::error(code, msg),
            }
        }
        if let Err(err) = host.require_capability(
            "default",
            &format!("event:publish:{TOPIC_WORKSPACE_SWITCHED}"),
        ) {
            return PluginHttpResponse::error(403, err.to_string());
        }
        if let Err(err) = host
            .storage_set(&principal.tenant_id, "workspaces", next.persist_json())
            .await
        {
            tracing::warn!(tenant = %principal.tenant_id, error = %err, "failed to persist workspaces");
            return PluginHttpResponse::error(500, "failed to persist workspaces");
        }
        let dto = next.snapshot_dto();
        let payload = next.event_payload();
        match self.state.write() {
            Ok(mut state) => *state = next,
            Err(_) => return PluginHttpResponse::error(500, "workspace lock poisoned"),
        }
        if active {
            (self.set_terminal_roots)(roots);
        }
        if let Err(err) = host
            .events_publish(principal, TOPIC_WORKSPACE_SWITCHED, payload)
            .await
        {
            tracing::warn!(error = %err, "failed to publish workspace change");
            return PluginHttpResponse::error(503, "workspace change notification failed");
        }
        PluginHttpResponse::ok_json(&dto)
    }
}
