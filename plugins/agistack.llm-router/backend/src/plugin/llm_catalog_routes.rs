//! Read, probe, and catalog HTTP route handlers for `agistack.llm-router` powered by `models.dev`.

use agistack_llm::{probe_provider_models, ModelsDevCatalog, ModelsDevModel, ModelsDevProvider};
use agistack_llm_router_contracts::{
    ModelsDevCanonicalModelDto, ModelsDevCatalogResponseDto, ModelsDevModelDto,
    ModelsDevModelProviderOfferingDto, ModelsDevProviderDetailDto, TestLlmRequest, TestLlmResponse,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, PrincipalContext, RuntimeResult, ScopedHostApi,
};
use serde::Deserialize;
use serde_json::json;

use crate::plugin::llm_catalog_config_routes::register_llm_config_routes;
use crate::plugin::llm_catalog_dto::{
    build_model_dto, build_provider_summary_via_host, build_status_dto_via_host, model_sort_key,
    sync_status_dto,
};
pub use crate::plugin::llm_catalog_dto::{LlmRouteDeps, ACTIVE_BINDING_STORAGE_KEY};
use crate::plugin::llm_secrets::{
    build_model_from_settings_via_host, resolve_provider_api_key_via_host,
    resolve_provider_config_for_probe_via_host, HostModelBuildContext,
};
use crate::plugin::ordered_catalog_provider_ids;

pub(crate) fn require_cloud_superadmin(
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
pub(super) fn probe_error_http_status(err: &agistack_core::ports::CoreError) -> Option<u16> {
    let agistack_core::ports::CoreError::Llm(msg) = err else {
        return None;
    };
    let rest = msg
        .strip_prefix("PROVIDER_FAILURE: HTTP ")
        .or_else(|| msg.strip_prefix("AUTH_ERROR: HTTP "))
        .or_else(|| msg.strip_prefix("RATE_LIMITED: HTTP "))?;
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
        let host_c = host.clone();
        host.routes_register(
            "GET",
            "/status",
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
                        &build_status_dto_via_host(&d_c, &h, can_configure).await,
                    )
                }
            }),
        )?;
    }

    // 2. POST /test
    {
        let d = deps.clone();
        let host_c = host.clone();
        host.routes_register(
            "POST",
            "/test",
            route_handler(move |req| {
                let d_c = d.clone();
                let h = host_c.clone();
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
                        let res = build_model_from_settings_via_host(
                            &provider_norm,
                            model_str,
                            body.base_url.as_deref(),
                            body.api_key.as_deref(),
                            HostModelBuildContext {
                                network: &d_c.network.policy,
                                host: &h,
                                image_resolver: d_c.image_resolver.clone(),
                                catalog: &catalog,
                                allow_loopback: d_c.allow_loopback,
                            },
                        )
                        .await;
                        return match res {
                            Ok(super::llm_secrets::RouterModel { selection: (p, m, _, _), .. }) => PluginHttpResponse::ok_json(&TestLlmResponse {
                                connection_verified: Some(false),
                                ok: true,
                                provider: p.clone(),
                                model: m.clone(),
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: format!("Provider '{p}' ({m}) configured cleanly."),
                                available_models: Vec::new(),
                            }),
                            Err(e) => PluginHttpResponse::ok_json(&TestLlmResponse {
                                connection_verified: Some(false),
                                ok: false,
                                provider: provider_norm,
                                model: model_str.to_string(),
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: e,
                                available_models: Vec::new(),
                            }),
                        };
                    }

                    let (cfg, prov_id, model_id, _) = match resolve_provider_config_for_probe_via_host(
                        &h,
                        &provider_norm,
                        model_str,
                        body.base_url.as_deref(),
                        body.api_key.as_deref(),
                        &catalog,
                        d_c.allow_loopback,
                    )
                    .await
                    {
                        Ok(v) => v,
                        Err(e) => {
                            return PluginHttpResponse::ok_json(&TestLlmResponse {
                                connection_verified: Some(false),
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

                    let cfg = super::llm_network::bind_known_probe(&h, &d_c, &prov_id, cfg).await;
                    match probe_provider_models(&cfg).await {
                        Ok(live_models) => {
                            let verified = !live_models.is_empty();
                            let count = live_models.len();
                            PluginHttpResponse::ok_json(&TestLlmResponse {
                                connection_verified: Some(verified),
                                ok: true,
                                provider: prov_id.clone(),
                                model: model_id.clone(),
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: if verified {
                                    format!("Connected to '{prov_id}' ({model_id}), discovered {count} models.")
                                } else {
                                    "No live models returned. Connection unverified.".to_string()
                                },
                                available_models: if verified { live_models } else { catalog_models },
                            })
                        }
                        Err(err) => {
                            let err_text = err.to_string();
                            let missing_models_route =
                                matches!(probe_error_http_status(&err), Some(404 | 405));
                            if missing_models_route && !catalog_models.is_empty() {
                                PluginHttpResponse::ok_json(&TestLlmResponse {
                                    connection_verified: Some(false),
                                    ok: true,
                                    provider: prov_id.clone(),
                                    model: model_id.clone(),
                                    latency_ms: started.elapsed().as_millis() as u64,
                                    message: format!(
                                        "Endpoint '{prov_id}' ({model_id}) does not expose /models. Catalog only, connection unverified."
                                    ),
                                    available_models: catalog_models,
                                })
                            } else {
                                PluginHttpResponse::ok_json(&TestLlmResponse {
                                    connection_verified: Some(false),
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
        let host_c = host.clone();
        host.routes_register(
            "GET",
            "/catalog",
            route_handler(move |req| {
                let d_c = d.clone();
                let h = host_c.clone();
                async move {
                    let catalog = d_c.registry.snapshot();
                    let sync = d_c.registry.status();
                    let (active_provider, active_model, intel, active_base_url) =
                        d_c.active_selection();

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
                        let summary = build_provider_summary_via_host(
                            prov,
                            &sync.base_url,
                            &active_provider,
                            &active_model,
                            &active_base_url,
                            &catalog,
                            &h,
                        )
                        .await;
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
        let host_c = host.clone();
        host.routes_register(
            "GET",
            "/catalog/providers/{provider_id}",
            route_handler(move |req| {
                let d_c = d.clone();
                let h = host_c.clone();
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
                    let (active_provider, active_model, _, active_base_url) =
                        d_c.active_selection();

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

                    let provider_dto = build_provider_summary_via_host(
                        provider,
                        &sync.base_url,
                        &active_provider,
                        &active_model,
                        &active_base_url,
                        &catalog,
                        &h,
                    )
                    .await;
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
        let host_c = host.clone();
        host.routes_register(
            "GET",
            "/catalog/models",
            route_handler(move |req| {
                let d_c = d.clone();
                let h = host_c.clone();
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

                    let mut out = Vec::with_capacity(entries.len());
                    for entry in entries {
                        let lab_logo_url = entry
                            .lab
                            .as_deref()
                            .map(|l| ModelsDevCatalog::lab_logo_url(&sync.base_url, l));
                        let mut providers = Vec::with_capacity(entry.offerings.len());
                        for off in entry.offerings {
                            let prov_meta = catalog.provider(&off.provider_id);
                            let supported = prov_meta
                                .map(ModelsDevProvider::is_runtime_supported)
                                .unwrap_or(false);
                            let configured =
                                resolve_provider_api_key_via_host(&h, &off.provider_id, &catalog)
                                    .await
                                    .is_some();
                            providers.push(ModelsDevModelProviderOfferingDto {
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
                            });
                        }

                        out.push(ModelsDevCanonicalModelDto {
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
                        });
                    }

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
                    #[derive(Default, Deserialize)]
                    struct RefreshCatalogBody {
                        #[serde(default)]
                        base_url: Option<String>,
                        #[serde(default)]
                        catalog_url: Option<String>,
                    }
                    let custom_url = req
                        .json_body_or_default::<RefreshCatalogBody>()
                        .ok()
                        .and_then(|body| {
                            body.base_url
                                .or(body.catalog_url)
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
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

    register_llm_config_routes(host, deps, is_cloud)?;
    Ok(())
}
