//! `agistack.cloud-sandbox` host-backed zero-privilege plugin implementation.
//!
//! Manages pluggable cloud sandbox infrastructure providers (CubeSandbox/E2B MicroVM,
//! hardened per-session Docker, and extensible providers), binds the active
//! `BoundCloudSandboxHandle` into `HostKernel`, and supports live hot-switching.

use std::sync::{Arc, RwLock};

use agistack_cloud_sandbox_contracts::{
    CloudSandboxInstanceDto, CloudSandboxStatusDto, ConfigureCloudSandboxRequest,
    SandboxProviderCapabilitiesDto, SandboxProviderSummaryDto, TestCloudSandboxResponse,
};
use agistack_harness::event_contracts::TOPIC_SANDBOX_PROVIDER_REBOUND;
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_sandbox_provider::{
    BoundCloudSandboxHandle, CloudSandboxProvider, CubeSandboxConfig, CubeSandboxProvider,
    DockerCloudSandboxConfig, DockerCloudSandboxProvider, SandboxLifecycleMode,
    SandboxProviderCapabilities, SandboxProviderRegistry, SessionSandboxConfig,
    SessionSandboxLease, SessionSandboxManager,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const SECRET_CUBESANDBOX_API_KEY: &str = "cubesandbox_api_key";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CloudSandboxRuntimeConfig {
    active_provider: String,
    lifecycle: String,
    idle_timeout_secs: u64,
    allow_internet_access: bool,
    cubesandbox_api_url: String,
    cubesandbox_domain: String,
    cubesandbox_proxy_node_ip: String,
    cubesandbox_proxy_port: u16,
    cubesandbox_template_id: String,
    docker_image: String,
}

impl Default for CloudSandboxRuntimeConfig {
    fn default() -> Self {
        Self {
            active_provider: "cubesandbox".into(),
            lifecycle: "per_session".into(),
            idle_timeout_secs: 600,
            allow_internet_access: false,
            cubesandbox_api_url: "http://127.0.0.1:3000".into(),
            cubesandbox_domain: "cube.app".into(),
            cubesandbox_proxy_node_ip: String::new(),
            cubesandbox_proxy_port: 80,
            cubesandbox_template_id: "base".into(),
            docker_image: "agistack/execd:latest".into(),
        }
    }
}

impl CloudSandboxRuntimeConfig {
    fn from_settings(val: &Value, default_docker_image: &str) -> Self {
        let mut cfg = Self {
            docker_image: default_docker_image.to_string(),
            ..Default::default()
        };
        if let Some(s) = val.get("active_provider").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                cfg.active_provider = s.trim().to_ascii_lowercase();
            }
        }
        if let Some(s) = val.get("lifecycle").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                cfg.lifecycle = s.trim().to_ascii_lowercase();
            }
        }
        if let Some(n) = val.get("idle_timeout_secs").and_then(Value::as_u64) {
            cfg.idle_timeout_secs = n.clamp(30, 86_400);
        }
        if let Some(b) = val.get("allow_internet_access").and_then(Value::as_bool) {
            cfg.allow_internet_access = b;
        }
        if let Some(s) = val.get("cubesandbox_api_url").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                cfg.cubesandbox_api_url = s.trim().to_string();
            }
        }
        if let Some(s) = val.get("cubesandbox_domain").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                cfg.cubesandbox_domain = s.trim().to_string();
            }
        }
        if let Some(s) = val.get("cubesandbox_proxy_node_ip").and_then(Value::as_str) {
            cfg.cubesandbox_proxy_node_ip = s.trim().to_string();
        }
        if let Some(n) = val.get("cubesandbox_proxy_port").and_then(Value::as_u64) {
            cfg.cubesandbox_proxy_port = (n as u16).max(1);
        }
        if let Some(s) = val.get("cubesandbox_template_id").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                cfg.cubesandbox_template_id = s.trim().to_string();
            }
        }
        if let Some(s) = val.get("docker_image").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                cfg.docker_image = s.trim().to_string();
            }
        }
        cfg
    }
}

fn map_caps(c: SandboxProviderCapabilities) -> SandboxProviderCapabilitiesDto {
    SandboxProviderCapabilitiesDto {
        hardware_isolated: c.hardware_isolated,
        supports_pause_resume: c.supports_pause_resume,
        supports_snapshots: c.supports_snapshots,
        supports_remote_fs: c.supports_remote_fs,
        supports_egress_policy: c.supports_egress_policy,
        supports_persistent_session: c.supports_persistent_session,
    }
}

fn map_lease(l: SessionSandboxLease) -> CloudSandboxInstanceDto {
    let state = serde_json::to_value(l.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "running".into());
    CloudSandboxInstanceDto {
        sandbox_id: l.sandbox_id,
        provider_id: l.provider_id,
        tenant_id: l.tenant_id,
        session_id: l.session_id,
        template_id: l.template_id,
        state,
        workdir: l.workdir,
        created_at_ms: l.created_at_ms,
        last_used_at_ms: l.last_used_at_ms,
    }
}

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
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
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

struct CloudSandboxState {
    config: RwLock<CloudSandboxRuntimeConfig>,
    manager: Arc<SessionSandboxManager>,
    docker_hardening: DockerHardeningPolicy,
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

    fn build_providers(
        cfg: &CloudSandboxRuntimeConfig,
        api_key: Option<String>,
        docker_hardening: &DockerHardeningPolicy,
        extra_providers: &[Arc<dyn CloudSandboxProvider>],
    ) -> RuntimeResult<(SandboxProviderRegistry, Arc<dyn CloudSandboxProvider>)> {
        let registry = SandboxProviderRegistry::new();
        for p in extra_providers {
            registry.register(Arc::clone(p));
        }

        let cube_cfg = CubeSandboxConfig {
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
        };
        let cube_provider: Arc<dyn CloudSandboxProvider> = Arc::new(
            CubeSandboxProvider::new(cube_cfg)
                .map_err(|e| RuntimeError::Other(format!("invalid cubesandbox config: {e}")))?,
        );
        registry.register(Arc::clone(&cube_provider));

        let docker_provider: Arc<dyn CloudSandboxProvider> =
            Arc::new(DockerCloudSandboxProvider::new(DockerCloudSandboxConfig {
                image: cfg.docker_image.clone(),
                allow_network: cfg.allow_internet_access,
                workdir: "/workspace".into(),
                hardening: docker_hardening.clone(),
            }));
        registry.register(Arc::clone(&docker_provider));

        let active = registry.get(&cfg.active_provider).ok_or_else(|| {
            RuntimeError::Other(format!(
                "unknown cloud sandbox provider '{}'; available: {:?}",
                cfg.active_provider,
                registry.ids()
            ))
        })?;
        Ok((registry, active))
    }

    fn build_session_config(cfg: &CloudSandboxRuntimeConfig) -> SessionSandboxConfig {
        SessionSandboxConfig {
            lifecycle: SandboxLifecycleMode::parse(&cfg.lifecycle),
            idle_timeout_secs: cfg.idle_timeout_secs,
            default_template_id: if cfg.active_provider == "cubesandbox" {
                Some(cfg.cubesandbox_template_id.clone())
            } else {
                Some(cfg.docker_image.clone())
            },
            allow_internet_access: cfg.allow_internet_access,
        }
    }

    fn bind_manager(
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

fn json_err(status: u16, msg: impl Into<String>) -> PluginHttpResponse {
    PluginHttpResponse::json(status, &json!({ "error": msg.into() }))
}

#[async_trait]
impl ZeroPrivilegePlugin for CloudSandboxPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let settings = host.settings_get();
        let cfg = CloudSandboxRuntimeConfig::from_settings(&settings, &self.default_docker_image);
        let api_key = host
            .secret_get("default", SECRET_CUBESANDBOX_API_KEY)
            .await
            .ok()
            .flatten();

        let (registry, active) =
            Self::build_providers(&cfg, api_key, &self.docker_hardening, &self.extra_providers)?;
        let manager = Arc::new(SessionSandboxManager::new(
            registry,
            active,
            Self::build_session_config(&cfg),
        ));
        Self::bind_manager(host, &manager)?;

        let shared = Arc::new(CloudSandboxState {
            config: RwLock::new(cfg),
            manager: Arc::clone(&manager),
            docker_hardening: self.docker_hardening.clone(),
        });
        if let Ok(mut guard) = self.state.write() {
            *guard = Some(Arc::clone(&shared));
        }

        // Background idle sandbox reaper (aborted cleanly when plugin disposes).
        let reaper_mgr = Arc::clone(&manager);
        let reaper_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                interval.tick().await;
                let _ = reaper_mgr.reap_idle().await;
            }
        });
        host.on_dispose_sync(move || {
            reaper_task.abort();
        });

        // GET /status
        {
            let st = Arc::clone(&shared);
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
                        let caps = active.capabilities();
                        let has_key = h
                            .secret_get("default", SECRET_CUBESANDBOX_API_KEY)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|k| !k.trim().is_empty());
                        let count = st.manager.list_leases(Some(&req.principal.tenant_id)).len();
                        let dto = CloudSandboxStatusDto {
                            active_provider: active.provider_id().to_string(),
                            display_name: active.display_name().to_string(),
                            lifecycle: cfg.lifecycle,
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
            let st = Arc::clone(&shared);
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

        // POST /configure (hot-switch provider & update settings/secrets)
        {
            let st = Arc::clone(&shared);
            let h = host.clone();
            let extra = self.extra_providers.clone();
            host.routes_register(
                "POST",
                "/configure",
                route_handler(move |req| {
                    let st = Arc::clone(&st);
                    let h = h.clone();
                    let extra = extra.clone();
                    async move {
                        let body: ConfigureCloudSandboxRequest =
                            match serde_json::from_slice(&req.body) {
                                Ok(v) => v,
                                Err(e) => {
                                    return json_err(
                                        400,
                                        format!("invalid configure payload: {e}"),
                                    );
                                }
                            };

                        if let Some(raw_key) = body.cubesandbox_api_key.as_deref() {
                            if raw_key.trim().is_empty() {
                                let _ =
                                    h.secret_delete("default", SECRET_CUBESANDBOX_API_KEY).await;
                            } else if let Err(e) = h
                                .secret_set("default", SECRET_CUBESANDBOX_API_KEY, raw_key.trim())
                                .await
                            {
                                return json_err(500, e.to_string());
                            }
                        }

                        let mut next_cfg = st
                            .config
                            .read()
                            .map(|g| g.clone())
                            .unwrap_or_else(|e| e.into_inner().clone());
                        if let Some(v) = body.active_provider {
                            next_cfg.active_provider = v.trim().to_ascii_lowercase();
                        }
                        if let Some(v) = body.lifecycle {
                            next_cfg.lifecycle = v.trim().to_ascii_lowercase();
                        }
                        if let Some(v) = body.idle_timeout_secs {
                            next_cfg.idle_timeout_secs = v.clamp(30, 86_400);
                        }
                        if let Some(v) = body.allow_internet_access {
                            next_cfg.allow_internet_access = v;
                        }
                        if let Some(v) = body.cubesandbox_api_url {
                            next_cfg.cubesandbox_api_url = v.trim().to_string();
                        }
                        if let Some(v) = body.cubesandbox_domain {
                            next_cfg.cubesandbox_domain = v.trim().to_string();
                        }
                        if let Some(v) = body.cubesandbox_proxy_node_ip {
                            next_cfg.cubesandbox_proxy_node_ip = v.trim().to_string();
                        }
                        if let Some(v) = body.cubesandbox_proxy_port {
                            next_cfg.cubesandbox_proxy_port = v.max(1);
                        }
                        if let Some(v) = body.cubesandbox_template_id {
                            next_cfg.cubesandbox_template_id = v.trim().to_string();
                        }
                        if let Some(v) = body.docker_image {
                            next_cfg.docker_image = v.trim().to_string();
                        }

                        let api_key = h
                            .secret_get("default", SECRET_CUBESANDBOX_API_KEY)
                            .await
                            .ok()
                            .flatten();
                        let (_reg, new_provider) = match CloudSandboxPlugin::build_providers(
                            &next_cfg,
                            api_key,
                            &st.docker_hardening,
                            &extra,
                        ) {
                            Ok(pair) => pair,
                            Err(e) => return json_err(400, e.to_string()),
                        };
                        let session_cfg = CloudSandboxPlugin::build_session_config(&next_cfg);
                        st.manager
                            .switch_provider(Arc::clone(&new_provider), Some(session_cfg));
                        if let Err(e) = CloudSandboxPlugin::bind_manager(&h, &st.manager) {
                            return json_err(500, e.to_string());
                        }

                        if let Ok(mut guard) = st.config.write() {
                            *guard = next_cfg;
                        }

                        let _ = h
                            .events_publish(
                                &PrincipalContext::system(),
                                TOPIC_SANDBOX_PROVIDER_REBOUND,
                                json!({
                                    "provider_id": new_provider.provider_id(),
                                    "display_name": new_provider.display_name(),
                                }),
                            )
                            .await;

                        PluginHttpResponse::ok_json(&json!({
                            "ok": true,
                            "active_provider": new_provider.provider_id(),
                            "display_name": new_provider.display_name(),
                        }))
                    }
                }),
            )?;
        }

        // POST /test
        {
            let st = Arc::clone(&shared);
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
            let st = Arc::clone(&shared);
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
            let st = Arc::clone(&shared);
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
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        // POST /sandboxes/{sandbox_id}/resume
        {
            let st = Arc::clone(&shared);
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
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        // DELETE /sandboxes/{sandbox_id}
        {
            let st = Arc::clone(&shared);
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
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_plugin_sdk::native::PluginHttpRequest;
    use agistack_runtime::HostKernel;
    use agistack_sandbox_provider::MockCloudSandboxProvider;

    #[tokio::test]
    async fn cloud_sandbox_plugin_binds_hot_switches_and_auto_unbinds_on_unload() {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockCloudSandboxProvider::with_id(
            "mock",
            "Mock Cloud Sandbox",
            dir.path().to_path_buf(),
        ));
        let kernel = HostKernel::new("cloud");
        let factory =
            CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default())
                .with_extra_provider(mock);
        kernel
            .mount_plugin(factory.build(), None, None)
            .await
            .unwrap();

        let meta = kernel.active_sandbox_provider_metadata().unwrap();
        assert_eq!(meta.provider_id, "cubesandbox");

        // Hot-switch to mock provider via POST /configure.
        let matched = kernel
            .routes()
            .match_route("agistack.cloud-sandbox", "POST", "/configure")
            .unwrap();
        let resp = (matched.handler)(PluginHttpRequest {
            method: "POST".into(),
            plugin_id: "agistack.cloud-sandbox".into(),
            relative_path: "/configure".into(),
            full_path: "/api/v1/p/agistack.cloud-sandbox/configure".into(),
            query: Default::default(),
            headers: Default::default(),
            body: serde_json::to_vec(&json!({ "active_provider": "mock" })).unwrap(),
            path_params: Default::default(),
            principal: PrincipalContext::system(),
            trace_id: String::new(),
        })
        .await;
        assert_eq!(resp.status, 200);

        let meta_after = kernel.active_sandbox_provider_metadata().unwrap();
        assert_eq!(meta_after.provider_id, "mock");

        // Unload plugin -> HostKernel automatically clears active sandbox provider.
        kernel
            .unload_plugin("agistack.cloud-sandbox", false)
            .await
            .unwrap();
        assert!(kernel.active_sandbox_provider_metadata().is_none());
    }
}
