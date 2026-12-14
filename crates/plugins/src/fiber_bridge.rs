//! Zero-privilege `PluginFactory`, disk-package `PackageZeroPrivilegePlugin`,
//! UI assembly snapshot structs, and serialized view/result models for [`PluginManager`](crate::PluginManager).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use agistack_runtime::{
    route_handler, DeclaredPermission, FiberState, PluginManifestV2, PluginRouteSpec,
    PluginRuntimeKind, PluginUiCommandSpec, PluginUiSlotSpec, PluginUiViewSpec, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, SettingsScope, WasmJsExecutorPort,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::manifest::CompatibilityReport;
use crate::wasm_host::WasmPluginToolHost;

/// Uniform factory implemented by any statically-packaged `native_module` plugin.
///
/// Packaging a plugin in the single Rust binary grants ZERO extra privileges:
/// it still declares a complete [`PluginManifestV2`] and runs strictly through
/// [`ScopedHostApi`].
pub trait PluginFactory: Send + Sync {
    fn manifest(&self) -> PluginManifestV2;
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin>;
    fn readme_markdown(&self) -> Option<String> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstalledPluginView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub kind: PluginRuntimeKind,
    /// `"packaged"`, `"market"`, or `"local"`.
    pub source: String,
    pub state: FiberState,
    pub enabled: bool,
    pub listed_by_default: bool,
    pub provides: Vec<String>,
    pub dependencies: Vec<String>,
    pub dependents: Vec<String>,
    pub tools: Vec<String>,
    pub permissions_required: Vec<String>,
    pub permissions_granted: Vec<String>,
    pub declared_permissions: Vec<DeclaredPermission>,
    pub routes: Vec<PluginRouteSpec>,
    pub ui_views: Vec<PluginUiViewSpec>,
    pub ui_slots: Vec<PluginUiSlotSpec>,
    pub ui_commands: Vec<PluginUiCommandSpec>,
    pub settings_scope: SettingsScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<Value>,
    pub ui_schema: Value,
    pub secret_fields: Vec<String>,
    pub config: Value,
    pub config_revision: u64,
    pub compatibility: CompatibilityReport,
    pub can_uninstall: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInspectResult {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub kind: PluginRuntimeKind,
    pub author: Option<String>,
    pub category: String,
    pub engine_range: Option<String>,
    pub platforms: Vec<String>,
    pub provides: Vec<String>,
    pub dependencies: Vec<String>,
    pub permissions_required: Vec<String>,
    pub declared_permissions: Vec<DeclaredPermission>,
    pub declared_tools: Vec<String>,
    pub declared_routes: Vec<PluginRouteSpec>,
    pub declared_ui_views: Vec<PluginUiViewSpec>,
    pub declared_ui_slots: Vec<PluginUiSlotSpec>,
    pub has_skills: bool,
    pub has_workflows: bool,
    pub has_rules: bool,
    pub has_ui_assets: bool,
    pub entries_valid: bool,
    pub entry_error: Option<String>,
    pub compatibility: CompatibilityReport,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub readme_markdown: Option<String>,
    pub config_schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInstallRequest {
    pub spec: String,
    #[serde(default)]
    pub allow_incompatible: bool,
    #[serde(default)]
    pub accept_risk: bool,
    #[serde(default)]
    pub risk_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginToggleResult {
    pub plugin_id: String,
    pub enabled: bool,
    pub state: FiberState,
    pub needs_restart: bool,
    pub needs_reload: bool,
    pub affected_plugins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginConfigUpdateResult {
    pub plugin_id: String,
    pub applied: bool,
    pub config: Value,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPermissionsUpdateResult {
    pub plugin_id: String,
    pub granted_permissions: Vec<String>,
    pub reloaded: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiAssemblyView {
    pub plugin_id: String,
    pub plugin_name: String,
    pub full_view_id: String,
    pub view: PluginUiViewSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiAssemblySlot {
    pub plugin_id: String,
    pub slot: PluginUiSlotSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiAssemblyCommand {
    pub plugin_id: String,
    pub command: PluginUiCommandSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiAssemblySettingsSection {
    pub plugin_id: String,
    pub revision: u64,
    pub plugin_name: String,
    pub description: String,
    pub scope: SettingsScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
    pub ui_schema: Value,
    pub secret_fields: Vec<String>,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_view: Option<PluginUiViewSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_asset_url: Option<String>,
}

/// Authoritative UI assembly payload aggregated by the Host from all active plugins.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct UiAssemblySnapshot {
    pub active_plugins: Vec<String>,
    pub views: Vec<UiAssemblyView>,
    pub slots: Vec<UiAssemblySlot>,
    pub commands: Vec<UiAssemblyCommand>,
    pub settings_sections: Vec<UiAssemblySettingsSection>,
}

#[derive(Debug, Clone)]
pub(crate) struct InstalledPackageState {
    pub(crate) dir: PathBuf,
    pub(crate) manifest: PluginManifestV2,
    pub(crate) source: String,
    pub(crate) readme: Option<String>,
}

/// Disk-installed external plugin adapter implementing [`ZeroPrivilegePlugin`]
/// strictly through [`ScopedHostApi`].
pub(crate) struct PackageZeroPrivilegePlugin {
    pub(crate) package_dir: PathBuf,
    pub(crate) manifest: PluginManifestV2,
    pub(crate) ptc: Arc<dyn WasmJsExecutorPort>,
}

#[async_trait]
impl ZeroPrivilegePlugin for PackageZeroPrivilegePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let plugin_id = self.manifest.id.clone();

        // 1. Activate QuickJS-NG WASM runtime (Tools + HTTP Routes + Events).
        if self.manifest.runtime.kind == PluginRuntimeKind::WasmJs {
            let wasm = Arc::new(
                WasmPluginToolHost::from_manifest(
                    &self.manifest,
                    &self.package_dir,
                    Arc::clone(&self.ptc),
                    host.settings_cell(),
                )
                .map_err(RuntimeError::Other)?
                .with_host(host.clone()),
            );

            // 1a. Advertise tools on `tools.catalog` waterfall and handle `tools.invoke.<name>`.
            let mut registered_tool_topics = BTreeSet::new();
            if !self.manifest.runtime.tools.is_empty() {
                let tool_specs = self.manifest.runtime.tools.clone();
                let pid = plugin_id.clone();
                host.events_intercept(
                    "tools.catalog",
                    50,
                    Arc::new(move |mut env, next| {
                        let specs = tool_specs.clone();
                        let owner = pid.clone();
                        Box::pin(async move {
                            let mut tools = env
                                .payload
                                .get("tools")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            for t in &specs {
                                let (read_only, mutating, elevated) = t.effective_risk_flags();
                                tools.push(json!({
                                    "plugin_id": owner,
                                    "name": t.name,
                                    "description": format!("[plugin:{owner}] {}", t.description),
                                    "input_schema": t.input_schema,
                                    "read_only": read_only,
                                    "mutating": mutating,
                                    "elevated": elevated,
                                }));
                            }
                            env.payload["tools"] = Value::Array(tools);
                            next(env).await
                        })
                    }),
                )?;

                for tool in &self.manifest.runtime.tools {
                    let tname = tool.name.clone();
                    let topic = format!("tools.invoke.{tname}");
                    registered_tool_topics.insert(topic.clone());
                    let w = Arc::clone(&wasm);
                    host.events_handle(
                        topic,
                        Arc::new(move |env| {
                            let w_inner = Arc::clone(&w);
                            let name = tname.clone();
                            Box::pin(async move {
                                let caller = env.to_principal();
                                let args = env
                                    .payload
                                    .get("arguments")
                                    .cloned()
                                    .unwrap_or_else(|| env.payload.clone());
                                let args_str = serde_json::to_string(&args)
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                let output = w_inner
                                    .call_tool_with_principal(&name, &args_str, caller)
                                    .await
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                Ok(json!({ "output": output }))
                            })
                        }),
                    )?;
                }
            }

            // 1b. Register declared isolated HTTP routes `/api/v1/p/{plugin_id}{path}`.
            for route in &self.manifest.routes {
                if route.method.eq_ignore_ascii_case("WS") {
                    continue;
                }
                let w = Arc::clone(&wasm);
                host.routes_register(
                    &route.method,
                    &route.path,
                    route_handler(move |req| {
                        let w_inner = Arc::clone(&w);
                        async move { w_inner.call_route(req).await }
                    }),
                )?;
            }

            // 1c. Subscribe to declared domain events via `handleEvent(envelope, config)`.
            for sub in &self.manifest.events.subscribes {
                let w = Arc::clone(&wasm);
                host.events_subscribe(
                    sub.topic.clone(),
                    "*",
                    Arc::new(move |env| {
                        let w_inner = Arc::clone(&w);
                        Box::pin(async move {
                            let _ = w_inner.call_event(env).await;
                        })
                    }),
                )?;
            }

            // 1d. Register custom `events.handles` request/reply topics.
            for handle_spec in &self.manifest.events.handles {
                if registered_tool_topics.contains(&handle_spec.topic) {
                    continue;
                }
                let w = Arc::clone(&wasm);
                host.events_handle(
                    handle_spec.topic.clone(),
                    Arc::new(move |env| {
                        let w_inner = Arc::clone(&w);
                        Box::pin(async move {
                            w_inner
                                .call_event_request(env)
                                .await
                                .map_err(RuntimeError::Other)
                        })
                    }),
                )?;
            }

            // 1e. Register custom `events.intercepts` waterfall middlewares.
            for ic_spec in &self.manifest.events.intercepts {
                if ic_spec.topic == "tools.catalog" && !self.manifest.runtime.tools.is_empty() {
                    continue;
                }
                let w = Arc::clone(&wasm);
                host.events_intercept(
                    ic_spec.topic.clone(),
                    ic_spec.priority,
                    Arc::new(move |mut env, next| {
                        let w_inner = Arc::clone(&w);
                        Box::pin(async move {
                            let res = w_inner
                                .call_event_intercept(env.clone())
                                .await
                                .map_err(RuntimeError::Other)?;
                            if res.is_null() {
                                return next(env).await;
                            }
                            if let Some(obj) = res.as_object() {
                                if obj
                                    .get("short_circuit")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false)
                                {
                                    return Ok(obj
                                        .get("result")
                                        .or_else(|| obj.get("payload"))
                                        .cloned()
                                        .unwrap_or(Value::Null));
                                }
                                if let Some(next_payload) = obj.get("payload") {
                                    env.payload = next_payload.clone();
                                    return next(env).await;
                                }
                            }
                            env.payload = res;
                            next(env).await
                        })
                    }),
                )?;
            }
        }

        // 2. Mount declarative Skills/Workflows/Rules via decoupled Host Event Bus requests.
        let system = PrincipalContext::system();
        if let Some(rel) = &self.manifest.assets.skills_dir {
            let dir = self.package_dir.join(rel);
            if dir.is_dir() {
                if let Err(err) = host
                    .events_request(
                        &system,
                        "skills.mount_dir",
                        json!({ "plugin_id": plugin_id, "dir": dir.to_string_lossy() }),
                    )
                    .await
                {
                    tracing::warn!(plugin = %plugin_id, error = %err, "failed to mount plugin skills directory");
                }
                let host_c = host.clone();
                let pid = plugin_id.clone();
                host.on_dispose_async(move || async move {
                    let _ = host_c
                        .events_request(
                            &PrincipalContext::system(),
                            "skills.unmount_dir",
                            json!({ "plugin_id": pid }),
                        )
                        .await;
                });
            }
        }

        if let Some(rel) = &self.manifest.assets.workflows_dir {
            let dir = self.package_dir.join(rel);
            if dir.is_dir() {
                if let Err(err) = host
                    .events_request(
                        &system,
                        "workflows.mount_dir",
                        json!({ "plugin_id": plugin_id, "dir": dir.to_string_lossy() }),
                    )
                    .await
                {
                    tracing::warn!(plugin = %plugin_id, error = %err, "failed to mount plugin workflows directory");
                }
                let host_c = host.clone();
                let pid = plugin_id.clone();
                host.on_dispose_async(move || async move {
                    let _ = host_c
                        .events_request(
                            &PrincipalContext::system(),
                            "workflows.unmount_dir",
                            json!({ "plugin_id": pid }),
                        )
                        .await;
                });
            }
        }

        if let Some(rel) = &self.manifest.assets.rules_dir {
            let dir = self.package_dir.join(rel);
            if dir.is_dir() {
                if let Err(err) = host
                    .events_request(
                        &system,
                        "rules.mount_dir",
                        json!({ "plugin_id": plugin_id, "dir": dir.to_string_lossy() }),
                    )
                    .await
                {
                    tracing::warn!(plugin = %plugin_id, error = %err, "failed to mount plugin rules directory");
                }
                let host_c = host.clone();
                let pid = plugin_id.clone();
                host.on_dispose_async(move || async move {
                    let _ = host_c
                        .events_request(
                            &PrincipalContext::system(),
                            "rules.unmount_dir",
                            json!({ "plugin_id": pid }),
                        )
                        .await;
                });
            }
        }

        // 3. Connect declared MCP servers via decoupled Host Event Bus requests.
        for cfg in &self.manifest.runtime.mcp_servers {
            let enabled = cfg.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            if !enabled {
                continue;
            }
            let server_name = cfg
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&plugin_id)
                .to_string();
            if let Err(err) = host
                .events_request(
                    &system,
                    "mcp.server.connect",
                    json!({ "plugin_id": plugin_id, "config": cfg }),
                )
                .await
            {
                tracing::warn!(plugin = %plugin_id, server = %server_name, error = %err, "failed to connect plugin MCP server");
            }
            let host_c = host.clone();
            host.on_dispose_async(move || async move {
                let _ = host_c
                    .events_request(
                        &PrincipalContext::system(),
                        "mcp.server.disconnect",
                        json!({ "name": server_name }),
                    )
                    .await;
            });
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "fiber_bridge_tests.rs"]
mod tests;
