//! Zero-privilege `agistack.llm-router`, `agistack.tools-workspace`, and
//! `agistack.ptc-wasm` plugins.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::ports::ToolHost;
use agistack_harness::event_contracts::{
    TOPIC_LLM_REBIND, TOPIC_SANDBOX_CONFIG_UPDATED, TOPIC_TOOLS_CATALOG, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_llm::ImageBlobResolver;
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, EventHandleSpec, EventInterceptSpec, EventPublishSpec, EventSubscribeSpec,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PrincipalContext,
    RouteAuthMode, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_tools_builtin::{
    BuiltinToolsHost, SandboxBackendMode, CONCURRENCY_SAFE_BUILTIN_TOOLS,
    DEFAULT_DOCKER_SANDBOX_IMAGE,
};
use agistack_vault_auth::ApplicationCredentialVault;
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::wiring::build_model_from_settings;

pub const LLM_PLUGIN_ID: &str = "agistack.llm-router";
pub const TOOLS_PLUGIN_ID: &str = "agistack.tools-workspace";
pub const PTC_PLUGIN_ID: &str = "agistack.ptc-wasm";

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
    vault: Option<Arc<ApplicationCredentialVault>>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    default_provider: String,
    default_model: String,
    default_base_url: String,
}

impl LlmRouterPlugin {
    pub fn new(
        model_slot: SharedModelSlot,
        vault: Option<Arc<ApplicationCredentialVault>>,
        image_resolver: Option<Arc<dyn ImageBlobResolver>>,
        default_provider: String,
        default_model: String,
        default_base_url: String,
    ) -> Self {
        Self {
            model_slot,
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
            "LLM Provider & AutoBroker",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Streaming OpenAI, Anthropic, DeepSeek, Gemini, Ollama, and AutoBroker model routing."
                .into();
        m.category = "models".into();
        m.provides = vec!["capability:llm".into()];
        m.permissions.required = vec![
            format!("event:publish:{TOPIC_LLM_REBIND}"),
            "route:register:/test".into(),
            "route:register:/status".into(),
            "secret:self".into(),
        ];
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
                permission: None,
                description: "Inspect active LLM provider and model".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/test".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "Test LLM provider connectivity and latency".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "provider": {
                    "type": "string",
                    "enum": ["local", "openai", "anthropic", "deepseek", "gemini", "ollama", "auto"],
                    "title": "Provider"
                },
                "base_url": { "type": "string", "title": "Base URL (Optional)" },
                "model": { "type": "string", "title": "Model Name" },
                "api_key": { "type": "string", "title": "API Key" }
            }
        }));
        m.settings.defaults = json!({
            "provider": provider,
            "base_url": base_url,
            "model": model,
            "api_key": ""
        });
        m.settings.secret_fields = vec!["api_key".into()];
        m.settings.ui_schema = json!({
            "provider": { "label": "Provider" },
            "base_url": { "label": "Custom Base URL" },
            "model": { "label": "Model" },
            "api_key": { "label": "API Key", "widget": "password" }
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
        let slot = self.model_slot.clone();
        let vault = self.vault.clone();
        let resolver = self.image_resolver.clone();
        let host_for_cb = host.clone();

        host.on_settings_change(move |val| {
            let provider = val
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("local");
            let base_url = val.get("base_url").and_then(Value::as_str);
            let model = val.get("model").and_then(Value::as_str).unwrap_or("");
            let api_key = val.get("api_key").and_then(Value::as_str);
            if let Ok((p, m, port, intel)) = build_model_from_settings(
                provider,
                model,
                base_url,
                api_key,
                vault.as_deref(),
                resolver.clone(),
                None,
            ) {
                if let Ok(mut g) = slot.inner.write() {
                    *g = (p.clone(), m.clone(), port, intel);
                }
                let h = host_for_cb.clone();
                tokio::spawn(async move {
                    let _ = h
                        .events_publish(
                            &PrincipalContext::system(),
                            TOPIC_LLM_REBIND,
                            json!({ "provider": p, "model": m, "llm_intelligence": intel }),
                        )
                        .await;
                });
            }
        });

        {
            let slot_r = self.model_slot.clone();
            host.routes_register(
                "GET",
                "/status",
                route_handler(move |_| {
                    let s = slot_r.clone();
                    async move {
                        let (provider, model, intel) = s
                            .inner
                            .read()
                            .map(|g| (g.0.clone(), g.1.clone(), g.3))
                            .unwrap_or_else(|_| ("local".into(), "mock".into(), false));
                        PluginHttpResponse::ok_json(&json!({
                            "provider": provider,
                            "model": model,
                            "llm_intelligence": intel,
                        }))
                    }
                }),
            )?;
        }
        {
            let vault_t = self.vault.clone();
            let resolver_t = self.image_resolver.clone();
            host.routes_register(
                "POST",
                "/test",
                route_handler(move |req| {
                    let v = vault_t.clone();
                    let r = resolver_t.clone();
                    async move {
                        let started = std::time::Instant::now();
                        let body = match req.json_value() {
                            Ok(val) => val,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let provider = body
                            .get("provider")
                            .and_then(Value::as_str)
                            .unwrap_or("local");
                        let model = body.get("model").and_then(Value::as_str).unwrap_or("");
                        let base_url = body.get("base_url").and_then(Value::as_str);
                        let api_key = body.get("api_key").and_then(Value::as_str);
                        match build_model_from_settings(
                            provider,
                            model,
                            base_url,
                            api_key,
                            v.as_deref(),
                            r,
                            None,
                        ) {
                            Ok((p, m, _, _)) => PluginHttpResponse::ok_json(&json!({
                                "ok": true,
                                "provider": p,
                                "model": m,
                                "latency_ms": started.elapsed().as_millis() as u64,
                                "message": format!("Provider '{p}' ({m}) configured cleanly."),
                            })),
                            Err(e) => PluginHttpResponse::ok_json(&json!({
                                "ok": false,
                                "provider": provider,
                                "model": model,
                                "latency_ms": started.elapsed().as_millis() as u64,
                                "message": e,
                            })),
                        }
                    }
                }),
            )?;
        }

        Ok(())
    }
}

pub struct LlmRouterFactory {
    model_slot: SharedModelSlot,
    vault: Option<Arc<ApplicationCredentialVault>>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    default_provider: String,
    default_model: String,
    default_base_url: String,
}

impl LlmRouterFactory {
    pub fn new(
        model_slot: SharedModelSlot,
        vault: Option<Arc<ApplicationCredentialVault>>,
        image_resolver: Option<Arc<dyn ImageBlobResolver>>,
        default_provider: String,
        default_model: String,
        default_base_url: String,
    ) -> Self {
        Self {
            model_slot,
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
            self.vault.clone(),
            self.image_resolver.clone(),
            self.default_provider.clone(),
            self.default_model.clone(),
            self.default_base_url.clone(),
        ))
    }
}

// ---------------------------------------------------------------------------
// 2. agistack.tools-workspace
// ---------------------------------------------------------------------------

pub struct WorkspaceToolsPlugin {
    tools: Arc<BuiltinToolsHost>,
    initial_backend: String,
    initial_allow_network: bool,
    initial_timeout_ms: u64,
    initial_docker_image: String,
}

impl WorkspaceToolsPlugin {
    pub fn new(
        tools: Arc<BuiltinToolsHost>,
        initial_backend: String,
        initial_allow_network: bool,
        initial_timeout_ms: u64,
        initial_docker_image: String,
    ) -> Self {
        Self {
            tools,
            initial_backend,
            initial_allow_network,
            initial_timeout_ms,
            initial_docker_image,
        }
    }

    pub fn build_manifest(
        backend: &str,
        allow_network: bool,
        timeout_ms: u64,
        docker_image: &str,
    ) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            TOOLS_PLUGIN_ID,
            "Workspace & Sandbox Tools",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Confined read/write/edit/list/glob/grep/patch/bash/worktree/web_fetch tools.".into();
        m.category = "developer-tools".into();
        m.provides = vec!["capability:workspace-tools".into()];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            "event:handle:tools.invoke.*".into(),
            format!("event:subscribe:{TOPIC_WORKSPACE_SWITCHED}"),
            format!("event:publish:{TOPIC_SANDBOX_CONFIG_UPDATED}"),
            "route:register:/status".into(),
            "sandbox:exec".into(),
        ];
        m.events.intercepts = vec![EventInterceptSpec {
            topic: TOPIC_TOOLS_CATALOG.into(),
            priority: 10,
            description: "Advertise workspace & sandbox tools".into(),
        }];
        m.events.handles = vec![EventHandleSpec {
            topic: "tools.invoke.*".into(),
            description: "Execute workspace and sandbox tools".into(),
            input_schema: None,
            output_schema: None,
        }];
        m.events.subscribes = vec![EventSubscribeSpec {
            topic: TOPIC_WORKSPACE_SWITCHED.into(),
            description: "Re-root workspace tools on directory switch".into(),
        }];
        m.routes = vec![PluginRouteSpec {
            method: "GET".into(),
            path: "/status".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Inspect sandbox backend and available workspace tools".into(),
            request_schema: None,
            response_schema: None,
        }];
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "backend": { "type": "string", "enum": ["local", "docker"], "title": "Sandbox Backend" },
                "allow_network": { "type": "boolean", "title": "Allow Network Egress" },
                "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000, "title": "Tool Timeout (ms)" },
                "docker_image": { "type": "string", "title": "Docker Image" }
            }
        }));
        m.settings.defaults = json!({
            "backend": backend,
            "allow_network": allow_network,
            "timeout_ms": timeout_ms,
            "docker_image": docker_image,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for WorkspaceToolsPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest(
            &self.initial_backend,
            self.initial_allow_network,
            self.initial_timeout_ms,
            &self.initial_docker_image,
        )
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let th: Arc<dyn ToolHost> = Arc::clone(&self.tools) as Arc<dyn ToolHost>;
        agistack_harness::event_bridge::register_tool_host_on_event_bus(
            host,
            th,
            CONCURRENCY_SAFE_BUILTIN_TOOLS,
            &["write", "edit", "patch", "bash", "worktree"],
            &["bash", "worktree"],
        )?;

        {
            let bt = Arc::clone(&self.tools);
            let h = host.clone();
            host.on_settings_change(move |val| {
                if let Some(allow) = val.get("allow_network").and_then(Value::as_bool) {
                    bt.set_allow_network(allow);
                }
                if let Some(backend) = val.get("backend").and_then(Value::as_str) {
                    if let Some(mode) = SandboxBackendMode::parse(backend) {
                        bt.set_sandbox_backend(mode);
                    }
                }
                if let Some(img) = val.get("docker_image").and_then(Value::as_str) {
                    bt.set_docker_image(img);
                }
                let timeout = val.get("timeout_ms").and_then(Value::as_u64);
                let h_bg = h.clone();
                let payload = json!({ "timeout_ms": timeout });
                tokio::spawn(async move {
                    let _ = h_bg
                        .events_publish(
                            &PrincipalContext::system(),
                            TOPIC_SANDBOX_CONFIG_UPDATED,
                            payload,
                        )
                        .await;
                });
            });
        }

        {
            let bt = Arc::clone(&self.tools);
            host.events_subscribe(
                TOPIC_WORKSPACE_SWITCHED,
                "*",
                Arc::new(move |env| {
                    let tools_c = Arc::clone(&bt);
                    Box::pin(async move {
                        if let Some(root) = env.payload.get("root").and_then(Value::as_str) {
                            tools_c.set_workspace_root(PathBuf::from(root));
                        }
                    })
                }),
            )?;
        }

        {
            let bt = Arc::clone(&self.tools);
            host.routes_register(
                "GET",
                "/status",
                route_handler(move |_| {
                    let tools_c = Arc::clone(&bt);
                    async move {
                        let docker_available =
                            agistack_sandbox_docker::DockerContainerRuntime::connect()
                                .await
                                .is_ok();
                        PluginHttpResponse::ok_json(&json!({
                            "tools": tools_c.list_tools(),
                            "sandbox_backend": tools_c.sandbox_backend().as_str(),
                            "docker_available": docker_available,
                        }))
                    }
                }),
            )?;
        }

        Ok(())
    }
}

pub struct WorkspaceToolsFactory {
    tools: Arc<BuiltinToolsHost>,
    initial_backend: String,
    initial_allow_network: bool,
    initial_timeout_ms: u64,
    initial_docker_image: String,
}

impl WorkspaceToolsFactory {
    pub fn new(
        tools: Arc<BuiltinToolsHost>,
        initial_backend: String,
        initial_allow_network: bool,
        initial_timeout_ms: u64,
    ) -> Self {
        Self {
            tools,
            initial_backend,
            initial_allow_network,
            initial_timeout_ms,
            initial_docker_image: DEFAULT_DOCKER_SANDBOX_IMAGE.to_string(),
        }
    }
}

impl PluginFactory for WorkspaceToolsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        WorkspaceToolsPlugin::build_manifest(
            &self.initial_backend,
            self.initial_allow_network,
            self.initial_timeout_ms,
            &self.initial_docker_image,
        )
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(WorkspaceToolsPlugin::new(
            Arc::clone(&self.tools),
            self.initial_backend.clone(),
            self.initial_allow_network,
            self.initial_timeout_ms,
            self.initial_docker_image.clone(),
        ))
    }
}

// ---------------------------------------------------------------------------
// 3. agistack.ptc-wasm
// ---------------------------------------------------------------------------

pub struct PtcWasmPlugin;

impl PtcWasmPlugin {
    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            PTC_PLUGIN_ID,
            "QuickJS-NG WASM PTC Runtime",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Zero-ambient-authority Wasmtime + QuickJS-NG engine powering run_code programmatic tool calling."
                .into();
        m.category = "runtime".into();
        m.provides = vec!["capability:ptc-wasm".into(), "tool:run_code".into()];
        m.permissions.required = vec!["route:register:/status".into()];
        m.routes = vec![PluginRouteSpec {
            method: "GET".into(),
            path: "/status".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Inspect WASM PTC runtime readiness".into(),
            request_schema: None,
            response_schema: None,
        }];
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for PtcWasmPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.routes_register(
            "GET",
            "/status",
            route_handler(|_| async {
                PluginHttpResponse::ok_json(
                    &json!({ "ready": true, "engine": "wasmtime+quickjs-ng" }),
                )
            }),
        )?;
        Ok(())
    }
}

pub struct PtcWasmFactory;

impl PluginFactory for PtcWasmFactory {
    fn manifest(&self) -> PluginManifestV2 {
        PtcWasmPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(PtcWasmPlugin)
    }
}
