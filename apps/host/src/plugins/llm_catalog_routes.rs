//! HTTP route handlers for `agistack.llm-router` powered by `models.dev`.

use agistack_api::contracts_llm::{
    ConfigureLlmProviderRequest, ConfigureLlmProviderResponse, ModelsDevCanonicalModelDto,
    ModelsDevCatalogResponseDto, ModelsDevModelDto, ModelsDevModelProviderOfferingDto,
    ModelsDevProviderDetailDto, TestLlmRequest, TestLlmResponse,
};
use agistack_harness::event_contracts::TOPIC_LLM_REBIND;
use agistack_llm::{probe_provider_models, ModelsDevCatalog, ModelsDevModel, ModelsDevProvider};
use agistack_runtime::{
    route_handler, PluginHttpResponse, PrincipalContext, RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Value};

use crate::plugins::llm_catalog_dto::{
    build_model_dto, build_provider_summary, build_status_dto, model_sort_key, sync_status_dto,
};
pub use crate::plugins::llm_catalog_dto::{LlmRouteDeps, ACTIVE_BINDING_STORAGE_KEY};
use crate::wiring::{
    build_model_from_settings_with_catalog, ordered_catalog_provider_ids, resolve_provider_api_key,
    resolve_provider_config_for_probe, vault_key_for_provider, ModelBuildContext,
};

fn require_cloud_superadmin(
    is_cloud: bool,
    principal: &PrincipalContext,
) -> Option<PluginHttpResponse> {
    if is_cloud && !principal.is_platform_superadmin() {
        Some(PluginHttpResponse::error(
            403,
            "forbidden: platform superadmin required for cloud llm-router administration",
        ))
    } else {
        None
    }
}

/// Extract the exact HTTP status code from a classified `CoreError::Llm` provider error
/// (`PROVIDER_FAILURE: HTTP <status> ...`) so arbitrary upstream response bodies can never
/// spoof a `404` or `405` missing-`/models` verdict.
fn probe_error_http_status(err: &agistack_core::ports::CoreError) -> Option<u16> {
    let agistack_core::ports::CoreError::Llm(msg) = err else {
        return None;
    };
    let rest = msg.strip_prefix("PROVIDER_FAILURE: HTTP ")?;
    let digits = rest.split_whitespace().next()?;
    digits.parse::<u16>().ok()
}

pub fn register_llm_routes(
    host: &ScopedHostApi,
    deps: LlmRouteDeps,
    is_cloud: bool,
) -> RuntimeResult<()> {
    // 1. GET /status
    {
        let d = deps.clone();
        host.routes_register(
            "GET",
            "/status",
            route_handler(move |_| {
                let d_c = d.clone();
                async move { PluginHttpResponse::ok_json(&build_status_dto(&d_c)) }
            }),
        )?;
    }

    // 2. POST /test
    {
        let d = deps.clone();
        host.routes_register(
            "POST",
            "/test",
            route_handler(move |req| {
                let d_c = d.clone();
                async move {
                    if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                        return resp;
                    }
                    let started = std::time::Instant::now();
                    let body: TestLlmRequest = match req.json_body() {
                        Ok(val) => val,
                        Err(e) => return PluginHttpResponse::error(400, e),
                    };
                    let provider_norm = body.provider.trim().to_ascii_lowercase();
                    let model_str = body.model.as_deref().unwrap_or("");
                    let catalog = d_c.registry.snapshot();

                    if matches!(provider_norm.as_str(), "local" | "auto") {
                        let res = build_model_from_settings_with_catalog(
                            &provider_norm,
                            model_str,
                            body.base_url.as_deref(),
                            body.api_key.as_deref(),
                            ModelBuildContext {
                                vault: d_c.vault.as_deref(),
                                image_resolver: d_c.image_resolver.clone(),
                                audit_log: None,
                                catalog: &catalog,
                                allow_loopback: d_c.allow_loopback,
                            },
                        );
                        return match res {
                            Ok((p, m, _, _)) => PluginHttpResponse::ok_json(&TestLlmResponse {
                                ok: true,
                                provider: p.clone(),
                                model: m.clone(),
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: format!("Provider '{p}' ({m}) configured cleanly."),
                                available_models: Vec::new(),
                            }),
                            Err(e) => PluginHttpResponse::ok_json(&TestLlmResponse {
                                ok: false,
                                provider: provider_norm,
                                model: model_str.to_string(),
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: e,
                                available_models: Vec::new(),
                            }),
                        };
                    }

                    let (cfg, prov_id, model_id, _) = match resolve_provider_config_for_probe(
                        &provider_norm,
                        model_str,
                        body.base_url.as_deref(),
                        body.api_key.as_deref(),
                        d_c.vault.as_deref(),
                        &catalog,
                        d_c.allow_loopback,
                    ) {
                        Ok(v) => v,
                        Err(e) => {
                            return PluginHttpResponse::ok_json(&TestLlmResponse {
                                ok: false,
                                provider: provider_norm,
                                model: model_str.to_string(),
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: e,
                                available_models: Vec::new(),
                            });
                        }
                    };

                    let lookup_id = if prov_id == "openai_responses" {
                        "openai"
                    } else {
                        prov_id.as_str()
                    };
                    let catalog_models: Vec<String> = catalog
                        .provider(lookup_id)
                        .map(|p| {
                            let mut ids: Vec<String> = p
                                .models
                                .values()
                                .filter(|m| m.is_chat_eligible())
                                .map(|m| m.id.clone())
                                .collect();
                            ids.sort();
                            ids
                        })
                        .unwrap_or_default();

                    match probe_provider_models(&cfg).await {
                        Ok(mut live_models) => {
                            if live_models.is_empty() {
                                live_models = catalog_models;
                            }
                            let count = live_models.len();
                            PluginHttpResponse::ok_json(&TestLlmResponse {
                                ok: true,
                                provider: prov_id.clone(),
                                model: model_id.clone(),
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: format!(
                                    "Connected to '{prov_id}' ({model_id}); discovered {count} models."
                                ),
                                available_models: live_models,
                            })
                        }
                        Err(err) => {
                            let err_text = err.to_string();
                            let is_ssrf = err_text.contains("SSRF_DENIED");
                            let missing_models_route =
                                matches!(probe_error_http_status(&err), Some(404 | 405));
                            if !is_ssrf && missing_models_route && !catalog_models.is_empty() {
                                PluginHttpResponse::ok_json(&TestLlmResponse {
                                    ok: true,
                                    provider: prov_id.clone(),
                                    model: model_id.clone(),
                                    latency_ms: started.elapsed().as_millis() as u64,
                                    message: format!(
                                        "Endpoint '{prov_id}' ({model_id}) configured cleanly (catalog metadata used; /models not exposed)."
                                    ),
                                    available_models: catalog_models,
                                })
                            } else {
                                PluginHttpResponse::ok_json(&TestLlmResponse {
                                    ok: false,
                                    provider: prov_id,
                                    model: model_id,
                                    latency_ms: started.elapsed().as_millis() as u64,
                                    message: err_text,
                                    available_models: catalog_models,
                                })
                            }
                        }
                    }
                }
            }),
        )?;
    }

    // 3. GET /catalog
    {
        let d = deps.clone();
        host.routes_register(
            "GET",
            "/catalog",
            route_handler(move |req| {
                let d_c = d.clone();
                async move {
                    let catalog = d_c.registry.snapshot();
                    let sync = d_c.registry.status();
                    let (active_provider, active_model, intel) = d_c
                        .slot
                        .inner
                        .read()
                        .map(|g| (g.0.clone(), g.1.clone(), g.3))
                        .unwrap_or_else(|_| ("local".into(), "echo".into(), false));
                    let active_base_url = d_c
                        .active_base_url
                        .read()
                        .map(|g| g.clone())
                        .unwrap_or_default();

                    let needle = req
                        .query_param("q")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_ascii_lowercase);
                    let configured_only = req.query_param("configured_only") == Some("true");
                    let supported_only = req.query_param("supported_only") == Some("true");

                    let mut providers = Vec::new();
                    for pid in ordered_catalog_provider_ids(&catalog) {
                        let Some(prov) = catalog.provider(&pid) else {
                            continue;
                        };
                        let summary = build_provider_summary(
                            prov,
                            &sync.base_url,
                            &active_provider,
                            &catalog,
                            d_c.vault.as_deref(),
                        );
                        if configured_only && !summary.configured {
                            continue;
                        }
                        if supported_only && !summary.supported {
                            continue;
                        }
                        if let Some(q) = &needle {
                            let matches_provider = summary.id.to_ascii_lowercase().contains(q)
                                || summary.name.to_ascii_lowercase().contains(q)
                                || summary
                                    .env
                                    .iter()
                                    .any(|e| e.to_ascii_lowercase().contains(q))
                                || prov.models.values().any(|m| {
                                    m.id.to_ascii_lowercase().contains(q)
                                        || m.name.to_ascii_lowercase().contains(q)
                                });
                            if !matches_provider {
                                continue;
                            }
                        }
                        providers.push(summary);
                    }

                    // Keep active and configured providers at the top while preserving priority order.
                    providers.sort_by_key(|p| {
                        (
                            u8::from(!p.active),
                            u8::from(!p.configured),
                            u8::from(!p.supported),
                        )
                    });

                    PluginHttpResponse::ok_json(&ModelsDevCatalogResponseDto {
                        status: sync_status_dto(sync),
                        active_provider,
                        active_model,
                        active_base_url,
                        llm_intelligence: intel,
                        providers,
                    })
                }
            }),
        )?;
    }

    // 4. GET /catalog/providers/{provider_id}
    {
        let d = deps.clone();
        host.routes_register(
            "GET",
            "/catalog/providers/{provider_id}",
            route_handler(move |req| {
                let d_c = d.clone();
                async move {
                    let Some(raw_id) = req.param("provider_id") else {
                        return PluginHttpResponse::error(400, "missing provider_id path param");
                    };
                    let catalog = d_c.registry.snapshot();
                    let sync = d_c.registry.status();
                    let Some(provider) = catalog.provider(raw_id) else {
                        return PluginHttpResponse::error(
                            404,
                            format!("provider '{raw_id}' not found in models.dev catalog"),
                        );
                    };
                    let active_provider = d_c
                        .slot
                        .inner
                        .read()
                        .map(|g| g.0.clone())
                        .unwrap_or_else(|_| "local".into());

                    let needle = req
                        .query_param("q")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_ascii_lowercase);
                    let req_tools = req.query_param("tool_call") == Some("true");
                    let req_vision = req.query_param("vision") == Some("true");
                    let req_reasoning = req.query_param("reasoning") == Some("true");
                    let include_deprecated = req.query_param("include_deprecated") == Some("true");

                    let mut models: Vec<&ModelsDevModel> = provider
                        .models
                        .values()
                        .filter(|m| {
                            if !include_deprecated && m.is_deprecated() {
                                return false;
                            }
                            if req_tools && !m.tool_call {
                                return false;
                            }
                            if req_vision && !m.supports_vision() {
                                return false;
                            }
                            if req_reasoning && !m.reasoning {
                                return false;
                            }
                            if let Some(q) = &needle {
                                let hay = format!(
                                    "{} {} {} {}",
                                    m.id,
                                    m.name,
                                    m.family.as_deref().unwrap_or(""),
                                    m.description.as_deref().unwrap_or("")
                                )
                                .to_ascii_lowercase();
                                if !hay.contains(q) {
                                    return false;
                                }
                            }
                            true
                        })
                        .collect();

                    models.sort_by(|a, b| {
                        model_sort_key(b)
                            .cmp(&model_sort_key(a))
                            .then_with(|| a.id.cmp(&b.id))
                    });

                    let provider_dto = build_provider_summary(
                        provider,
                        &sync.base_url,
                        &active_provider,
                        &catalog,
                        d_c.vault.as_deref(),
                    );
                    let model_dtos: Vec<ModelsDevModelDto> = models
                        .into_iter()
                        .map(|m| build_model_dto(&provider.id, m, &sync.base_url))
                        .collect();

                    PluginHttpResponse::ok_json(&ModelsDevProviderDetailDto {
                        provider: provider_dto,
                        models: model_dtos,
                    })
                }
            }),
        )?;
    }

    // 5. GET /catalog/models
    {
        let d = deps.clone();
        host.routes_register(
            "GET",
            "/catalog/models",
            route_handler(move |req| {
                let d_c = d.clone();
                async move {
                    let catalog = d_c.registry.snapshot();
                    let sync = d_c.registry.status();
                    let query = req.query_param("q");
                    let req_tools = req.query_param("tool_call") == Some("true");
                    let req_vision = req.query_param("vision") == Some("true");
                    let req_reasoning = req.query_param("reasoning") == Some("true");
                    let limit = req
                        .query_param("limit")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(60)
                        .clamp(1, 200);

                    let entries = catalog.search_canonical_models(
                        query,
                        req_tools,
                        req_vision,
                        req_reasoning,
                        limit,
                    );

                    let out: Vec<ModelsDevCanonicalModelDto> = entries
                        .into_iter()
                        .map(|entry| {
                            let lab_logo_url = entry
                                .lab
                                .as_deref()
                                .map(|l| ModelsDevCatalog::lab_logo_url(&sync.base_url, l));
                            let providers = entry
                                .offerings
                                .into_iter()
                                .map(|off| {
                                    let prov_meta = catalog.provider(&off.provider_id);
                                    let supported = prov_meta
                                        .map(ModelsDevProvider::is_runtime_supported)
                                        .unwrap_or(false);
                                    let configured = resolve_provider_api_key(
                                        &off.provider_id,
                                        &catalog,
                                        d_c.vault.as_deref(),
                                    )
                                    .is_some();
                                    ModelsDevModelProviderOfferingDto {
                                        provider_logo_url: ModelsDevCatalog::logo_url(
                                            &sync.base_url,
                                            &off.provider_id,
                                        ),
                                        provider_id: off.provider_id,
                                        provider_name: off.provider_name,
                                        model_id: off.model_id,
                                        configured,
                                        supported,
                                        cost_input: off.model.cost.as_ref().and_then(|c| c.input),
                                        cost_output: off.model.cost.as_ref().and_then(|c| c.output),
                                        context_limit: off.model.context_limit(),
                                        output_limit: off.model.output_limit(),
                                    }
                                })
                                .collect();

                            ModelsDevCanonicalModelDto {
                                id: entry.id,
                                name: entry.name,
                                description: entry.description,
                                lab: entry.lab,
                                lab_logo_url,
                                family: entry.family,
                                reasoning: entry.reasoning,
                                tool_call: entry.tool_call,
                                attachment: entry.attachment,
                                open_weights: entry.open_weights,
                                context_limit: entry.context_limit,
                                output_limit: entry.output_limit,
                                providers,
                            }
                        })
                        .collect();

                    PluginHttpResponse::ok_json(&out)
                }
            }),
        )?;
    }

    // 6. POST /catalog/refresh
    {
        let d = deps.clone();
        host.routes_register(
            "POST",
            "/catalog/refresh",
            route_handler(move |req| {
                let d_c = d.clone();
                async move {
                    if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                        return resp;
                    }
                    let custom_url = req.json_value().ok().and_then(|body| {
                        body.get("base_url")
                            .or_else(|| body.get("catalog_url"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    });
                    match d_c
                        .registry
                        .refresh_with_base_url(custom_url.as_deref())
                        .await
                    {
                        Ok(status) => PluginHttpResponse::ok_json(&sync_status_dto(status)),
                        Err(err) => PluginHttpResponse::json(
                            502,
                            &json!({
                                "error": err,
                                "status": sync_status_dto(d_c.registry.status()),
                            }),
                        ),
                    }
                }
            }),
        )?;
    }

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
                    if needs_vault_save && d_c.vault.is_none() {
                        return PluginHttpResponse::error(
                            500,
                            "encrypted credential vault is unavailable",
                        );
                    }

                    let model_override = body.model.as_deref().unwrap_or("").trim();
                    let base_override = body
                        .base_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());

                    let (resolved_provider, resolved_model, port, intel) =
                        match build_model_from_settings_with_catalog(
                            &canonical,
                            model_override,
                            base_override,
                            fresh_key,
                            ModelBuildContext {
                                vault: d_c.vault.as_deref(),
                                image_resolver: d_c.image_resolver.clone(),
                                audit_log: None,
                                catalog: &catalog,
                                allow_loopback: d_c.allow_loopback,
                            },
                        ) {
                            Ok(sel) => sel,
                            Err(err) => return PluginHttpResponse::error(400, err),
                        };

                    let mut key_saved = false;
                    if let (true, Some(key), Some(vault)) =
                        (needs_vault_save, fresh_key, d_c.vault.as_deref())
                    {
                        if let Err(err) = vault.put(&vault_key_for_provider(&canonical), key) {
                            return PluginHttpResponse::error(
                                500,
                                format!("failed to persist API key to vault: {err}"),
                            );
                        }
                        key_saved = true;
                    }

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
                        if let Ok(mut g) = d_c.slot.inner.write() {
                            *g = (
                                resolved_provider.clone(),
                                resolved_model.clone(),
                                port,
                                intel,
                            );
                        }
                        if let Ok(mut g) = d_c.active_base_url.write() {
                            *g = base_override.unwrap_or("").to_string();
                        }

                        // Persist host-global active non-secret binding under "default" so
                        // LlmRouterPlugin::activate restores it across restarts regardless of
                        // which tenant the superadmin authenticated from.
                        let _ = h
                            .storage_set(
                                "default",
                                ACTIVE_BINDING_STORAGE_KEY,
                                json!({
                                    "provider": resolved_provider,
                                    "model": resolved_model,
                                    "base_url": base_override.unwrap_or(""),
                                }),
                            )
                            .await;

                        // Keep plugin Volatile settings in sync without ever writing plaintext API keys.
                        let mut next_settings = h.settings_get();
                        if let Some(obj) = next_settings.as_object_mut() {
                            obj.insert("provider".into(), json!(resolved_provider));
                            obj.insert("model".into(), json!(resolved_model));
                            obj.insert("base_url".into(), json!(base_override.unwrap_or("")));
                            obj.insert("api_key".into(), json!(""));
                        }
                        let _ = h.settings_update(next_settings);

                        let context_limit = catalog
                            .provider(&resolved_provider)
                            .and_then(|prov| prov.models.get(&resolved_model))
                            .map(|model_meta| model_meta.context_limit())
                            .filter(|&n| n > 0);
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

                    let key_source = match resolve_provider_api_key(
                        &resolved_provider,
                        &catalog,
                        d_c.vault.as_deref(),
                    ) {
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
        host.routes_register(
            "DELETE",
            "/providers/{provider_id}/key",
            route_handler(move |req| {
                let d_c = d.clone();
                async move {
                    if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                        return resp;
                    }
                    let Some(raw_id) = req.param("provider_id") else {
                        return PluginHttpResponse::error(400, "missing provider_id path param");
                    };
                    let canonical = ModelsDevCatalog::canonical_provider_id(raw_id);
                    if let Some(vault) = d_c.vault.as_deref() {
                        let _ = vault.clear(&vault_key_for_provider(&canonical));
                        if canonical == "google" {
                            let _ = vault.clear("provider:gemini:api_key");
                        }
                    }
                    let catalog = d_c.registry.snapshot();
                    let key_source = match resolve_provider_api_key(
                        &canonical,
                        &catalog,
                        d_c.vault.as_deref(),
                    ) {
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

#[cfg(test)]
#[path = "llm_catalog_routes_tests.rs"]
mod tests;
