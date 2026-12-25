//! HTTP route registrations for `agistack.cloud-sandbox`.

use std::sync::Arc;

use agistack_cloud_sandbox_contracts::{
    CloudSandboxInstanceDto, CloudSandboxStatusDto, ConfigureCloudSandboxRequest,
    SandboxProviderSummaryDto, TestCloudSandboxResponse,
};
use agistack_harness::event_contracts::TOPIC_SANDBOX_PROVIDER_REBOUND;
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, PrincipalContext, RuntimeResult, ScopedHostApi,
};
use agistack_sandbox_provider::{
    CloudSandboxProvider, CubeSandboxProvider, DockerCloudSandboxProvider, SandboxLifecycleMode,
    SandboxProviderError, WorkspacePersistenceMode,
};
use serde_json::json;

use crate::config::{
    map_caps, map_lease, parse_persistence_mode, persistence_mode_wire_str,
    SECRET_CUBESANDBOX_API_KEY, STORAGE_KEY_RUNTIME_CONFIG,
};
use crate::plugin::{CloudSandboxPlugin, CloudSandboxState};

fn json_err(status: u16, msg: impl Into<String>) -> PluginHttpResponse {
    PluginHttpResponse::json(status, &json!({ "error": msg.into() }))
}

async fn restore_secret(h: &ScopedHostApi, prev_key: Option<&str>) {
    match prev_key {
        Some(key) => {
            let _ = h
                .secret_set("default", SECRET_CUBESANDBOX_API_KEY, key)
                .await;
        }
        None => {
            let _ = h.secret_delete("default", SECRET_CUBESANDBOX_API_KEY).await;
        }
    }
}

async fn restore_stored_config(h: &ScopedHostApi, prev_stored: Option<serde_json::Value>) {
    match prev_stored {
        Some(val) => {
            let _ = h
                .storage_set("default", STORAGE_KEY_RUNTIME_CONFIG, val)
                .await;
        }
        None => {
            let _ = h
                .storage_delete("default", STORAGE_KEY_RUNTIME_CONFIG)
                .await;
        }
    }
}

fn provider_err_response(err: SandboxProviderError) -> PluginHttpResponse {
    let status = match &err {
        SandboxProviderError::NotFound(_) | SandboxProviderError::VolumeNotFound(_) => 404,
        SandboxProviderError::Conflict(_) | SandboxProviderError::VolumeInUse(_) => 409,
        SandboxProviderError::InvalidConfig(_) | SandboxProviderError::DurabilityViolation(_) => {
            400
        }
        SandboxProviderError::Unsupported(_, _) => 501,
        SandboxProviderError::Unavailable(_, _) | SandboxProviderError::Transport(_) => 503,
        SandboxProviderError::Execution(_) => 500,
    };
    json_err(status, err.to_string())
}

pub(crate) fn register_routes(
    host: &ScopedHostApi,
    shared: &Arc<CloudSandboxState>,
    extra_providers: &[Arc<dyn CloudSandboxProvider>],
) -> RuntimeResult<()> {
    // GET /status
    {
        let st = Arc::clone(shared);
        let h = host.clone();
        host.routes_register(
            "GET",
            "/status",
            route_handler(move |req| {
                let st = Arc::clone(&st);
                let h = h.clone();
                async move {
                    let cfg = st
                        .config
                        .read()
                        .map(|g| g.clone())
                        .unwrap_or_else(|e| e.into_inner().clone());
                    let active = st.manager.active_provider();
                    let fb = st.manager.fallback_status();
                    let caps = active.capabilities();
                    let persistence_mode = st.manager.persistence_mode();
                    let durable_workspace_supported = persistence_mode
                        == WorkspacePersistenceMode::DurableVolume
                        && caps.supports_durable_workspace;
                    let has_key = h
                        .secret_get("default", SECRET_CUBESANDBOX_API_KEY)
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|k| !k.trim().is_empty());
                    let count = st.manager.list_leases(Some(&req.principal.tenant_id)).len();
                    let dto = CloudSandboxStatusDto {
                        active_provider: active.provider_id().to_string(),
                        effective_provider: fb.effective_provider,
                        fallback_provider: fb.fallback_provider,
                        fallback_enabled: fb.fallback_enabled,
                        degraded: fb.degraded,
                        fallback_reason: fb.fallback_reason,
                        display_name: active.display_name().to_string(),
                        lifecycle: cfg.lifecycle,
                        persistence_mode: persistence_mode_wire_str(persistence_mode).to_string(),
                        durable_workspace_supported,
                        idle_timeout_secs: cfg.idle_timeout_secs,
                        allow_internet_access: cfg.allow_internet_access,
                        remote_fs_enabled: caps.supports_remote_fs,
                        cubesandbox_api_url: cfg.cubesandbox_api_url,
                        cubesandbox_domain: cfg.cubesandbox_domain,
                        cubesandbox_proxy_node_ip: cfg.cubesandbox_proxy_node_ip,
                        cubesandbox_proxy_port: cfg.cubesandbox_proxy_port,
                        cubesandbox_template_id: cfg.cubesandbox_template_id,
                        cubesandbox_has_api_key: has_key,
                        docker_image: cfg.docker_image,
                        active_sandbox_count: count,
                        capabilities: map_caps(caps),
                    };
                    PluginHttpResponse::ok_json(&dto)
                }
            }),
        )?;
    }

    // GET /providers
    {
        let st = Arc::clone(shared);
        host.routes_register(
            "GET",
            "/providers",
            route_handler(move |_req| {
                let st = Arc::clone(&st);
                async move {
                    let active_id = st.manager.active_provider_id();
                    let providers: Vec<SandboxProviderSummaryDto> = st
                        .manager
                        .registry()
                        .list()
                        .into_iter()
                        .map(|p| SandboxProviderSummaryDto {
                            active: p.provider_id() == active_id,
                            provider_id: p.provider_id().to_string(),
                            display_name: p.display_name().to_string(),
                            capabilities: map_caps(p.capabilities()),
                        })
                        .collect();
                    PluginHttpResponse::ok_json(&json!({ "providers": providers }))
                }
            }),
        )?;
    }

    // POST /configure (hot-switch provider, persist non-secret config, refresh all registry providers)
    {
        let st = Arc::clone(shared);
        let h = host.clone();
        let extra = extra_providers.to_vec();
        host.routes_register(
            "POST",
            "/configure",
            route_handler(move |req| {
                let st = Arc::clone(&st);
                let h = h.clone();
                let extra = extra.clone();
                async move {
                    let _configure_guard = st.configure_lock.lock().await;
                    let transition = st.manager.lock_runtime_transition().await;
                    let body: ConfigureCloudSandboxRequest =
                        match serde_json::from_slice(&req.body) {
                            Ok(v) => v,
                            Err(e) => {
                                return json_err(400, format!("invalid configure payload: {e}"));
                            }
                        };

                    let prev_cfg = st
                        .config
                        .read()
                        .map(|g| g.clone())
                        .unwrap_or_else(|e| e.into_inner().clone());
                    let mut next_cfg = prev_cfg.clone();
                    next_cfg.apply_configure_request(&body);

                    let target_mode = match body.persistence_mode.as_deref() {
                        Some(raw) => match parse_persistence_mode(raw) {
                            Ok(mode) => mode,
                            Err(msg) => return json_err(400, msg),
                        },
                        None => match next_cfg.resolved_persistence_mode() {
                            Ok(mode) => mode,
                            Err(msg) => return json_err(400, msg),
                        },
                    };

                    // Unconditionally reject local-host fallback targets even when fallback is disabled.
                    if let Some(fb) = next_cfg.fallback_provider.as_deref() {
                        let fb_norm = fb.trim().to_ascii_lowercase();
                        if fb_norm == "os_local" || fb_norm == "local" {
                            return json_err(
                                400,
                                "fallback_provider cannot target local host execution ('os_local'/'local')",
                            );
                        }
                    }

                    // Enforce DurableVolume mode invariants fail-closed before mutating state or KV.
                    if target_mode == WorkspacePersistenceMode::DurableVolume {
                        if body.fallback_enabled == Some(true) {
                            return json_err(
                                400,
                                "durable_volume mode forbids automatic fallback degradation (fallback_enabled must be false)",
                            );
                        }
                        if body
                            .fallback_provider
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty())
                        {
                            return json_err(
                                400,
                                "durable_volume mode forbids configuring a fallback_provider (docker/dind/ephemeral downgrade is disabled)",
                            );
                        }
                        if SandboxLifecycleMode::parse(&next_cfg.lifecycle)
                            == SandboxLifecycleMode::Ephemeral
                        {
                            return json_err(
                                400,
                                "durable_volume mode requires lifecycle 'per_session'; 'ephemeral' is forbidden",
                            );
                        }
                    }
                    next_cfg.normalize_for_mode(target_mode);

                    // Validate candidate secret value and provider configs without mutating state.
                    let prev_stored_json = h
                        .storage_get("default", STORAGE_KEY_RUNTIME_CONFIG)
                        .await
                        .ok()
                        .flatten();
                    let existing_key = h
                        .secret_get("default", SECRET_CUBESANDBOX_API_KEY)
                        .await
                        .ok()
                        .flatten();
                    let prev_cube_cfg =
                        CloudSandboxPlugin::build_cube_config(&prev_cfg, existing_key.clone());
                    let prev_docker_cfg = CloudSandboxPlugin::build_docker_config(
                        &prev_cfg,
                        &st.docker_hardening,
                    );
                    let effective_key = match body.cubesandbox_api_key.as_deref() {
                        Some(raw) if raw.trim().is_empty() => None,
                        Some(raw) => Some(raw.trim().to_string()),
                        None => existing_key.clone(),
                    };

                    let next_cube_cfg =
                        CloudSandboxPlugin::build_cube_config(&next_cfg, effective_key);
                    if let Err(e) = CubeSandboxProvider::validate_config(&next_cube_cfg) {
                        return json_err(400, format!("invalid cubesandbox config: {e}"));
                    }
                    let next_docker_cfg = CloudSandboxPlugin::build_docker_config(
                        &next_cfg,
                        &st.docker_hardening,
                    );
                    if let Err(e) = DockerCloudSandboxProvider::validate_config(&next_docker_cfg) {
                        return json_err(400, format!("invalid docker sandbox config: {e}"));
                    }

                    let (reg, new_provider) = match CloudSandboxPlugin::assemble_registry(
                        &st.cube_provider,
                        &st.docker_provider,
                        &extra,
                        &next_cfg.active_provider,
                    ) {
                        Ok(pair) => pair,
                        Err(e) => return json_err(400, e.to_string()),
                    };

                    let session_cfg = next_cfg.build_session_config();

                    // Validate provider durability, lifecycle, active leases, unresolved durable
                    // create intents, and writable-volume reservations atomically while provisioning
                    // is quiesced under `transition`.
                    if let Err(e) = transition.validate(target_mode, &new_provider, &session_cfg) {
                        return provider_err_response(e);
                    }

                    // Reject unregistered fallback_provider fail-closed when fallback is enabled.
                    if next_cfg.fallback_enabled {
                        if let Some(fb) = next_cfg.fallback_provider.as_deref() {
                            if reg.get(fb).is_none() {
                                return json_err(
                                    400,
                                    format!(
                                        "unknown fallback sandbox provider '{}'; available: {:?}",
                                        fb,
                                        reg.ids()
                                    ),
                                );
                            }
                        }
                    }

                    let prev_mgr_snapshot = transition.snapshot();
                    let secret_updated = body.cubesandbox_api_key.is_some();

                    // Persist secret only after all validation & transition preconditions pass.
                    if let Some(raw_key) = body.cubesandbox_api_key.as_deref() {
                        if raw_key.trim().is_empty() {
                            let _ = h.secret_delete("default", SECRET_CUBESANDBOX_API_KEY).await;
                        } else if let Err(e) = h
                            .secret_set("default", SECRET_CUBESANDBOX_API_KEY, raw_key.trim())
                            .await
                        {
                            return json_err(500, e.to_string());
                        }
                    }

                    // Persist non-secret runtime configuration across host/plugin restarts.
                    let cfg_val = match serde_json::to_value(&next_cfg) {
                        Ok(v) => v,
                        Err(e) => {
                            if secret_updated {
                                restore_secret(&h, existing_key.as_deref()).await;
                            }
                            return json_err(500, format!("serialize config: {e}"));
                        }
                    };
                    if let Err(e) = h
                        .storage_set("default", STORAGE_KEY_RUNTIME_CONFIG, cfg_val)
                        .await
                    {
                        if secret_updated {
                            restore_secret(&h, existing_key.as_deref()).await;
                        }
                        return json_err(500, format!("failed to persist sandbox config: {e}"));
                    }

                    // Apply validated config in-place; roll back persisted & live state on any error
                    // so live manager state and persisted KV never diverge.
                    let apply_err: Option<PluginHttpResponse> = if let Err(e) =
                        st.cube_provider.reconfigure(next_cube_cfg)
                    {
                        Some(json_err(500, format!("failed to reconfigure cubesandbox: {e}")))
                    } else if let Err(e) = st.docker_provider.reconfigure(next_docker_cfg) {
                        Some(json_err(500, format!("failed to reconfigure docker: {e}")))
                    } else if let Err(e) = transition.apply(
                        reg.list(),
                        Arc::clone(&new_provider),
                        session_cfg,
                        target_mode,
                    ) {
                        Some(provider_err_response(e))
                    } else if let Err(e) = CloudSandboxPlugin::bind_manager(&h, &st.manager) {
                        Some(json_err(500, e.to_string()))
                    } else {
                        None
                    };

                    if let Some(err_resp) = apply_err {
                        let _ = st.cube_provider.reconfigure(prev_cube_cfg);
                        let _ = st.docker_provider.reconfigure(prev_docker_cfg);
                        transition.restore(prev_mgr_snapshot);
                        let _ = CloudSandboxPlugin::bind_manager(&h, &st.manager);
                        restore_stored_config(&h, prev_stored_json).await;
                        if secret_updated {
                            restore_secret(&h, existing_key.as_deref()).await;
                        }
                        return err_resp;
                    }

                    if let Ok(mut guard) = st.config.write() {
                        *guard = next_cfg;
                    }
                    drop(transition);

                    let durable_workspace_supported = target_mode
                        == WorkspacePersistenceMode::DurableVolume
                        && new_provider.capabilities().supports_durable_workspace;

                    let _ = h
                        .events_publish(
                            &PrincipalContext::system(),
                            TOPIC_SANDBOX_PROVIDER_REBOUND,
                            json!({
                                "provider_id": new_provider.provider_id(),
                                "display_name": new_provider.display_name(),
                                "persistence_mode": persistence_mode_wire_str(target_mode),
                            }),
                        )
                        .await;

                    PluginHttpResponse::ok_json(&json!({
                        "ok": true,
                        "active_provider": new_provider.provider_id(),
                        "display_name": new_provider.display_name(),
                        "persistence_mode": persistence_mode_wire_str(target_mode),
                        "durable_workspace_supported": durable_workspace_supported,
                    }))
                }
            }),
        )?;
    }

    // POST /test
    {
        let st = Arc::clone(shared);
        host.routes_register(
            "POST",
            "/test",
            route_handler(move |_req| {
                let st = Arc::clone(&st);
                async move {
                    match st.manager.health_check().await {
                        Ok(health) => {
                            let resp = TestCloudSandboxResponse {
                                provider_id: health.provider_id,
                                healthy: health.healthy,
                                latency_ms: health.latency_ms,
                                message: health.message,
                            };
                            PluginHttpResponse::ok_json(&resp)
                        }
                        Err(e) => json_err(500, e.to_string()),
                    }
                }
            }),
        )?;
    }

    // GET /sandboxes
    {
        let st = Arc::clone(shared);
        host.routes_register(
            "GET",
            "/sandboxes",
            route_handler(move |req| {
                let st = Arc::clone(&st);
                async move {
                    let sandboxes: Vec<CloudSandboxInstanceDto> = st
                        .manager
                        .list_leases(Some(&req.principal.tenant_id))
                        .into_iter()
                        .map(map_lease)
                        .collect();
                    PluginHttpResponse::ok_json(&json!({ "sandboxes": sandboxes }))
                }
            }),
        )?;
    }

    // POST /sandboxes/{sandbox_id}/pause
    {
        let st = Arc::clone(shared);
        host.routes_register(
            "POST",
            "/sandboxes/{sandbox_id}/pause",
            route_handler(move |req| {
                let st = Arc::clone(&st);
                async move {
                    let sandbox_id = req
                        .path_params
                        .get("sandbox_id")
                        .cloned()
                        .unwrap_or_default();
                    match st
                        .manager
                        .pause_sandbox_by_id(&req.principal.tenant_id, &sandbox_id)
                        .await
                    {
                        Ok(()) => PluginHttpResponse::ok_json(&json!({
                            "ok": true,
                            "sandbox_id": sandbox_id,
                            "state": "paused",
                        })),
                        Err(e) => provider_err_response(e),
                    }
                }
            }),
        )?;
    }

    // POST /sandboxes/{sandbox_id}/resume
    {
        let st = Arc::clone(shared);
        host.routes_register(
            "POST",
            "/sandboxes/{sandbox_id}/resume",
            route_handler(move |req| {
                let st = Arc::clone(&st);
                async move {
                    let sandbox_id = req
                        .path_params
                        .get("sandbox_id")
                        .cloned()
                        .unwrap_or_default();
                    match st
                        .manager
                        .resume_sandbox_by_id(&req.principal.tenant_id, &sandbox_id)
                        .await
                    {
                        Ok(lease) => PluginHttpResponse::ok_json(&map_lease(lease)),
                        Err(e) => provider_err_response(e),
                    }
                }
            }),
        )?;
    }

    // DELETE /sandboxes/{sandbox_id}
    {
        let st = Arc::clone(shared);
        host.routes_register(
            "DELETE",
            "/sandboxes/{sandbox_id}",
            route_handler(move |req| {
                let st = Arc::clone(&st);
                async move {
                    let sandbox_id = req
                        .path_params
                        .get("sandbox_id")
                        .cloned()
                        .unwrap_or_default();
                    match st
                        .manager
                        .destroy_sandbox_by_id(&req.principal.tenant_id, &sandbox_id)
                        .await
                    {
                        Ok(()) => PluginHttpResponse::ok_json(&json!({
                            "ok": true,
                            "sandbox_id": sandbox_id,
                        })),
                        Err(e) => provider_err_response(e),
                    }
                }
            }),
        )?;
    }

    Ok(())
}
