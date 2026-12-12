//! Zero-privilege `agistack.llm-router` plugin.

use std::sync::{Arc, RwLock};

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_harness::event_contracts::TOPIC_LLM_REBIND;
use agistack_llm::{
    models_dev::current_time_ms, ImageBlobResolver, ModelsDevRegistry, DEFAULT_MODELS_DEV_BASE_URL,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    EventPublishSpec, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginUiRenderer,
    PluginUiViewSpec, PrincipalContext, RouteAuthMode, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use agistack_vault_auth::ApplicationCredentialVault;
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::plugins::llm_catalog_routes::{
    register_llm_routes, LlmRouteDeps, ACTIVE_BINDING_STORAGE_KEY,
};
use crate::wiring::{
    build_model_from_settings_with_catalog, llm_allow_loopback_for_profile, ModelBuildContext,
};

pub const LLM_PLUGIN_ID: &str = "agistack.llm-router";

pub type ModelBinding = (String, String, Arc<dyn SurfaceModelPort>, bool);

/// Shared hot-swappable model cell written by `agistack.llm-router` and read via
/// `llm.model.rebound` notifications.
#[derive(Clone)]
pub struct SharedModelSlot {
    pub inner: Arc<RwLock<ModelBinding>>,
}

// ---------------------------------------------------------------------------
// 1. agistack.llm-router
// ---------------------------------------------------------------------------

pub struct LlmRouterPlugin {
    model_slot: SharedModelSlot,
    models_registry: Arc<ModelsDevRegistry>,
    vault: Option<Arc<ApplicationCredentialVault>>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    default_provider: String,
    default_model: String,
    default_base_url: String,
}

impl LlmRouterPlugin {
    pub fn new(
        model_slot: SharedModelSlot,
        models_registry: Arc<ModelsDevRegistry>,
        vault: Option<Arc<ApplicationCredentialVault>>,
        image_resolver: Option<Arc<dyn ImageBlobResolver>>,
        default_provider: String,
        default_model: String,
        default_base_url: String,
    ) -> Self {
        Self {
            model_slot,
            models_registry,
            vault,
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
        m.category = "models".into();
        m.provides = vec!["capability:llm".into()];
        m.permissions.required = vec![
            format!("event:publish:{TOPIC_LLM_REBIND}"),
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
            topic: TOPIC_LLM_REBIND.into(),
            description: "Published whenever active LLM provider/model is hot-reloaded".into(),
            payload_schema: None,
        }];
        m.routes = vec![
            PluginRouteSpec {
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
                method: "POST".into(),
                path: "/test".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_cfg.clone()),
                description: "Test LLM provider connectivity, auth, and latency".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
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
                method: "GET".into(),
                path: "/catalog/providers/{provider_id}".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_read.clone()),
                description: "List models, pricing, limits, and modalities for a provider".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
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
                method: "DELETE".into(),
                path: "/providers/{provider_id}/key".into(),
                auth: RouteAuthMode::Required,
                permission: Some(perm_cfg),
                description: "Remove a provider API key from the encrypted credential vault".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m.ui.settings_view = Some(PluginUiViewSpec {
            id: "models-config".into(),
            title: "Models & Providers".into(),
            description:
                "Browse models.dev providers and models, and connect with just an API key.".into(),
            icon: "cpu".into(),
            nav_group: "settings".into(),
            order: 10,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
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
        let active_base_url = Arc::new(RwLock::new(self.default_base_url.clone()));

        // Apply custom catalog_url if stored in settings (validated against NetGuard policy).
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

        // Restore persisted active binding (from KV storage or plugin settings) on startup.
        let stored_binding = host
            .storage_get("default", ACTIVE_BINDING_STORAGE_KEY)
            .await
            .ok()
            .flatten();
        let boot_cfg = stored_binding.as_ref().unwrap_or(&initial_settings);
        if let Some(prov) = boot_cfg
            .get("provider")
            .and_then(Value::as_str)
            .filter(|p| !p.trim().is_empty() && *p != "local")
        {
            let mdl = boot_cfg.get("model").and_then(Value::as_str).unwrap_or("");
            let base = boot_cfg
                .get("base_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let already_bound = stored_binding.is_none()
                && self
                    .model_slot
                    .inner
                    .read()
                    .is_ok_and(|g| g.0 == prov && g.1 == mdl)
                && self.default_base_url.trim() == base;
            if !already_bound {
                let catalog = self.models_registry.snapshot();
                if let Ok((p, m, port, intel)) = build_model_from_settings_with_catalog(
                    prov,
                    mdl,
                    Some(base),
                    None,
                    ModelBuildContext {
                        vault: self.vault.as_deref(),
                        image_resolver: self.image_resolver.clone(),
                        audit_log: None,
                        catalog: &catalog,
                        allow_loopback,
                    },
                ) {
                    if let Ok(mut g) = self.model_slot.inner.write() {
                        *g = (p.clone(), m.clone(), port, intel);
                    }
                    if let Ok(mut g) = active_base_url.write() {
                        *g = base.to_string();
                    }
                    let _ = host
                        .events_publish(
                            &PrincipalContext::system(),
                            TOPIC_LLM_REBIND,
                            json!({ "provider": p, "model": m, "llm_intelligence": intel }),
                        )
                        .await;
                }
            }
        }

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

        let slot = self.model_slot.clone();
        let active_base_cb = Arc::clone(&active_base_url);
        let registry_cb = Arc::clone(&self.models_registry);
        let vault = self.vault.clone();
        let resolver = self.image_resolver.clone();
        let host_for_cb = host.clone();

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
                .unwrap_or("local");
            let base_url = val.get("base_url").and_then(Value::as_str);
            let model = val.get("model").and_then(Value::as_str).unwrap_or("");
            let api_key = val.get("api_key").and_then(Value::as_str);
            let has_fresh_key = api_key
                .map(str::trim)
                .is_some_and(|k| !k.is_empty() && k != "[REDACTED]");

            // Skip redundant rebind if triggered internally after POST /configure already bound it.
            let unchanged = !has_fresh_key
                && slot
                    .inner
                    .read()
                    .is_ok_and(|g| g.0 == provider && g.1 == model)
                && active_base_cb
                    .read()
                    .is_ok_and(|b| b.as_str() == base_url.unwrap_or(""));
            if unchanged {
                return;
            }

            let catalog = registry_cb.snapshot();
            if let Ok((p, m, port, intel)) = build_model_from_settings_with_catalog(
                provider,
                model,
                base_url,
                api_key,
                ModelBuildContext {
                    vault: vault.as_deref(),
                    image_resolver: resolver.clone(),
                    audit_log: None,
                    catalog: &catalog,
                    allow_loopback,
                },
            ) {
                if let Ok(mut g) = slot.inner.write() {
                    *g = (p.clone(), m.clone(), port, intel);
                }
                if let Ok(mut g) = active_base_cb.write() {
                    *g = base_url.unwrap_or("").to_string();
                }
                let context_limit = catalog
                    .provider(&p)
                    .and_then(|prov| prov.models.get(&m))
                    .map(|model_meta| model_meta.context_limit())
                    .filter(|&n| n > 0);
                let h = host_for_cb.clone();
                tokio::spawn(async move {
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
                });
            }
        });

        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
        register_llm_routes(
            host,
            LlmRouteDeps {
                slot: self.model_slot.clone(),
                active_base_url,
                registry: Arc::clone(&self.models_registry),
                vault: self.vault.clone(),
                image_resolver: self.image_resolver.clone(),
                allow_loopback,
            },
            is_cloud,
        )?;

        Ok(())
    }
}

pub struct LlmRouterFactory {
    model_slot: SharedModelSlot,
    models_registry: Arc<ModelsDevRegistry>,
    vault: Option<Arc<ApplicationCredentialVault>>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    default_provider: String,
    default_model: String,
    default_base_url: String,
}

impl LlmRouterFactory {
    pub fn new(
        model_slot: SharedModelSlot,
        models_registry: Arc<ModelsDevRegistry>,
        vault: Option<Arc<ApplicationCredentialVault>>,
        image_resolver: Option<Arc<dyn ImageBlobResolver>>,
        default_provider: String,
        default_model: String,
        default_base_url: String,
    ) -> Self {
        Self {
            model_slot,
            models_registry,
            vault,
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
            self.model_slot.clone(),
            Arc::clone(&self.models_registry),
            self.vault.clone(),
            self.image_resolver.clone(),
            self.default_provider.clone(),
            self.default_model.clone(),
            self.default_base_url.clone(),
        ))
    }
}
