//! Configuration and key-management HTTP routes (`POST /configure`,
//! `DELETE /providers/{provider_id}/key`) for `agistack.llm-router`.
//!
//! Uses exclusively `ScopedHostApi::secret_{get,set,delete}` and `ScopedHostApi::model_bind`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use agistack_harness::event_contracts::TOPIC_LLM_REBIND;
use agistack_llm::ModelsDevCatalog;
use agistack_llm_router_contracts::{ConfigureLlmProviderRequest, ConfigureLlmProviderResponse};
use agistack_plugin_sdk::native::{
    route_handler, EffectState, PluginHttpResponse, RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::json;

use crate::plugin::llm_catalog_routes::require_cloud_superadmin;
use crate::plugin::llm_secrets::{
    build_model_from_settings_via_host, provider_secret_slots, resolve_provider_api_key_via_host,
    EndpointKey, HostModelBuildContext, LLM_SECRET_TENANT,
};
use crate::plugin::realtime::{publish_realtime_rebound, sync_realtime_after_key_change};
use crate::plugin::{
    binding::{active_binding, PreviousBinding},
    llm_catalog_dto::LlmRouteDeps,
};
use agistack_llm_router_contracts::BoundModelHandle;

fn map_runtime_error(context: &str, err: RuntimeError) -> PluginHttpResponse {
    let status = match &err {
        RuntimeError::PermissionDenied { .. } => 403,
        _ => 503,
    };
    PluginHttpResponse::error(status, context)
}

pub fn register_llm_config_routes(
    host: &ScopedHostApi,
    deps: LlmRouteDeps,
    is_cloud: bool,
) -> RuntimeResult<()> {
    // 7. POST /configure — zero-friction API-key-only provider/model configuration
    {
        let d = deps.clone();
        let host_c = host.clone();
        host.routes_register(
            "POST",
            "/configure",
            route_handler(move |req| {
                let d_c = d.clone();
                let h = host_c.clone();
                async move {
                    if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                        return resp;
                    }
                    let body: ConfigureLlmProviderRequest = match req.json_body() {
                        Ok(v) => v,
                        Err(e) => return PluginHttpResponse::error(400, e),
                    };
                    let writer = d_c.write_gate.lock().await;
                    if !h.is_current() {
                        return PluginHttpResponse::error(409, "model configuration changed owner");
                    }
                    let provider_raw = body.provider_id.trim();
                    if provider_raw.is_empty() {
                        return PluginHttpResponse::error(400, "provider_id must not be empty");
                    }
                    let canonical = ModelsDevCatalog::canonical_provider_id(provider_raw);
                    let catalog = d_c.registry.snapshot();

                    let fresh_key = body
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|k| !k.is_empty() && *k != "[REDACTED]");

                    let needs_vault_save = fresh_key.is_some()
                        && !matches!(canonical.as_str(), "local" | "ollama" | "auto");

                    let model_override = body.model.as_deref().unwrap_or("").trim();
                    let base_override = body
                        .base_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());

                    let super::llm_secrets::RouterModel {
                        selection: (resolved_provider, resolved_model, port, intel),
                        endpoint,
                    } = match build_model_from_settings_via_host(
                        &canonical,
                        model_override,
                        base_override,
                        fresh_key,
                        HostModelBuildContext {
                            host: &h,
                            image_resolver: d_c.image_resolver.clone(),
                            catalog: &catalog,
                            allow_loopback: d_c.allow_loopback,
                        },
                    )
                    .await
                    {
                        Ok(sel) => sel,
                        Err(err) => return PluginHttpResponse::error(400, err),
                    };

                    let target =
                        EndpointKey::for_model(&catalog, &canonical, model_override, base_override);
                    let key = fresh_key.filter(|_| needs_vault_save);
                    let key_saved = key.is_some();

                    let is_responses = resolved_provider == "openai_responses";
                    let prov_meta = catalog.provider(if is_responses {
                        "openai"
                    } else {
                        resolved_provider.as_str()
                    });
                    let model_meta = prov_meta.and_then(|p| p.models.get(&resolved_model));
                    let provider_name = if is_responses {
                        "OpenAI Responses".to_string()
                    } else {
                        prov_meta
                            .map(|p| p.display_name().to_string())
                            .unwrap_or_else(|| resolved_provider.clone())
                    };
                    let model_name = model_meta
                        .map(|m| m.display_name().to_string())
                        .unwrap_or_else(|| resolved_model.clone());
                    let effective_base_url = base_override
                        .map(str::to_string)
                        .or_else(|| {
                            if is_responses {
                                Some("https://api.openai.com/v1".to_string())
                            } else {
                                prov_meta
                                    .and_then(|p| p.resolve_endpoint(model_meta, None).ok())
                                    .map(|ep| ep.base_url)
                            }
                        })
                        .unwrap_or_default();

                    if body.activate {
                        let context_limit = catalog
                            .provider(&resolved_provider)
                            .and_then(|prov| prov.models.get(&resolved_model))
                            .map(|m| m.context_limit())
                            .filter(|&n| n > 0);
                        let binding = active_binding(
                            &resolved_provider,
                            &resolved_model,
                            base_override.unwrap_or(""),
                        );
                        let undo = match PreviousBinding::persist(&h, binding, &target, key).await {
                            Ok(undo) => undo,
                            Err(err) => {
                                return map_runtime_error(
                                    "failed to persist active model configuration",
                                    err,
                                )
                            }
                        };
                        let commit = {
                            let _guard = d_c
                                .rebind_commit_lock
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            if h.effects().state() != EffectState::Active {
                                Err(RuntimeError::Other("service inactive".into()))
                            } else {
                                h.model_bind(
                                    resolved_provider.clone(),
                                    resolved_model.clone(),
                                    intel,
                                    context_limit.map(|n| n as usize),
                                    Arc::new(BoundModelHandle(port)),
                                )
                                .map(|()| {
                                    let next_gen =
                                        d_c.rebind_gen.fetch_add(1, Ordering::AcqRel) + 1;
                                    *d_c.active_meta.write().unwrap_or_else(|e| e.into_inner()) =
                                        (resolved_provider.clone(), resolved_model.clone(), intel);
                                    *d_c.active_base_url
                                        .write()
                                        .unwrap_or_else(|e| e.into_inner()) =
                                        base_override.unwrap_or("").to_string();
                                    *d_c.bound_endpoint
                                        .write()
                                        .unwrap_or_else(|e| e.into_inner()) = endpoint;
                                    d_c.committed_gen.store(next_gen, Ordering::Release);
                                    next_gen
                                })
                            }
                        };
                        let my_gen = match commit {
                            Ok(generation) => generation,
                            Err(err) => {
                                if undo.rollback(&h).await.is_err() {
                                    return PluginHttpResponse::error(
                                        503,
                                        "previous configuration could not be restored",
                                    );
                                }
                                return map_runtime_error("failed to bind active model", err);
                            }
                        };
                        if d_c.rebind_gen.load(Ordering::Acquire) == my_gen {
                            let _ = h.settings_edit(|next_settings| {
                                if let Some(obj) = next_settings.as_object_mut() {
                                    obj.insert("provider".into(), json!(resolved_provider));
                                    obj.insert("model".into(), json!(resolved_model));
                                    obj.insert(
                                        "base_url".into(),
                                        json!(base_override.unwrap_or("")),
                                    );
                                    obj.insert("api_key".into(), json!(""));
                                }
                            });
                        }

                        let rt_event = if key_saved {
                            sync_realtime_after_key_change(&d_c, &h, &canonical).await
                        } else {
                            None
                        };
                        drop(writer);
                        if d_c.rebind_gen.load(Ordering::Acquire) == my_gen {
                            let _ = h
                                .events_publish(
                                    &req.principal,
                                    TOPIC_LLM_REBIND,
                                    json!({
                                        "provider": resolved_provider,
                                        "model": resolved_model,
                                        "llm_intelligence": intel,
                                        "context_limit": context_limit,
                                    }),
                                )
                                .await;
                        }
                        if let Some(ev) = rt_event {
                            publish_realtime_rebound(&h, &req.principal, &ev).await;
                        }
                    } else if let Some(key) = key {
                        if let Err(err) = target.save(&h, key).await {
                            return map_runtime_error(
                                "failed to persist provider credentials",
                                err,
                            );
                        }
                        let rt_event = sync_realtime_after_key_change(&d_c, &h, &canonical).await;
                        drop(writer);
                        if let Some(ev) = rt_event {
                            publish_realtime_rebound(&h, &req.principal, &ev).await;
                        }
                    }

                    let key_source = match target.resolve(&h, &catalog).await {
                        Some((_, src, _)) => src.to_string(),
                        None => "none".to_string(),
                    };

                    PluginHttpResponse::ok_json(&ConfigureLlmProviderResponse {
                        ok: true,
                        provider_id: resolved_provider.clone(),
                        provider_name: provider_name.clone(),
                        model_id: resolved_model.clone(),
                        model_name,
                        base_url: effective_base_url,
                        llm_intelligence: intel,
                        key_saved,
                        key_source,
                        message: if body.activate {
                            format!("Active model switched to {provider_name} ({resolved_model}).")
                        } else {
                            format!("Saved credentials for {provider_name}.")
                        },
                    })
                }
            }),
        )?;
    }

    // 8. DELETE /providers/{provider_id}/key
    {
        let d = deps;
        let host_c = host.clone();
        host.routes_register(
            "DELETE",
            "/providers/{provider_id}/key",
            route_handler(move |req| {
                let d_c = d.clone();
                let h = host_c.clone();
                async move {
                    if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                        return resp;
                    }
                    let Some(raw_id) = req.param("provider_id") else {
                        return PluginHttpResponse::error(400, "missing provider_id path param");
                    };
                    let writer = d_c.write_gate.lock().await;
                    if !h.is_current() {
                        return PluginHttpResponse::error(409, "model configuration changed owner");
                    }
                    let canonical = ModelsDevCatalog::canonical_provider_id(raw_id);
                    for slot in provider_secret_slots(&canonical) {
                        if let Err(err) = h.secret_delete(LLM_SECRET_TENANT, &slot).await {
                            return map_runtime_error(
                                "failed to remove provider API key from vault",
                                err,
                            );
                        }
                    }
                    let rt_event = sync_realtime_after_key_change(&d_c, &h, &canonical).await;
                    drop(writer);
                    if let Some(ev) = rt_event {
                        publish_realtime_rebound(&h, &req.principal, &ev).await;
                    }
                    let catalog = d_c.registry.snapshot();
                    let key_source =
                        match resolve_provider_api_key_via_host(&h, &canonical, &catalog).await {
                            Some((_, src, _)) => src,
                            None => "none",
                        };
                    PluginHttpResponse::ok_json(&json!({
                        "provider_id": canonical,
                        "removed": true,
                        "key_source": key_source,
                    }))
                }
            }),
        )?;
    }

    Ok(())
}
