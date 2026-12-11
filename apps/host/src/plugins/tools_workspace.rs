//! Zero-privilege `agistack.tools-workspace` plugin.
//!
//! Instantiates its own `BuiltinToolsHost` internally and routes all subprocess
//! execution (`bash`, `worktree`) and backend availability queries strictly
//! through `ScopedHostApi::sandbox_exec` / `sandbox_availability` (`"sandbox:exec"`).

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
    route_handler, EventHandleSpec, EventInterceptSpec, EventSubscribeSpec, PluginDependencySpec,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PrincipalContext,
    RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_tools_builtin::{
    BuiltinToolCallOptions, BuiltinToolsHost, SandboxBackendMode, DEFAULT_DOCKER_SANDBOX_IMAGE,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::plugins::scoped_subprocess::ScopedHostSubprocessAdapter;

pub const TOOLS_PLUGIN_ID: &str = "agistack.tools-workspace";

pub struct WorkspaceToolsPlugin {
    tools: Arc<BuiltinToolsHost>,
    initial_backend: String,
    initial_sandbox_mode: SandboxMode,
    initial_allow_network: bool,
    initial_timeout_ms: u64,
    initial_docker_image: String,
    enforce_docker: bool,
    docker_hardening: DockerHardeningPolicy,
}

impl WorkspaceToolsPlugin {
    pub fn from_config(
        workspace_root: PathBuf,
        initial_backend: String,
        initial_sandbox_mode: SandboxMode,
        initial_allow_network: bool,
        initial_timeout_ms: u64,
        initial_docker_image: String,
    ) -> Self {
        let workspace_root = workspace_root.canonicalize().unwrap_or(workspace_root);
        let tools = Arc::new(BuiltinToolsHost::new(&workspace_root, "default"));
        tools.set_allow_network(initial_allow_network);
        tools.set_sandbox_backend(
            SandboxBackendMode::parse(&initial_backend).unwrap_or(SandboxBackendMode::Local),
        );
        tools.set_sandbox_mode(initial_sandbox_mode);
        tools.set_docker_image(&initial_docker_image);
        Self {
            tools,
            initial_backend,
            initial_sandbox_mode,
            initial_allow_network,
            initial_timeout_ms,
            initial_docker_image,
            enforce_docker: false,
            docker_hardening: DockerHardeningPolicy::default(),
        }
    }

    pub fn with_enforce_docker(mut self, enforce_docker: bool) -> Self {
        self.enforce_docker = enforce_docker;
        if enforce_docker {
            self.initial_backend = "docker".to_string();
            self.tools.set_sandbox_backend(SandboxBackendMode::Docker);
        }
        self
    }

    pub fn with_docker_hardening(mut self, docker_hardening: DockerHardeningPolicy) -> Self {
        self.docker_hardening = docker_hardening;
        self
    }

    pub fn build_manifest_with_policy(
        backend: &str,
        sandbox_mode: SandboxMode,
        allow_network: bool,
        timeout_ms: u64,
        docker_image: &str,
        enforce_docker: bool,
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
        m.dependencies = vec![PluginDependencySpec {
            target: "capability:dev-workspace".into(),
            version_range: None,
            optional: true,
        }];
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
        let backend_enum = if enforce_docker {
            json!(["docker"])
        } else {
            json!(["local", "docker"])
        };
        let default_backend = if enforce_docker { "docker" } else { backend };
        m.settings.category = Some("workspace".into());
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "backend": { "type": "string", "enum": backend_enum, "title": "Sandbox Backend" },
                "sandbox_mode": { "type": "string", "enum": ["read_only", "workspace_write", "danger_full_access"], "title": "Sandbox Mode" },
                "allow_network": { "type": "boolean", "title": "Allow Network Egress" },
                "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000, "title": "Tool Timeout (ms)" },
                "docker_image": { "type": "string", "minLength": 1, "title": "Docker Image" }
            }
        }));
        m.settings.defaults = json!({
            "backend": default_backend,
            "sandbox_mode": sandbox_mode.as_str(),
            "allow_network": allow_network,
            "timeout_ms": timeout_ms,
            "docker_image": docker_image,
        });
        m
    }
}

/// Revalidate the same immutable grant snapshot passed to the tool. A folder
/// removed or replaced with a symlink must not expand an existing grant.
fn validate_snapshot(roots: Vec<PathBuf>) -> RuntimeResult<Vec<PathBuf>> {
    let denied = || RuntimeError::PermissionDenied {
        plugin: TOOLS_PLUGIN_ID.into(),
        capability: "workspace:root".into(),
        reason: "Workspace grant expired or points to another directory".into(),
    };
    if roots.is_empty() {
        return Err(denied());
    }
    for root in &roots {
        let canonical = root.canonicalize().map_err(|_| denied())?;
        if canonical != *root || !canonical.is_dir() {
            return Err(denied());
        }
        super::dev_workspace_fs::validate_workspace_root_allowed(&canonical)
            .map_err(|_| denied())?;
    }
    Ok(roots)
}

/// A default turn may only use its original, still-mounted ordered roots.
/// Explicit sessions receive one validated root even when it is also primary.
fn resolve_call_roots(
    env: &agistack_runtime::EventEnvelope,
    available: Vec<PathBuf>,
    is_cloud: bool,
) -> RuntimeResult<Vec<PathBuf>> {
    let live = validate_snapshot(available)?;
    let root = env.payload.get("workspace_root");
    let frozen = env.payload.get("workspace_snapshot");
    if root.is_none() && frozen.is_none() {
        return Ok(vec![live[0].clone()]);
    }
    let denied = || RuntimeError::PermissionDenied {
        plugin: TOOLS_PLUGIN_ID.into(),
        capability: "workspace:root".into(),
        reason: "Workspace grant is invalid or no longer active".into(),
    };
    let session_id = env
        .payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if env.source_plugin != super::agent_runtime::AGENT_RUNTIME_PLUGIN_ID
        || env.caller_auth_method != "session_tool"
        || session_id.is_none()
        || env.user_id.strip_prefix("session:") != session_id
    {
        return Err(denied());
    }
    let raw = root
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(denied)?;
    let path = PathBuf::from(raw);
    if let Some(value) = frozen {
        if path != live[0] || (is_cloud && live.len() != 1) {
            return Err(denied());
        }
        let digest = agistack_harness::event_bridge::workspace_snapshot_digest(&live)
            .map_err(|_| denied())?;
        if value.as_str() != Some(&digest) {
            return Err(denied());
        }
        return Ok(live);
    }
    let canonical = super::dev_workspace_auth::authorize_workspace_root_for_execution_detailed(
        &path,
        Some(&live[0]),
        is_cloud,
        env.caller_superadmin,
    )
    .map_err(|err| match err {
        super::dev_workspace_auth::WorkspaceAuthError::InvalidPath(msg) => RuntimeError::Other(msg),
        super::dev_workspace_auth::WorkspaceAuthError::PermissionDenied(reason) => {
            RuntimeError::PermissionDenied {
                plugin: TOOLS_PLUGIN_ID.into(),
                capability: "workspace:root".into(),
                reason,
            }
        }
    })?;
    Ok(vec![canonical])
}

fn apply_workspace_tools_settings(tools: &BuiltinToolsHost, val: &Value, enforce_docker: bool) {
    if let Some(allow) = val.get("allow_network").and_then(Value::as_bool) {
        tools.set_allow_network(allow);
    }
    if enforce_docker {
        tools.set_sandbox_backend(SandboxBackendMode::Docker);
    } else if let Some(backend) = val.get("backend").and_then(Value::as_str) {
        if let Some(mode) = SandboxBackendMode::parse(backend) {
            tools.set_sandbox_backend(mode);
        }
    }
    if let Some(s_mode) = val.get("sandbox_mode").and_then(Value::as_str) {
        if let Some(parsed) = SandboxMode::parse(s_mode) {
            tools.set_sandbox_mode(parsed);
        }
    }
    if let Some(img) = val.get("docker_image").and_then(Value::as_str) {
        if !img.trim().is_empty() {
            tools.set_docker_image(img);
        }
    }
}

fn normalize_enforced_docker_settings(
    raw: &Value,
    default_docker_image: &str,
    default_sandbox_mode: SandboxMode,
    default_allow_network: bool,
    default_timeout_ms: u64,
) -> Value {
    let mut obj = raw.as_object().cloned().unwrap_or_default();
    obj.insert("backend".to_string(), json!("docker"));
    let valid_image = obj
        .get("docker_image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_docker_image.to_string());
    obj.insert("docker_image".to_string(), json!(valid_image));
    let valid_mode = obj
        .get("sandbox_mode")
        .and_then(Value::as_str)
        .and_then(SandboxMode::parse)
        .unwrap_or(default_sandbox_mode);
    obj.insert("sandbox_mode".to_string(), json!(valid_mode.as_str()));
    let valid_allow = obj
        .get("allow_network")
        .and_then(Value::as_bool)
        .unwrap_or(default_allow_network);
    obj.insert("allow_network".to_string(), json!(valid_allow));
    let valid_timeout = obj
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .filter(|ms| (1_000..=300_000).contains(ms))
        .unwrap_or(default_timeout_ms);
    obj.insert("timeout_ms".to_string(), json!(valid_timeout));
    Value::Object(obj)
}

#[async_trait]
impl ZeroPrivilegePlugin for WorkspaceToolsPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest_with_policy(
            &self.initial_backend,
            self.initial_sandbox_mode,
            self.initial_allow_network,
            self.initial_timeout_ms,
            &self.initial_docker_image,
            self.enforce_docker,
        )
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let mut initial_settings = host.settings_get();
        if self.enforce_docker {
            let normalized = normalize_enforced_docker_settings(
                &initial_settings,
                &self.initial_docker_image,
                self.initial_sandbox_mode,
                self.initial_allow_network,
                self.initial_timeout_ms,
            );
            if normalized != initial_settings {
                initial_settings = normalized;
                let _ = host.settings_update(initial_settings.clone());
            }
        }
        apply_workspace_tools_settings(&self.tools, &initial_settings, self.enforce_docker);
        let initial_timeout_ms = initial_settings
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .filter(|&ms| ms != self.initial_timeout_ms);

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
            let host_c = host.clone();
            host.events_handle(
                tool_invoke_topic(&tname),
                Arc::new(move |env| {
                    let tools_c = Arc::clone(&bt);
                    let host_inner = host_c.clone();
                    let name = tname.clone();
                    Box::pin(async move {
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;

                        let snapshot = tools_c.workspace_roots();
                        let (env, roots) = tokio::task::spawn_blocking(move || {
                            let roots = resolve_call_roots(&env, snapshot, is_cloud)?;
                            Ok::<_, RuntimeError>((env, roots))
                        })
                        .await
                        .map_err(|e| RuntimeError::Other(e.to_string()))??;

                        let fs_intent: Option<FsWriteIntent> = match env.payload.get("fs_guard") {
                            Some(v) if !v.is_null() => {
                                Some(serde_json::from_value(v.clone()).map_err(|e| {
                                    RuntimeError::Other(format!("invalid fs_guard payload: {e}"))
                                })?)
                            }
                            _ => None,
                        };

                        let scoped_subproc = ScopedHostSubprocessAdapter::new(
                            host_inner,
                            env.to_principal(),
                            tools_c.sandbox_backend().as_str(),
                            tools_c.docker_image(),
                        );

                        let output = tools_c
                            .call_with_roots(
                                &name,
                                &raw,
                                &roots,
                                BuiltinToolCallOptions {
                                    workspace_root: None,
                                    fs_intent,
                                    subprocess: Some(&scoped_subproc),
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
            let enforce_docker = self.enforce_docker;
            host.on_settings_change(move |val| {
                apply_workspace_tools_settings(&bt, val, enforce_docker);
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
                        let roots = super::dev_workspace_registry::event_roots(&env);
                        if !roots.is_empty() {
                            tools_c.set_workspace_roots(roots);
                        }
                    })
                }),
            )?;
        }

        {
            let bt = Arc::clone(&self.tools);
            let h = host.clone();
            let enforce_docker = self.enforce_docker;
            let hardening = self.docker_hardening.clone();
            host.routes_register(
                "GET",
                "/status",
                route_handler(move |req| {
                    let tools_c = Arc::clone(&bt);
                    let host_c = h.clone();
                    let hardening_c = hardening.clone();
                    async move {
                        let avail = host_c
                            .sandbox_availability(&req.principal)
                            .await
                            .unwrap_or_default();
                        PluginHttpResponse::ok_json(&json!({
                            "tools": tools_c.list_tools(),
                            "sandbox_backend": tools_c.sandbox_backend().as_str(),
                            "sandbox_mode": tools_c.sandbox_mode().as_str(),
                            "docker_image": tools_c.docker_image(),
                            "enforced_backend": enforce_docker.then_some("docker"),
                            "docker_hardening": hardening_c,
                            "os_confinement_available": avail.os_confinement_available,
                            "docker_available": avail.docker_available,
                        }))
                    }
                }),
            )?;
        }

        if let Some(timeout) = initial_timeout_ms {
            let _ = host
                .events_publish(
                    &PrincipalContext::system(),
                    TOPIC_SANDBOX_CONFIG_UPDATED,
                    json!({ "timeout_ms": timeout }),
                )
                .await;
        }

        Ok(())
    }
}

pub struct WorkspaceToolsFactory {
    workspace_roots: Vec<PathBuf>,
    initial_backend: String,
    initial_sandbox_mode: SandboxMode,
    initial_allow_network: bool,
    initial_timeout_ms: u64,
    initial_docker_image: String,
    enforce_docker: bool,
    docker_hardening: DockerHardeningPolicy,
}

impl WorkspaceToolsFactory {
    pub fn new(
        workspace_root: PathBuf,
        initial_backend: String,
        initial_sandbox_mode: SandboxMode,
        initial_allow_network: bool,
        initial_timeout_ms: u64,
        initial_docker_image: String,
    ) -> Self {
        let workspace_root = workspace_root.canonicalize().unwrap_or(workspace_root);
        let docker_image = if initial_docker_image.trim().is_empty() {
            DEFAULT_DOCKER_SANDBOX_IMAGE.to_string()
        } else {
            initial_docker_image
        };
        Self {
            workspace_roots: vec![workspace_root],
            initial_backend,
            initial_sandbox_mode,
            initial_allow_network,
            initial_timeout_ms,
            initial_docker_image: docker_image,
            enforce_docker: false,
            docker_hardening: DockerHardeningPolicy::default(),
        }
    }

    pub fn with_workspace_roots(mut self, roots: Vec<PathBuf>) -> Self {
        if !roots.is_empty() {
            self.workspace_roots = roots;
        }
        self
    }

    pub fn with_enforce_docker(mut self, enforce_docker: bool) -> Self {
        self.enforce_docker = enforce_docker;
        if enforce_docker {
            self.initial_backend = "docker".to_string();
        }
        self
    }

    pub fn with_docker_hardening(mut self, docker_hardening: DockerHardeningPolicy) -> Self {
        self.docker_hardening = docker_hardening;
        self
    }
}

impl PluginFactory for WorkspaceToolsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        WorkspaceToolsPlugin::build_manifest_with_policy(
            &self.initial_backend,
            self.initial_sandbox_mode,
            self.initial_allow_network,
            self.initial_timeout_ms,
            &self.initial_docker_image,
            self.enforce_docker,
        )
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let plugin = WorkspaceToolsPlugin::from_config(
            self.workspace_roots[0].clone(),
            self.initial_backend.clone(),
            self.initial_sandbox_mode,
            self.initial_allow_network,
            self.initial_timeout_ms,
            self.initial_docker_image.clone(),
        )
        .with_enforce_docker(self.enforce_docker)
        .with_docker_hardening(self.docker_hardening.clone());
        plugin
            .tools
            .set_workspace_roots(self.workspace_roots.clone());
        Arc::new(plugin)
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
        let factory = WorkspaceToolsFactory::new(
            ws.path().to_path_buf(),
            "local".into(),
            SandboxMode::ReadOnly,
            false,
            30_000,
            DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
        );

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

        let matched = kernel
            .routes()
            .match_route(TOOLS_PLUGIN_ID, "GET", "/status")
            .unwrap();
        let req = |p| agistack_runtime::PluginHttpRequest {
            method: "GET".into(),
            plugin_id: TOOLS_PLUGIN_ID.into(),
            relative_path: "/status".into(),
            full_path: format!("/api/v1/p/{TOOLS_PLUGIN_ID}/status"),
            path_params: Default::default(),
            query: Default::default(),
            headers: Default::default(),
            body: Vec::new(),
            principal: p,
            trace_id: String::new(),
        };

        cfg["timeout_ms"] = json!(45_000);
        kernel
            .context()
            .settings()
            .update_checked(&key, cfg, None)
            .unwrap();
        let r1 = (matched.handler)(req(PrincipalContext::local_desktop())).await;
        let b1: Value = serde_json::from_slice(r1.body_bytes()).unwrap();
        assert_eq!(b1["sandbox_mode"], "read_only");

        kernel
            .context()
            .settings()
            .update_checked(&key, json!({ "sandbox_mode": "workspace_write" }), None)
            .unwrap();
        let r2 = (matched.handler)(req(PrincipalContext::local_desktop())).await;
        let b2: Value = serde_json::from_slice(r2.body_bytes()).unwrap();
        assert_eq!(b2["sandbox_mode"], "workspace_write");
        assert_eq!(
            factory.manifest().settings.defaults["sandbox_mode"],
            "read_only"
        );
    }

    #[tokio::test]
    async fn workspace_tools_activate_hydrates_all_persisted_settings_immediately() {
        let ws = tempfile::tempdir().unwrap();
        let plugin = Arc::new(WorkspaceToolsPlugin::from_config(
            ws.path().to_path_buf(),
            "local".into(),
            SandboxMode::WorkspaceWrite,
            false,
            30_000,
            DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
        ));
        let kernel = HostKernel::new("desktop");
        let persisted = json!({
            "backend": "docker",
            "sandbox_mode": "read_only",
            "allow_network": true,
            "timeout_ms": 45_000,
            "docker_image": "custom-hardened:1.0"
        });
        kernel
            .mount_plugin(Arc::clone(&plugin) as _, Some(persisted), None)
            .await
            .unwrap();

        assert_eq!(plugin.tools.sandbox_backend(), SandboxBackendMode::Docker);
        assert_eq!(plugin.tools.sandbox_mode(), SandboxMode::ReadOnly);
        assert!(plugin.tools.allow_network());
        assert_eq!(plugin.tools.docker_image(), "custom-hardened:1.0");
    }

    #[cfg(unix)]
    #[test]
    fn workspace_snapshot_rejects_a_symlink_replacing_a_granted_directory() {
        let container = tempfile::tempdir().unwrap();
        let base = container.path().canonicalize().unwrap();
        let folder = base.join("workspace");
        let other = base.join("other");
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(&other).unwrap();
        let snapshot = validate_snapshot(vec![folder.clone()]).unwrap();
        std::fs::remove_dir(&folder).unwrap();
        std::os::unix::fs::symlink(other, folder).unwrap();
        assert!(validate_snapshot(snapshot).is_err());
    }
}
