//! Zero-privilege `agistack.tools-workspace` and `agistack.ptc-wasm` plugins.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::fs_port::FsWriteIntent;
use agistack_core::ports::ToolHost;
use agistack_core::SandboxMode;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_SANDBOX_CONFIG_UPDATED, TOPIC_TOOLS_CATALOG, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, EventHandleSpec, EventInterceptSpec, EventSubscribeSpec, PluginHttpResponse,
    PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PrincipalContext, RouteAuthMode,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_tools_builtin::{
    os_confinement_available, BuiltinToolCallOptions, BuiltinToolsHost, SandboxBackendMode,
};
use async_trait::async_trait;
use serde_json::{json, Value};

pub const TOOLS_PLUGIN_ID: &str = "agistack.tools-workspace";
pub const PTC_PLUGIN_ID: &str = "agistack.ptc-wasm";

// ---------------------------------------------------------------------------
// 1. agistack.tools-workspace
// ---------------------------------------------------------------------------

pub struct WorkspaceToolsPlugin {
    tools: Arc<BuiltinToolsHost>,
    initial_backend: String,
    initial_sandbox_mode: SandboxMode,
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
        let initial_sandbox_mode = tools.sandbox_mode();
        Self {
            tools,
            initial_backend,
            initial_sandbox_mode,
            initial_allow_network,
            initial_timeout_ms,
            initial_docker_image,
        }
    }

    pub fn with_initial_sandbox_mode(mut self, mode: SandboxMode) -> Self {
        self.initial_sandbox_mode = mode;
        self
    }

    pub fn build_manifest(
        backend: &str,
        sandbox_mode: SandboxMode,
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
                "sandbox_mode": { "type": "string", "enum": ["read_only", "workspace_write", "danger_full_access"], "title": "Sandbox Mode" },
                "allow_network": { "type": "boolean", "title": "Allow Network Egress" },
                "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000, "title": "Tool Timeout (ms)" },
                "docker_image": { "type": "string", "title": "Docker Image" }
            }
        }));
        m.settings.defaults = json!({
            "backend": backend,
            "sandbox_mode": sandbox_mode.as_str(),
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
            self.initial_sandbox_mode,
            self.initial_allow_network,
            self.initial_timeout_ms,
            &self.initial_docker_image,
        )
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let defs = self.tools.tool_definitions().unwrap_or_default();
        let catalog_items: Vec<Value> = defs
            .iter()
            .map(|d| {
                let risk = self.tools.tool_risk(&d.name);
                json!({
                    "plugin_id": TOOLS_PLUGIN_ID,
                    "name": d.name,
                    "description": d.description,
                    "input_schema": d.input_schema,
                    "read_only": risk.read_only,
                    "mutating": risk.mutating,
                    "elevated": risk.elevated,
                })
            })
            .collect();

        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            20,
            Arc::new(move |mut env, next| {
                let extra = catalog_items.clone();
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    tools.extend(extra);
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;

        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
        for def in defs {
            let tname = def.name.clone();
            let bt = Arc::clone(&self.tools);
            host.events_handle(
                tool_invoke_topic(&tname),
                Arc::new(move |env| {
                    let tools_c = Arc::clone(&bt);
                    let name = tname.clone();
                    Box::pin(async move {
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;

                        let ws_override: Option<PathBuf> = match env
                            .payload
                            .get("workspace_root")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(ws_raw) => {
                                let ws_str = ws_raw.to_string();
                                let default_ws = tools_c.workspace_root();
                                let caller_superadmin = env.caller_superadmin;
                                let canon = tokio::task::spawn_blocking(move || {
                                    let path = PathBuf::from(&ws_str);
                                    super::dev_workspace_auth::authorize_workspace_root_for_execution_detailed(
                                        &path,
                                        Some(&default_ws),
                                        is_cloud,
                                        caller_superadmin,
                                    )
                                    .map_err(|err| match err {
                                        super::dev_workspace_auth::WorkspaceAuthError::InvalidPath(
                                            msg,
                                        ) => RuntimeError::Other(msg),
                                        super::dev_workspace_auth::WorkspaceAuthError::PermissionDenied(
                                            reason,
                                        ) => RuntimeError::PermissionDenied {
                                            plugin: TOOLS_PLUGIN_ID.into(),
                                            capability: "workspace:root".into(),
                                            reason,
                                        },
                                    })
                                })
                                .await
                                .map_err(|e| RuntimeError::Other(e.to_string()))??;
                                Some(canon)
                            }
                            None => None,
                        };

                        let fs_intent: Option<FsWriteIntent> = match env.payload.get("fs_guard") {
                            Some(v) if !v.is_null() => Some(
                                serde_json::from_value(v.clone()).map_err(|e| {
                                    RuntimeError::Other(format!("invalid fs_guard payload: {e}"))
                                })?,
                            ),
                            _ => None,
                        };

                        let output = tools_c
                            .call_with_options(
                                &name,
                                &raw,
                                BuiltinToolCallOptions {
                                    workspace_root: ws_override.as_deref(),
                                    fs_intent,
                                },
                            )
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": output }))
                    })
                }),
            )?;
        }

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
                if let Some(s_mode) = val.get("sandbox_mode").and_then(Value::as_str) {
                    if let Some(parsed) = SandboxMode::parse(s_mode) {
                        bt.set_sandbox_mode(parsed);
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
                        if !env.caller_superadmin {
                            return;
                        }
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
                            "sandbox_mode": tools_c.sandbox_mode().as_str(),
                            "os_confinement_available": os_confinement_available(),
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
    initial_sandbox_mode: SandboxMode,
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
        let initial_sandbox_mode = tools.sandbox_mode();
        let initial_docker_image = tools.docker_image();
        Self {
            tools,
            initial_backend,
            initial_sandbox_mode,
            initial_allow_network,
            initial_timeout_ms,
            initial_docker_image,
        }
    }
}

impl PluginFactory for WorkspaceToolsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        WorkspaceToolsPlugin::build_manifest(
            &self.initial_backend,
            self.initial_sandbox_mode,
            self.initial_allow_network,
            self.initial_timeout_ms,
            &self.initial_docker_image,
        )
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(
            WorkspaceToolsPlugin::new(
                Arc::clone(&self.tools),
                self.initial_backend.clone(),
                self.initial_allow_network,
                self.initial_timeout_ms,
                self.initial_docker_image.clone(),
            )
            .with_initial_sandbox_mode(self.initial_sandbox_mode),
        )
    }
}

// ---------------------------------------------------------------------------
// 2. agistack.ptc-wasm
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

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_runtime::HostKernel;

    #[tokio::test]
    async fn workspace_tools_manifest_defaults_match_boot_sandbox_mode_and_resist_unrelated_updates(
    ) {
        let ws = tempfile::tempdir().unwrap();
        let tools = Arc::new(
            BuiltinToolsHost::new(ws.path(), "default").with_sandbox_mode(SandboxMode::ReadOnly),
        );
        let factory = WorkspaceToolsFactory::new(Arc::clone(&tools), "local".into(), false, 30_000);

        assert_eq!(
            factory.manifest().settings.defaults["sandbox_mode"],
            "read_only"
        );
        assert_eq!(
            factory.build().manifest().settings.defaults["sandbox_mode"],
            "read_only"
        );

        let kernel = HostKernel::new("desktop");
        kernel
            .mount_plugin(factory.build(), None, None)
            .await
            .unwrap();

        let key = format!("plugin:{TOOLS_PLUGIN_ID}");
        let mut cfg = kernel.context().settings().get_raw(&key).unwrap();
        assert_eq!(cfg["sandbox_mode"], "read_only");

        // Updating an unrelated field preserves read_only.
        cfg["timeout_ms"] = json!(45_000);
        kernel
            .context()
            .settings()
            .update_checked(&key, cfg, None)
            .unwrap();
        assert_eq!(tools.sandbox_mode(), SandboxMode::ReadOnly);

        // Partial update omitting sandbox_mode also preserves read_only.
        kernel
            .context()
            .settings()
            .update_checked(&key, json!({ "timeout_ms": 60_000 }), None)
            .unwrap();
        assert_eq!(tools.sandbox_mode(), SandboxMode::ReadOnly);

        // Explicit sandbox_mode update changes runtime mode while boot defaults stay immutable
        // so ProfilePatch diffing remains accurate.
        kernel
            .context()
            .settings()
            .update_checked(&key, json!({ "sandbox_mode": "workspace_write" }), None)
            .unwrap();
        assert_eq!(tools.sandbox_mode(), SandboxMode::WorkspaceWrite);
        assert_eq!(
            factory.manifest().settings.defaults["sandbox_mode"],
            "read_only"
        );
        assert_eq!(
            factory.build().manifest().settings.defaults["sandbox_mode"],
            "read_only"
        );
    }
}
