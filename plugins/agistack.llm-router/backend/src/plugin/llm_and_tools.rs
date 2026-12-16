//! Zero-privilege `agistack.llm-router` plugin.
//!
//! Uses strictly `ScopedHostApi::secret_{get,set,delete}` and `ScopedHostApi::model_bind`
//! (zero direct `ApplicationCredentialVault` or `SharedModelSlot` backdoors).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use agistack_harness::event_contracts::TOPIC_LLM_REBIND;
use agistack_llm::{models_dev::current_time_ms, ImageBlobResolver, ModelsDevRegistry};
use agistack_plugin_sdk::native::PluginFactory;
use agistack_plugin_sdk::native::{
    PluginManifestV2, PrincipalContext, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::bot_ports;
use crate::plugin::llm_allow_loopback_for_profile;
use crate::plugin::llm_catalog_routes::{
    register_llm_routes, LlmRouteDeps, ACTIVE_BINDING_STORAGE_KEY,
};
use crate::plugin::llm_secrets::{
    build_model_from_settings_via_host, EndpointKey, HostModelBuildContext, RouterModel,
};
use agistack_llm::echo::LocalEchoModel;
use agistack_llm_router_contracts::BoundModelHandle;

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
        let mut m = crate::manifest();
        m.settings.defaults["provider"] = json!(provider);
        m.settings.defaults["base_url"] = json!(base_url);
        m.settings.defaults["model"] = json!(model);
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
        let validation_registry = Arc::clone(&self.models_registry);
        host.register_settings_validator(move |settings| {
            if let Some(url) = settings.get("catalog_url").and_then(Value::as_str) {
                validation_registry
                    .validate_base_url(url)
                    .map_err(|_| "invalid catalog URL")?;
            }
            Ok(())
        })?;
        if let Some(url) = initial_settings.get("catalog_url").and_then(Value::as_str) {
            if self.models_registry.try_set_base_url(url).is_err() {
                tracing::warn!("ignoring blocked catalog_url in plugin settings");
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
        host.on_settings_update(move |previous, val| {
            if previous.get("catalog_url") != val.get("catalog_url") {
                if let Some(url) = val.get("catalog_url").and_then(Value::as_str) {
                    registry_cb.set_base_url(url);
                }
            }
            // The binding restored from KV may differ from the profile defaults.
            // A catalog edit must never replace that binding or rewrite a saved key.
            if ["provider", "model", "base_url", "api_key"]
                .iter()
                .all(|key| previous.get(*key) == val.get(*key))
            {
                return;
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
                        let target = EndpointKey::for_model(
                            &catalog,
                            &provider_norm,
                            &model,
                            base_url.as_deref(),
                        );
                        if let Err(err) = target.save(&h, key).await {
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
