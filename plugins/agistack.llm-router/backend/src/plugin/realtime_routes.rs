//! HTTP route handlers (`GET /realtime`, `POST /realtime`) for the optional Realtime
//! multimodal model slot in `agistack.llm-router`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use agistack_llm_router_contracts::{
    ConfigureRealtimeModelRequest, RealtimeModelStatusDto, RealtimeProviderStatusDto,
};
use agistack_plugin_sdk::native::{
    route_handler, EffectState, PluginHttpResponse, RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::Value;

use crate::plugin::llm_catalog_dto::LlmRouteDeps;
use crate::plugin::llm_catalog_routes::require_cloud_superadmin;
use crate::plugin::llm_secrets::LLM_SECRET_TENANT;
use crate::plugin::realtime::{
    build_bound_handle, has_realtime_vault_key, publish_realtime_rebound,
    validate_custom_realtime_base_url, PersistedRealtimeBinding, RealtimeProvider,
    RealtimeRebindEvent, RealtimeSlotState, REALTIME_BINDING_STORAGE_KEY,
};

async fn build_realtime_status_dto(
    deps: &LlmRouteDeps,
    host: &ScopedHostApi,
    can_configure: bool,
) -> RealtimeModelStatusDto {
    let snapshot = deps
        .realtime_state
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    let mut providers = Vec::with_capacity(RealtimeProvider::ALL.len());
    for prov in RealtimeProvider::ALL {
        let key_available = has_realtime_vault_key(host, prov).await.unwrap_or(false);
        providers.push(RealtimeProviderStatusDto {
            id: prov.canonical_id().to_string(),
            name: prov.display_name().to_string(),
            default_model: prov.default_model().to_string(),
            default_base_url: prov.default_base_url().to_string(),
            key_available,
            key_source: if key_available { "vault" } else { "none" }.to_string(),
        });
    }

    let Some(binding) = snapshot.persisted else {
        return RealtimeModelStatusDto {
            can_configure: Some(can_configure),
            configured: false,
            bound: false,
            provider: None,
            model: None,
            base_url: None,
            effective_base_url: None,
            key_available: false,
            key_source: "none".to_string(),
            status_message: None,
            providers,
        };
    };

    let prov_enum = RealtimeProvider::parse(&binding.provider);
    let key_available = providers
        .iter()
        .find(|p| p.id == binding.provider)
        .is_some_and(|p| p.key_available);
    let effective_base_url = binding
        .base_url
        .clone()
        .or_else(|| prov_enum.map(|p| p.default_base_url().to_string()));
    let status_message = if !snapshot.bound {
        Some(if !key_available {
            format!(
                "Saved vault API key for '{}' is missing; realtime slot is currently unbound.",
                binding.provider
            )
        } else {
            "Realtime model is not currently bound.".to_string()
        })
    } else {
        None
    };

    RealtimeModelStatusDto {
        can_configure: Some(can_configure),
        configured: true,
        bound: snapshot.bound,
        provider: Some(binding.provider),
        model: Some(binding.model),
        base_url: binding.base_url,
        effective_base_url,
        key_available,
        key_source: if key_available { "vault" } else { "none" }.to_string(),
        status_message,
        providers,
    }
}

fn map_realtime_runtime_error(context: &str, err: RuntimeError) -> PluginHttpResponse {
    let status = match &err {
        RuntimeError::PermissionDenied { .. } => 403,
        _ => 503,
    };
    PluginHttpResponse::error(status, context)
}

async fn restore_realtime_kv(host: &ScopedHostApi, previous: Option<Value>) -> RuntimeResult<()> {
    if let Some(prev) = previous {
        host.storage_set(LLM_SECRET_TENANT, REALTIME_BINDING_STORAGE_KEY, prev)
            .await
    } else {
        let _ = host
            .storage_delete(LLM_SECRET_TENANT, REALTIME_BINDING_STORAGE_KEY)
            .await?;
        Ok(())
    }
}

pub fn register_realtime_routes(
    host: &ScopedHostApi,
    deps: LlmRouteDeps,
    is_cloud: bool,
) -> RuntimeResult<()> {
    // GET /realtime
    {
        let d = deps.clone();
        let host_c = host.clone();
        host.routes_register(
            "GET",
            "/realtime",
            route_handler(move |req| {
                let d_c = d.clone();
                let h = host_c.clone();
                async move {
                    let can_configure = require_cloud_superadmin(is_cloud, &req.principal)
                        .is_none()
                        && h.check_principal_permission(
                            &req.principal,
                            "agistack.llm-router:configure",
                        )
                        .is_ok();
                    PluginHttpResponse::ok_json(
                        &build_realtime_status_dto(&d_c, &h, can_configure).await,
                    )
                }
            }),
        )?;
    }

    // POST /realtime
    {
        let d = deps;
        let host_c = host.clone();
        host.routes_register(
            "POST",
            "/realtime",
            route_handler(move |req| {
                let d_c = d.clone();
                let h = host_c.clone();
                async move {
                    if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                        return resp;
                    }
                    let body: ConfigureRealtimeModelRequest = match req.json_body() {
                        Ok(v) => v,
                        Err(e) => return PluginHttpResponse::error(400, e),
                    };
                    let writer = d_c.write_gate.lock().await;
                    if !h.is_current() {
                        return PluginHttpResponse::error(
                            409,
                            "realtime model configuration changed owner",
                        );
                    }
                    if let Err(err) = h.require_execution_capability("llm:bind") {
                        return map_realtime_runtime_error(
                            "missing llm:bind capability for realtime model",
                            err,
                        );
                    }

                    let provider_trimmed = body
                        .provider
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let model_trimmed = body
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let base_trimmed = body
                        .base_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());

                    let is_clear = body.clear
                        || (provider_trimmed.is_none()
                            && model_trimmed.is_none()
                            && base_trimmed.is_none());

                    if is_clear {
                        let prev_kv = match h
                            .storage_get(LLM_SECRET_TENANT, REALTIME_BINDING_STORAGE_KEY)
                            .await
                        {
                            Ok(v) => v,
                            Err(err) => {
                                return map_realtime_runtime_error(
                                    "failed to read realtime model configuration",
                                    err,
                                )
                            }
                        };
                        if let Err(err) = h
                            .storage_delete(LLM_SECRET_TENANT, REALTIME_BINDING_STORAGE_KEY)
                            .await
                        {
                            return map_realtime_runtime_error(
                                "failed to clear realtime model configuration",
                                err,
                            );
                        }
                        let unbind_res = {
                            let _guard = d_c
                                .rebind_commit_lock
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            if h.effects().state() != EffectState::Active {
                                Err(RuntimeError::Other("service inactive".into()))
                            } else {
                                h.realtime_model_unbind().map(|()| {
                                    d_c.realtime_gen.fetch_add(1, Ordering::AcqRel);
                                    *d_c.realtime_state
                                        .write()
                                        .unwrap_or_else(|e| e.into_inner()) =
                                        RealtimeSlotState::default();
                                })
                            }
                        };
                        if let Err(err) = unbind_res {
                            if restore_realtime_kv(&h, prev_kv).await.is_err() {
                                return PluginHttpResponse::error(
                                    503,
                                    "previous realtime configuration could not be restored",
                                );
                            }
                            return map_realtime_runtime_error(
                                "failed to unbind realtime model",
                                err,
                            );
                        }
                        drop(writer);
                        publish_realtime_rebound(&h, &req.principal, &RealtimeRebindEvent::Unbound)
                            .await;
                        return PluginHttpResponse::ok_json(
                            &build_realtime_status_dto(&d_c, &h, true).await,
                        );
                    }

                    let Some(raw_provider) = provider_trimmed else {
                        return PluginHttpResponse::error(
                            400,
                            "provider is required when configuring a realtime model",
                        );
                    };
                    let Some(provider) = RealtimeProvider::parse(raw_provider) else {
                        return PluginHttpResponse::error(
                            400,
                            "unsupported realtime provider (expected 'google'/'gemini' or 'openai')",
                        );
                    };

                    if let Some(model_str) = model_trimmed {
                        if model_str.len() > 256 || model_str.chars().any(char::is_control) {
                            return PluginHttpResponse::error(
                                400,
                                "invalid realtime model identifier (max 256 bytes, no control characters)",
                            );
                        }
                    }

                    let base_url =
                        match validate_custom_realtime_base_url(base_trimmed, d_c.allow_loopback) {
                            Ok(url) => url,
                            Err(msg) => return PluginHttpResponse::error(400, msg),
                        };

                    let key_available = match has_realtime_vault_key(&h, provider).await {
                        Ok(v) => v,
                        Err(err) => {
                            return map_realtime_runtime_error(
                                "failed to access credential vault for realtime provider",
                                err,
                            )
                        }
                    };
                    if !key_available {
                        return PluginHttpResponse::error(
                            400,
                            format!(
                                "missing API key in credential vault for realtime provider '{}' (save a key in Providers first)",
                                provider.canonical_id()
                            ),
                        );
                    }

                    let model = model_trimmed
                        .unwrap_or_else(|| provider.default_model())
                        .to_string();
                    let persisted = PersistedRealtimeBinding {
                        provider: provider.canonical_id().to_string(),
                        model,
                        base_url,
                    };
                    let persisted_json = match serde_json::to_value(&persisted) {
                        Ok(val) => val,
                        Err(_) => {
                            return PluginHttpResponse::error(
                                500,
                                "failed to serialize realtime model configuration",
                            )
                        }
                    };

                    let prev_kv = match h
                        .storage_get(LLM_SECRET_TENANT, REALTIME_BINDING_STORAGE_KEY)
                        .await
                    {
                        Ok(v) => v,
                        Err(err) => {
                            return map_realtime_runtime_error(
                                "failed to read previous realtime model configuration",
                                err,
                            )
                        }
                    };
                    if let Err(err) = h
                        .storage_set(
                            LLM_SECRET_TENANT,
                            REALTIME_BINDING_STORAGE_KEY,
                            persisted_json,
                        )
                        .await
                    {
                        return map_realtime_runtime_error(
                            "failed to persist realtime model configuration",
                            err,
                        );
                    }

                    let bind_res = {
                        let _guard = d_c
                            .rebind_commit_lock
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if h.effects().state() != EffectState::Active {
                            Err(RuntimeError::Other("service inactive".into()))
                        } else {
                            let prev_gen = d_c.realtime_gen.fetch_add(1, Ordering::AcqRel);
                            let next_gen = prev_gen + 1;
                            let handle = build_bound_handle(
                                &h,
                                provider,
                                &persisted,
                                d_c.allow_loopback,
                                Arc::clone(&d_c.realtime_gen),
                                next_gen,
                            );
                            let bound = h.realtime_model_bind(
                                persisted.provider.clone(),
                                persisted.model.clone(),
                                persisted.base_url.clone(),
                                handle,
                            );
                            if bound.is_ok() {
                                *d_c.realtime_state
                                    .write()
                                    .unwrap_or_else(|e| e.into_inner()) = RealtimeSlotState {
                                    persisted: Some(persisted.clone()),
                                    bound: true,
                                };
                            } else {
                                d_c.realtime_gen.store(prev_gen, Ordering::Release);
                            }
                            bound
                        }
                    };
                    if let Err(err) = bind_res {
                        if restore_realtime_kv(&h, prev_kv).await.is_err() {
                            return PluginHttpResponse::error(
                                503,
                                "previous realtime configuration could not be restored",
                            );
                        }
                        return map_realtime_runtime_error("failed to bind realtime model", err);
                    }

                    drop(writer);
                    publish_realtime_rebound(
                        &h,
                        &req.principal,
                        &RealtimeRebindEvent::Bound(persisted),
                    )
                    .await;
                    PluginHttpResponse::ok_json(&build_realtime_status_dto(&d_c, &h, true).await)
                }
            }),
        )?;
    }

    Ok(())
}
