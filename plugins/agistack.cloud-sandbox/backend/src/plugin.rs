//! `agistack.cloud-sandbox` host-backed zero-privilege plugin implementation.
//!
//! Manages pluggable cloud sandbox infrastructure providers (CubeSandbox/E2B MicroVM default,
//! hardened per-session Docker fallback, and extensible providers), binds the active
//! `BoundCloudSandboxHandle` into `HostKernel`, persists non-secret configuration, and
//! destroys active sandboxes cleanly on plugin disposal.

use std::sync::{Arc, RwLock};

use agistack_harness::event_contracts::TOPIC_SANDBOX_PROVIDER_DEGRADED;
use agistack_plugin_sdk::native::{
    PluginFactory, PluginManifestV2, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_sandbox_provider::{
    BoundCloudSandboxHandle, CloudSandboxProvider, CubeSandboxConfig, CubeSandboxProvider,
    DockerCloudSandboxConfig, DockerCloudSandboxProvider, SandboxProviderRegistry,
    SessionSandboxManager, WorkspacePersistenceMode,
};
use async_trait::async_trait;
use serde_json::json;

use crate::config::{
    CloudSandboxRuntimeConfig, SECRET_CUBESANDBOX_API_KEY, STORAGE_KEY_RUNTIME_CONFIG,
};
use crate::routes::register_routes;

/// Factory wired into `apps/host` as guest service `"cloud-sandbox"`.
pub struct CloudSandboxFactory {
    default_docker_image: String,
    docker_hardening: DockerHardeningPolicy,
    extra_providers: Vec<Arc<dyn CloudSandboxProvider>>,
}

impl CloudSandboxFactory {
    pub fn new(
        default_docker_image: impl Into<String>,
        docker_hardening: DockerHardeningPolicy,
    ) -> Self {
        Self {
            default_docker_image: default_docker_image.into(),
            docker_hardening,
            extra_providers: Vec::new(),
        }
    }

    pub fn with_extra_provider(mut self, provider: Arc<dyn CloudSandboxProvider>) -> Self {
        self.extra_providers.push(provider);
        self
    }
}

impl PluginFactory for CloudSandboxFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    fn manifest(&self) -> PluginManifestV2 {
        let mut m = crate::manifest();
        m.runtime.parallel = false;
        m
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(CloudSandboxPlugin::new(
            self.default_docker_image.clone(),
            self.docker_hardening.clone(),
            self.extra_providers.clone(),
        ))
    }
}

pub struct CloudSandboxPlugin {
    default_docker_image: String,
    docker_hardening: DockerHardeningPolicy,
    extra_providers: Vec<Arc<dyn CloudSandboxProvider>>,
    state: Arc<RwLock<Option<Arc<CloudSandboxState>>>>,
}

pub(crate) struct CloudSandboxState {
    pub config: RwLock<CloudSandboxRuntimeConfig>,
    pub configure_lock: tokio::sync::Mutex<()>,
    pub manager: Arc<SessionSandboxManager>,
    pub cube_provider: Arc<CubeSandboxProvider>,
    pub docker_provider: Arc<DockerCloudSandboxProvider>,
    pub docker_hardening: DockerHardeningPolicy,
}

impl CloudSandboxPlugin {
    pub fn new(
        default_docker_image: String,
        docker_hardening: DockerHardeningPolicy,
        extra_providers: Vec<Arc<dyn CloudSandboxProvider>>,
    ) -> Self {
        Self {
            default_docker_image,
            docker_hardening,
            extra_providers,
            state: Arc::new(RwLock::new(None)),
        }
    }

    pub(crate) fn build_cube_config(
        cfg: &CloudSandboxRuntimeConfig,
        api_key: Option<String>,
    ) -> CubeSandboxConfig {
        CubeSandboxConfig {
            api_url: cfg.cubesandbox_api_url.clone(),
            api_key,
            domain: cfg.cubesandbox_domain.clone(),
            proxy_node_ip: if cfg.cubesandbox_proxy_node_ip.trim().is_empty() {
                None
            } else {
                Some(cfg.cubesandbox_proxy_node_ip.clone())
            },
            proxy_port: cfg.cubesandbox_proxy_port,
            proxy_scheme: None,
            default_template_id: cfg.cubesandbox_template_id.clone(),
            default_timeout_secs: cfg.idle_timeout_secs,
            default_workdir: "/workspace".into(),
            process_user: "root".into(),
            allow_internet_access: cfg.allow_internet_access,
        }
    }

    pub(crate) fn build_docker_config(
        cfg: &CloudSandboxRuntimeConfig,
        docker_hardening: &DockerHardeningPolicy,
    ) -> DockerCloudSandboxConfig {
        DockerCloudSandboxConfig {
            image: cfg.docker_image.clone(),
            allow_network: cfg.allow_internet_access,
            workdir: "/workspace".into(),
            hardening: docker_hardening.clone(),
            ..Default::default()
        }
    }

    pub(crate) fn assemble_registry(
        cube: &Arc<CubeSandboxProvider>,
        docker: &Arc<DockerCloudSandboxProvider>,
        extra_providers: &[Arc<dyn CloudSandboxProvider>],
        active_id: &str,
    ) -> RuntimeResult<(SandboxProviderRegistry, Arc<dyn CloudSandboxProvider>)> {
        let registry = SandboxProviderRegistry::new();
        registry.register(Arc::clone(cube) as Arc<dyn CloudSandboxProvider>);
        registry.register(Arc::clone(docker) as Arc<dyn CloudSandboxProvider>);
        // Register extra providers after built-ins so test doubles can override or extend providers.
        for p in extra_providers {
            registry.register(Arc::clone(p));
        }

        let active = registry.get(active_id).ok_or_else(|| {
            RuntimeError::Other(format!(
                "unknown cloud sandbox provider '{}'; available: {:?}",
                active_id,
                registry.ids()
            ))
        })?;
        Ok((registry, active))
    }

    pub(crate) fn bind_manager(
        host: &ScopedHostApi,
        manager: &Arc<SessionSandboxManager>,
    ) -> RuntimeResult<()> {
        let active = manager.active_provider();
        let caps = active.capabilities();
        let handle = Arc::new(BoundCloudSandboxHandle(Arc::clone(manager)));
        host.sandbox_provider_bind(
            active.provider_id(),
            active.display_name(),
            caps.supports_remote_fs,
            handle,
        )
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for CloudSandboxPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = crate::manifest();
        m.runtime.parallel = false;
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let settings = host.settings_get();
        let mut cfg =
            CloudSandboxRuntimeConfig::from_settings(&settings, &self.default_docker_image);
        if let Ok(Some(stored)) = host
            .storage_get("default", STORAGE_KEY_RUNTIME_CONFIG)
            .await
        {
            cfg.apply_stored_json(&stored);
        }
        let api_key = host
            .secret_get("default", SECRET_CUBESANDBOX_API_KEY)
            .await
            .ok()
            .flatten();

        let cube_cfg = Self::build_cube_config(&cfg, api_key);
        let cube_provider = Arc::new(
            CubeSandboxProvider::new(cube_cfg)
                .map_err(|e| RuntimeError::Other(format!("invalid cubesandbox config: {e}")))?,
        );
        let docker_cfg = Self::build_docker_config(&cfg, &self.docker_hardening);
        DockerCloudSandboxProvider::validate_config(&docker_cfg)
            .map_err(|e| RuntimeError::Other(format!("invalid docker sandbox config: {e}")))?;
        let docker_provider = Arc::new(DockerCloudSandboxProvider::new(docker_cfg));

        let persistence_mode = cfg
            .resolved_persistence_mode()
            .map_err(RuntimeError::Other)?;
        cfg.normalize_for_mode(persistence_mode);

        let (registry, active) = Self::assemble_registry(
            &cube_provider,
            &docker_provider,
            &self.extra_providers,
            &cfg.active_provider,
        )?;
        let manager = match persistence_mode {
            WorkspacePersistenceMode::DurableVolume => Arc::new(
                SessionSandboxManager::new_durable(registry, active, cfg.build_session_config())
                    .map_err(|e| {
                        RuntimeError::Other(format!(
                            "cannot activate cloud-sandbox in durable_volume mode: {e}"
                        ))
                    })?,
            ),
            WorkspacePersistenceMode::EphemeralLocalDev => Arc::new(SessionSandboxManager::new(
                registry,
                active,
                cfg.build_session_config(),
            )),
        };

        let degrade_host = host.clone();
        manager.set_degradation_hook(Arc::new(move |ev| {
            let h = degrade_host.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = h
                        .events_publish(
                            &PrincipalContext::system(),
                            TOPIC_SANDBOX_PROVIDER_DEGRADED,
                            json!({
                                "primary_provider": ev.primary_provider,
                                "fallback_provider": ev.fallback_provider,
                                "reason": ev.reason,
                            }),
                        )
                        .await;
                });
            }
        }));

        Self::bind_manager(host, &manager)?;

        let shared = Arc::new(CloudSandboxState {
            config: RwLock::new(cfg),
            configure_lock: tokio::sync::Mutex::new(()),
            manager: Arc::clone(&manager),
            cube_provider,
            docker_provider,
            docker_hardening: self.docker_hardening.clone(),
        });
        if let Ok(mut guard) = self.state.write() {
            *guard = Some(Arc::clone(&shared));
        }

        // Background idle sandbox reaper + mode-aware async disposal:
        // - DurableVolume: detach local leases ONLY so remote shared persistent MicroVMs & Volumes
        //   survive Pod/plugin shutdown intact (RFC 0002 section 5.1 SIGTERM pre-drain).
        // - EphemeralLocalDev: destroy local ephemeral sandboxes on unload.
        let reaper_mgr = Arc::clone(&manager);
        let reaper_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                interval.tick().await;
                let _ = reaper_mgr.reap_idle().await;
            }
        });
        let dispose_mgr = Arc::clone(&manager);
        host.on_dispose_async(move || async move {
            reaper_task.abort();
            if dispose_mgr.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
                let _ = dispose_mgr.detach_local_leases_only().await;
            } else {
                let _ = dispose_mgr.destroy_all_sandboxes().await;
            }
        });

        register_routes(host, &shared, &self.extra_providers)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "plugin_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "durable_mode_tests.rs"]
mod durable_tests;

#[cfg(test)]
#[path = "durable_mode_transition_tests.rs"]
mod durable_transition_tests;
