//! Zero-privilege `agistack.llm-router` plugin.
//!
//! Uses strictly `ScopedHostApi::secret_{get,set,delete}` and `ScopedHostApi::model_bind`
//! (zero direct `ApplicationCredentialVault` or `SharedModelSlot` backdoors).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use agistack_harness::event_contracts::TOPIC_LLM_REBIND;
use agistack_llm::{
    models_dev::current_time_ms, ImageBlobResolver, ModelsDevRegistry, DEFAULT_MODELS_DEV_BASE_URL,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    EventPublishSpec, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginUiRenderer,
    PluginUiViewChrome, PluginUiViewSpec, PrincipalContext, RouteAuthMode, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::bot_ports;
use crate::mock_model::LocalEchoModel;
use crate::plugins::llm_catalog_routes::{
    register_llm_routes, LlmRouteDeps, ACTIVE_BINDING_STORAGE_KEY,
};
use crate::plugins::llm_secrets::{
    build_model_from_settings_via_host, provider_secret_key, HostModelBuildContext, RouterModel,
    LLM_SECRET_TENANT,
};
use crate::plugins::model_handle::BoundModelHandle;
use crate::wiring::llm_allow_loopback_for_profile;

pub const LLM_PLUGIN_ID: &str = "agistack.llm-router";

pub struct LlmRouterPlugin {
    models_registry: Arc<ModelsDevRegistry>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    default_provider: String,
    default_model: String,
    default_base_url: String,
}

impl LlmRouterPlugin {
    pub fn new(
        models_registry: Arc<ModelsDevRegistry>,
        image_resolver: Option<Arc<dyn ImageBlobResolver>>,
        default_provider: String,
        default_model: String,
        default_base_url: String,
    ) -> Self {
        Self {
            models_registry,
            image_resolver,
            default_provider,
            default_model,
            default_base_url,
        }
    }

    pub fn build_manifest(provider: &str, model: &str, base_url: &str) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            LLM_PLUGIN_ID,
            "LLM Providers & Models.dev Catalog",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Configure any models.dev provider with just an API key, plus Ollama, custom gateways, and Agent-First AutoBroker."
                .into();
        m.events.metadata_only_topics = vec!["llm.*".into(), "tools.*".into()];
        m.category = "models".into();
        m.provides = vec!["capability:llm".into()];
        m.permissions.required = vec![
            format!("event:publish:{TOPIC_LLM_REBIND}"),
            "llm:bind".into(),
            "llm:use".into(),
            "route:register:/status".into(),
            "route:register:/test".into(),
            "route:register:/catalog".into(),
            "route:register:/catalog/providers/{provider_id}".into(),
            "route:register:/catalog/models".into(),
            "route:register:/catalog/refresh".into(),
            "route:register:/configure".into(),
            "route:register:/providers/{provider_id}/key".into(),
            "secret:self".into(),
            "storage:kv:self".into(),
        ];
        m.permissions.declares = vec![
            agistack_runtime::DeclaredPermission {
                id: format!("{LLM_PLUGIN_ID}:read"),
                description: "Inspect active LLM configuration and models.dev catalog".into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            agistack_runtime::DeclaredPermission {
                id: format!("{LLM_PLUGIN_ID}:configure"),
                description: "Test LLM connectivity, refresh catalog, and update provider API keys"
                    .into(),
                default_roles: vec!["owner".into(), "admin".into()],
            },
        ];
        let perm_read = format!("{LLM_PLUGIN_ID}:read");
        let perm_cfg = format!("{LLM_PLUGIN_ID}:configure");
        m.events.publishes = vec![EventPublishSpec {
            client_visible: false,
            mode: None,
            topic: TOPIC_LLM_REBIND.into(),
            description: "Published whenever active LLM provider/model is hot-reloaded".into(),
            payload_schema: None,
        }];
        m.routes = vec![
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/status".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_read.clone()),
                description: "Inspect active LLM provider, model capabilities, and configured keys"
                    .into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "POST".into(),
                path: "/test".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_cfg.clone()),
                description: "Test LLM provider connectivity, auth, and latency".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/catalog".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_read.clone()),
                description: "List models.dev providers with logos, env vars, and key status"
                    .into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/catalog/providers/{provider_id}".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_read.clone()),
                description: "List models, pricing, limits, and modalities for a provider".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/catalog/models".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_read),
                description: "Search provider-agnostic canonical models across all providers"
                    .into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "POST".into(),
                path: "/catalog/refresh".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_cfg.clone()),
                description: "Fetch and cache latest provider/model metadata from models.dev"
                    .into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "POST".into(),
                path: "/configure".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_cfg.clone()),
                description: "Configure and activate any models.dev provider with just an API key"
                    .into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "DELETE".into(),
                path: "/providers/{provider_id}/key".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_cfg),
                description: "Remove a provider API key from the encrypted credential vault".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        super::llm_network::declare(&mut m);
        m.ui.settings_view = Some(PluginUiViewSpec {
            id: "models-config".into(),
            title: "Models & Providers".into(),
            description:
                "Browse models.dev providers and models, and connect with just an API key.".into(),
            icon: "cpu".into(),
            nav_group: "settings".into(),
            order: 10,
            chrome: PluginUiViewChrome::Standard,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.settings.category = Some("models".into());
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "provider": {
                    "type": "string",
                    "minLength": 1,
                    "title": "Provider"
                },
                "base_url": { "type": "string", "title": "Base URL (Optional)" },
                "model": { "type": "string", "title": "Model Name (Optional)" },
                "api_key": { "type": "string", "title": "API Key" },
                "catalog_url": { "type": "string", "title": "Models.dev Catalog URL" },
                "auto_sync_catalog": { "type": "boolean", "title": "Auto-sync models.dev Catalog" }
            }
        }));
        m.settings.defaults = json!({
            "provider": provider,
            "base_url": base_url,
            "model": model,
            "api_key": "",
            "catalog_url": DEFAULT_MODELS_DEV_BASE_URL,
            "auto_sync_catalog": true
        });
        m.settings.secret_fields = vec!["api_key".into()];
        m.settings.ui_schema = json!({
            "provider": { "label": "Provider" },
            "base_url": { "label": "Custom Base URL (Optional)" },
            "model": { "label": "Model (Auto-selected from models.dev if empty)" },
            "api_key": { "label": "API Key", "widget": "password" },
            "catalog_url": { "label": "Models.dev Data Source URL" },
            "auto_sync_catalog": { "label": "Auto-sync models.dev Metadata" }
        });
        bot_ports::declare(&mut m, &[bot_ports::GENERATE, bot_ports::MODELS]);
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for LlmRouterPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest(
            &self.default_provider,
            &self.default_model,
            &self.default_base_url,
        )
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let allow_loopback = llm_allow_loopback_for_profile(host.runtime_profile());
        let active_meta = Arc::new(RwLock::new((
            self.default_provider.clone(),
            self.default_model.clone(),
            self.default_provider != "local",
        )));
        let active_base_url = Arc::new(RwLock::new(self.default_base_url.clone()));
        let rebind_gen = Arc::new(AtomicU64::new(1));
        let committed_gen = Arc::new(AtomicU64::new(1));
        let rebind_commit_lock = Arc::new(Mutex::new(()));

        let network = super::llm_network::NetworkSettings::load(host).await;
        let initial_settings = host.settings_get();
        if let Some(url) = initial_settings.get("catalog_url").and_then(Value::as_str) {
            if !url.trim().is_empty() {
                if let Err(err) = self.models_registry.try_set_base_url(url) {
                    tracing::warn!(
                        url = %url,
                        error = %err,
                        "ignoring blocked catalog_url in plugin settings"
                    );
                }
            }
        }

        // Restore active binding from KV storage or settings and bind via `host.model_bind`.
        let stored_binding = host
            .storage_get("default", ACTIVE_BINDING_STORAGE_KEY)
            .await
            .ok()
            .flatten();
        let boot_cfg = stored_binding.as_ref().unwrap_or(&initial_settings);
        let boot_provider = boot_cfg
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_provider);
        let boot_model = boot_cfg
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&self.default_model);
        let boot_base = boot_cfg
            .get("base_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or(&self.default_base_url);
        let boot_api_key = boot_cfg.get("api_key").and_then(Value::as_str);

        let catalog = self.models_registry.snapshot();
        let RouterModel {
            selection: (p, m, port, intel),
            endpoint,
        } = build_model_from_settings_via_host(
            boot_provider,
            boot_model,
            Some(boot_base),
            boot_api_key,
            HostModelBuildContext {
                host,
                network: &network.policy,
                image_resolver: self.image_resolver.clone(),
                catalog: &catalog,
                allow_loopback,
            },
        )
        .await
        .unwrap_or_else(|_| RouterModel {
            selection: (
                "local".into(),
                "echo".into(),
                Arc::new(LocalEchoModel),
                false,
            ),
            endpoint: String::new(),
        });
        let bound_endpoint = Arc::new(RwLock::new(endpoint));

        let context_limit = catalog
            .provider(&p)
            .and_then(|prov| prov.models.get(&m))
            .map(|meta| meta.context_limit())
            .filter(|&n| n > 0);
        host.model_bind(
            p.clone(),
            m.clone(),
            intel,
            context_limit.map(|n| n as usize),
            Arc::new(BoundModelHandle(port)),
        )?;
        if let Ok(mut g) = active_meta.write() {
            *g = (p.clone(), m.clone(), intel);
        }
        if let Ok(mut g) = active_base_url.write() {
            *g = if matches!(p.as_str(), "local" | "auto") {
                String::new()
            } else {
                boot_base.to_string()
            };
        }
        let _ = host
            .events_publish(
                &PrincipalContext::system(),
                TOPIC_LLM_REBIND,
                json!({
                    "provider": p,
                    "model": m,
                    "llm_intelligence": intel,
                    "context_limit": context_limit,
                }),
            )
            .await;

        // Background non-blocking refresh from models.dev when stale and online.
        let auto_sync = initial_settings
            .get("auto_sync_catalog")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let offline = std::env::var("AGISTACK_MODELS_DEV_OFFLINE")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if auto_sync && !offline && self.models_registry.needs_refresh(current_time_ms()) {
            let reg_bg = Arc::clone(&self.models_registry);
            let handle = tokio::spawn(async move {
                match reg_bg.refresh().await {
                    Ok(st) => {
                        tracing::info!(
                            providers = st.provider_count,
                            models = st.model_count,
                            source = %st.source,
                            "synced models.dev catalog in background"
                        );
                    }
                    Err(err) => {
                        tracing::debug!(
                            error = %err,
                            "models.dev background sync unavailable; continuing with local catalog"
                        );
                    }
                }
            });
            host.on_dispose_sync(move || handle.abort());
        }

        let dispose_gen = Arc::clone(&rebind_gen);
        let dispose_lock = Arc::clone(&rebind_commit_lock);
        host.on_dispose_sync(move || {
            let _guard = dispose_lock.lock().unwrap_or_else(|e| e.into_inner());
            dispose_gen.fetch_add(1, Ordering::AcqRel);
        });

        let meta_cb = Arc::clone(&active_meta);
        let active_base_cb = Arc::clone(&active_base_url);
        let rebind_gen_cb = Arc::clone(&rebind_gen);
        let committed_gen_cb = Arc::clone(&committed_gen);
        let commit_lock_cb = Arc::clone(&rebind_commit_lock);
        let registry_cb = Arc::clone(&self.models_registry);
        let resolver = self.image_resolver.clone();
        let host_for_cb = host.clone();

        let network_cb = network.policy.clone();
        let bound_cb = bound_endpoint.clone();
        host.on_settings_change(move |val| {
            if let Some(url) = val.get("catalog_url").and_then(Value::as_str) {
                if !url.trim().is_empty() {
                    if let Err(err) = registry_cb.try_set_base_url(url) {
                        tracing::warn!(
                            url = %url,
                            error = %err,
                            "ignoring blocked catalog_url update in llm-router settings"
                        );
                    }
                }
            }
            let provider = val
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("local")
                .to_string();
            let base_url = val
                .get("base_url")
                .and_then(Value::as_str)
                .map(str::to_string);
            let model = val
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let api_key = val
                .get("api_key")
                .and_then(Value::as_str)
                .map(str::to_string);
            let fresh_key = api_key
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty() && *k != "[REDACTED]")
                .map(str::to_string);
            let has_fresh_key = fresh_key.is_some();

            let in_flight =
                rebind_gen_cb.load(Ordering::Acquire) != committed_gen_cb.load(Ordering::Acquire);
            let unchanged = !in_flight
                && !has_fresh_key
                && meta_cb
                    .read()
                    .is_ok_and(|g| g.0 == provider && g.1 == model)
                && active_base_cb
                    .read()
                    .is_ok_and(|b| b.as_str() == base_url.as_deref().unwrap_or(""));
            if unchanged {
                return;
            }

            let my_gen = rebind_gen_cb.fetch_add(1, Ordering::AcqRel) + 1;
            let reg = Arc::clone(&registry_cb);
            let res = resolver.clone();
            let h = host_for_cb.clone();
            let policy = network_cb.clone();
            let bound_async = bound_cb.clone();
            let meta_async = Arc::clone(&meta_cb);
            let base_async = Arc::clone(&active_base_cb);
            let rebind_gen_async = Arc::clone(&rebind_gen_cb);
            let committed_gen_async = Arc::clone(&committed_gen_cb);
            let commit_lock_async = Arc::clone(&commit_lock_cb);
            tokio::spawn(async move {
                if rebind_gen_async.load(Ordering::Acquire) != my_gen {
                    return;
                }
                let catalog = reg.snapshot();
                let Ok(RouterModel {
                    selection: (p, m, port, intel),
                    endpoint,
                }) = build_model_from_settings_via_host(
                    &provider,
                    &model,
                    base_url.as_deref(),
                    fresh_key.as_deref(),
                    HostModelBuildContext {
                        host: &h,
                        network: &policy,
                        image_resolver: res,
                        catalog: &catalog,
                        allow_loopback,
                    },
                )
                .await
                else {
                    return;
                };
                if rebind_gen_async.load(Ordering::Acquire) != my_gen {
                    return;
                }
                let provider_norm = provider.trim().to_ascii_lowercase();
                if let Some(key) = fresh_key.as_deref() {
                    if !matches!(provider_norm.as_str(), "" | "local" | "ollama" | "auto") {
                        if let Err(err) = h
                            .secret_set(
                                LLM_SECRET_TENANT,
                                &provider_secret_key(&provider_norm),
                                key,
                            )
                            .await
                        {
                            tracing::warn!(
                                provider = %provider_norm,
                                error = %err,
                                "failed to persist provider API key from llm-router settings update"
                            );
                        }
                    }
                }
                let context_limit = catalog
                    .provider(&p)
                    .and_then(|prov| prov.models.get(&m))
                    .map(|model_meta| model_meta.context_limit())
                    .filter(|&n| n > 0);
                let committed = {
                    let _guard = commit_lock_async.lock().unwrap_or_else(|e| e.into_inner());
                    if rebind_gen_async.load(Ordering::Acquire) != my_gen {
                        false
                    } else if h
                        .model_bind(
                            p.clone(),
                            m.clone(),
                            intel,
                            context_limit.map(|n| n as usize),
                            Arc::new(BoundModelHandle(port)),
                        )
                        .is_ok()
                    {
                        if let Ok(mut g) = meta_async.write() {
                            *g = (p.clone(), m.clone(), intel);
                        }
                        if let Ok(mut g) = base_async.write() {
                            *g = base_url.unwrap_or_default();
                        }
                        *bound_async.write().unwrap_or_else(|e| e.into_inner()) = endpoint;
                        committed_gen_async.store(my_gen, Ordering::Release);
                        true
                    } else {
                        false
                    }
                };
                if committed && rebind_gen_async.load(Ordering::Acquire) == my_gen {
                    let _ = h
                        .events_publish(
                            &PrincipalContext::system(),
                            TOPIC_LLM_REBIND,
                            json!({
                                "provider": p,
                                "model": m,
                                "llm_intelligence": intel,
                                "context_limit": context_limit,
                            }),
                        )
                        .await;
                }
            });
        });

        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
        let deps = LlmRouteDeps {
            network,
            bound_endpoint,
            active_meta,
            active_base_url,
            rebind_gen,
            committed_gen,
            rebind_commit_lock,
            registry: Arc::clone(&self.models_registry),
            image_resolver: self.image_resolver.clone(),
            allow_loopback,
        };
        bot_ports::register_model(host, deps.clone())?;
        super::llm_network::register(host, &deps)?;
        register_llm_routes(host, deps, is_cloud)?;

        Ok(())
    }
}

pub struct LlmRouterFactory {
    models_registry: Arc<ModelsDevRegistry>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    default_provider: String,
    default_model: String,
    default_base_url: String,
}

impl LlmRouterFactory {
    pub fn new(
        models_registry: Arc<ModelsDevRegistry>,
        image_resolver: Option<Arc<dyn ImageBlobResolver>>,
        default_provider: String,
        default_model: String,
        default_base_url: String,
    ) -> Self {
        Self {
            models_registry,
            image_resolver,
            default_provider,
            default_model,
            default_base_url,
        }
    }
}

impl PluginFactory for LlmRouterFactory {
    fn manifest(&self) -> PluginManifestV2 {
        LlmRouterPlugin::build_manifest(
            &self.default_provider,
            &self.default_model,
            &self.default_base_url,
        )
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(LlmRouterPlugin::new(
            Arc::clone(&self.models_registry),
            self.image_resolver.clone(),
            self.default_provider.clone(),
            self.default_model.clone(),
            self.default_base_url.clone(),
        ))
    }
}
