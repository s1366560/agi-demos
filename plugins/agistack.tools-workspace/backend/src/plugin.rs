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
    tool_invoke_topic, TOPIC_SANDBOX_CONFIG_UPDATED, TOPIC_TOOLS_CATALOG,
};
use agistack_plugin_sdk::native::PluginFactory;
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, PluginManifestV2, PrincipalContext, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_tools_builtin::{
    BuiltinToolCallOptions, BuiltinToolsHost, SandboxBackendMode, DEFAULT_DOCKER_SANDBOX_IMAGE,
};
use async_trait::async_trait;
use serde_json::{json, Value};

mod bot_ports;
mod policy;
mod scoped_sandbox_fs;
mod scoped_subprocess;
use agistack_dev_workspace_contracts::WorkspaceAccess;
pub const TOOLS_PLUGIN_ID: &str = "agistack.tools-workspace";
use crate::plugin::scoped_subprocess::ScopedHostSubprocessAdapter;
use agistack_harness::event_bridge::resolve_tool_roots;

pub struct WorkspaceToolsPlugin {
    access: Arc<dyn WorkspaceAccess>,
    startup_root: PathBuf,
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
        access: Arc<dyn WorkspaceAccess>,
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
            access,
            startup_root: workspace_root,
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
        let mut m = crate::manifest();
        m.runtime.parallel = false;
        let default_backend = if enforce_docker { "docker" } else { backend };
        if enforce_docker {
            if let Some(schema) = m.settings.schema.as_mut() {
                schema["properties"]["backend"]["enum"] = json!(["docker"]);
            }
        }
        m.settings.defaults = json!({
            "backend": default_backend,
            "sandbox_mode": sandbox_mode.as_str(),
            "allow_network": allow_network,
            "timeout_ms": timeout_ms,
            "docker_image": docker_image,
        });
        m
    }

    #[cfg(feature = "test-support")]
    pub fn test_tools(&self) -> Arc<BuiltinToolsHost> {
        self.tools.clone()
    }

    pub fn workspace_roots(&self) -> Vec<PathBuf> {
        self.tools.workspace_roots()
    }

    pub fn sandbox_settings(&self) -> (SandboxBackendMode, SandboxMode, bool, String) {
        (
            self.tools.sandbox_backend(),
            self.tools.sandbox_mode(),
            self.tools.allow_network(),
            self.tools.docker_image(),
        )
    }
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
                if host.has_stream_policy() {
                    let normalized = initial_settings.clone();
                    let api = host.clone();
                    host.on_published(move || async move {
                        let _ = api.settings_update(normalized);
                    })?;
                } else {
                    let _ = host.settings_update(initial_settings.clone());
                }
            }
        }
        apply_workspace_tools_settings(&self.tools, &initial_settings, self.enforce_docker);
        let initial_timeout_ms = initial_settings
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .filter(|&ms| ms != self.initial_timeout_ms);

        let defs = policy::catalog(host, &self.tools).await?;
        bot_ports::register_workspace(
            host,
            self.startup_root.clone(),
            self.tools.clone(),
            defs.clone().into(),
        )?;
        bot_ports::register_reference(host)?;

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
                        let mut args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let session_id = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .map(str::to_string);

                        if host_inner.sandbox_uses_remote_fs(session_id.as_deref())
                            && scoped_sandbox_fs::is_remote_fs_tool(&name)
                        {
                            let principal = env.to_principal();
                            let output = scoped_sandbox_fs::invoke_remote_fs_tool(
                                &host_inner,
                                &principal,
                                session_id.as_deref(),
                                &name,
                                &args,
                            )
                            .await?;
                            return Ok(json!({ "output": output }));
                        }

                        let snapshot = tools_c.workspace_roots();
                        let (env, roots) = resolve_tool_roots(env, snapshot, is_cloud).await?;

                        let fs_intent: Option<FsWriteIntent> = match env.payload.get("fs_guard") {
                            Some(v) if !v.is_null() => {
                                Some(serde_json::from_value(v.clone()).map_err(|e| {
                                    RuntimeError::Other(format!("invalid fs_guard payload: {e}"))
                                })?)
                            }
                            _ => None,
                        };

                        let selected =
                            policy::plan(&host_inner, &env.to_principal(), &name, &mut args)
                                .await?;
                        host_inner.require_capability(
                            &env.tenant_id,
                            &format!("event:handle:{}", env.topic),
                        )?;
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        if name == "web_fetch" && roots.is_empty() {
                            let output = agistack_tools_builtin::exec_tools::tool_web_fetch(&raw)
                                .await
                                .map_err(|e| map_tool_error(&env, e))?;
                            return Ok(json!({"output": selected.present(output)?}));
                        }
                        let guarded = matches!(
                            fs_intent,
                            Some(
                                FsWriteIntent::ReplaceIfVersion { .. }
                                    | FsWriteIntent::CreateIfAbsent
                            )
                        );
                        let tools_c = policy::guarded(
                            &host_inner,
                            &tools_c,
                            &env.tenant_id,
                            &env.topic,
                            guarded,
                        );
                        let scoped_subproc = ScopedHostSubprocessAdapter::new(
                            host_inner,
                            env.to_principal(),
                            tools_c.sandbox_backend().as_str(),
                            tools_c.docker_image(),
                        )
                        .with_session_id(session_id);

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
                            .map_err(|e| map_tool_error(&env, e))?;
                        Ok(json!({ "output": selected.present(output)? }))
                    })
                }),
            )?;
        }

        {
            let bt = Arc::clone(&self.tools);
            let h = host.clone();
            let enforce_docker = self.enforce_docker;
            host.on_settings_change(move |val| {
                if !h.is_current() {
                    return;
                }
                apply_workspace_tools_settings(&bt, val, enforce_docker);
                let timeout = val.get("timeout_ms").and_then(Value::as_u64);
                let h_bg = h.clone();
                let payload = json!({ "timeout_ms": timeout });
                tokio::spawn(async move {
                    if !h_bg.is_current() {
                        return;
                    }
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

        let bt = Arc::clone(&self.tools);
        self.access
            .subscribe_with_optional_reload(
                host,
                Arc::new(move |roots, _| bt.set_workspace_roots(roots)),
            )
            .await?;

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
            let api = host.clone();
            let announce = move || async move {
                let _ = api
                    .events_publish(
                        &PrincipalContext::system(),
                        TOPIC_SANDBOX_CONFIG_UPDATED,
                        json!({ "timeout_ms": timeout }),
                    )
                    .await;
            };
            if host.has_stream_policy() {
                host.on_published(announce)?;
            } else {
                announce().await;
            }
        }

        Ok(())
    }
}

pub struct WorkspaceToolsFactory {
    locks: agistack_tools_builtin::FsLockStripes,
    access: Arc<dyn WorkspaceAccess>,
    startup_root: PathBuf,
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
        access: Arc<dyn WorkspaceAccess>,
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
            locks: Default::default(),
            access,
            startup_root: workspace_root,
            initial_backend,
            initial_sandbox_mode,
            initial_allow_network,
            initial_timeout_ms,
            initial_docker_image: docker_image,
            enforce_docker: false,
            docker_hardening: DockerHardeningPolicy::default(),
        }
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
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }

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
        let mut plugin = WorkspaceToolsPlugin::from_config(
            self.access.clone(),
            self.startup_root.clone(),
            self.initial_backend.clone(),
            self.initial_sandbox_mode,
            self.initial_allow_network,
            self.initial_timeout_ms,
            self.initial_docker_image.clone(),
        )
        .with_enforce_docker(self.enforce_docker)
        .with_docker_hardening(self.docker_hardening.clone());
        plugin.tools = Arc::new(
            plugin
                .tools
                .as_ref()
                .clone()
                .with_file_locks(self.locks.clone()),
        );
        Arc::new(plugin)
    }
}

fn map_tool_error(
    env: &agistack_plugin_sdk::native::EventEnvelope,
    err: agistack_core::ports::CoreError,
) -> RuntimeError {
    match err {
        agistack_core::ports::CoreError::ToolRejected(msg) => env.reject_tool(msg),
        other => RuntimeError::Other(other.to_string()),
    }
}

#[cfg(test)]
mod web_fetch_rejection_tests {
    use super::*;
    use agistack_core::ports::CoreError;
    use agistack_plugin_sdk::native::EventEnvelope;

    #[test]
    fn map_tool_error_preserves_non_rejected_ssrf_and_forwards_rejection_reason() {
        let env = EventEnvelope::new(
            tool_invoke_topic("web_fetch"),
            "agistack.agent-runtime",
            &PrincipalContext::local_desktop(),
            json!({"session_id": "s1", "arguments": {}}),
        );
        let rejected = map_tool_error(
            &env,
            CoreError::ToolRejected("invalid web_fetch args".into()),
        );
        assert!(rejected.to_string().contains("invalid web_fetch args"));
        let ssrf = map_tool_error(
            &env,
            CoreError::Tool("SSRF_DENIED: disallowed URL scheme 'file'".into()),
        );
        assert!(matches!(ssrf, RuntimeError::Other(ref msg) if msg.contains("SSRF_DENIED")));
    }
}
