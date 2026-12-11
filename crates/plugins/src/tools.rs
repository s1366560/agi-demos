//! Self-referential Agent-First plugin & runtime inspection tools (matching
//! DeepSeek Harness `plugin_market`, `plugin_manager`, and `cordis_inspect`):
//! - `plugin_market`: read-only catalog search, index listing, versions, detail.
//! - `plugin_manager`: approval-gated lifecycle mutations (install, uninstall,
//!   update, enable, disable, inspect, exemptions, task status).
//! - `runtime_inspect`: read-only live microkernel introspection (`services`,
//!   `plugins`, `configs`, `runtime`, `tools`, `diagnostics`).

use std::sync::Arc;

use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::manager::{PluginInstallRequest, PluginManager};
use crate::market::MarketSearchQuery;

pub const PLUGIN_MARKET_TOOL: &str = "plugin_market";
pub const PLUGIN_MANAGER_TOOL: &str = "plugin_manager";
pub const RUNTIME_INSPECT_TOOL: &str = "runtime_inspect";

/// Agent-facing `ToolHost` exposing `plugin_market`, `plugin_manager`, and `runtime_inspect`.
pub struct PluginToolsHost {
    manager: Arc<PluginManager>,
}

impl PluginToolsHost {
    pub fn new(manager: Arc<PluginManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl ToolHost for PluginToolsHost {
    fn list_tools(&self) -> Vec<String> {
        vec![
            PLUGIN_MARKET_TOOL.to_string(),
            PLUGIN_MANAGER_TOOL.to_string(),
            RUNTIME_INSPECT_TOOL.to_string(),
        ]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            PLUGIN_MARKET_TOOL => Some(ToolDefinition::new(
                PLUGIN_MARKET_TOOL,
                "Search configured plugin market indexes, list available versions, and inspect plugin manifests/READMEs (read-only).",
                json!({
                    "type": "object",
                    "required": ["action"],
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["list_indexes", "search", "versions", "detail"]
                        },
                        "query": { "type": "string" },
                        "category": { "type": "string" },
                        "kind": { "type": "string" },
                        "sort": { "type": "string", "enum": ["relevance", "stars", "forks", "updated", "name"] },
                        "plugin_id": { "type": "string" },
                        "spec": { "type": "string" },
                        "page": { "type": "integer", "minimum": 1 },
                        "page_size": { "type": "integer", "minimum": 1, "maximum": 50 }
                    }
                }),
            )),
            PLUGIN_MANAGER_TOOL => Some(ToolDefinition::new(
                PLUGIN_MANAGER_TOOL,
                "Manage AGI Stack plugins live: list, inspect, enable, disable, install, update, uninstall, check task status, and manage SemVer compatibility exemptions.",
                json!({
                    "type": "object",
                    "required": ["action"],
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": [
                                "list",
                                "inspect",
                                "enable",
                                "disable",
                                "install",
                                "update",
                                "uninstall",
                                "task_status",
                                "list_exemptions",
                                "allow_version",
                                "revoke_version"
                            ]
                        },
                        "plugin_id": { "type": "string" },
                        "spec": { "type": "string" },
                        "version": { "type": "string" },
                        "task_id": { "type": "string" },
                        "allow_incompatible": { "type": "boolean" },
                        "accept_risk": { "type": "boolean" },
                        "reason": { "type": "string" },
                        "wait": { "type": "boolean", "description": "Wait briefly for install/update/uninstall task completion" }
                    }
                }),
            )),
            RUNTIME_INSPECT_TOOL => Some(ToolDefinition::new(
                RUNTIME_INSPECT_TOOL,
                "Inspect the live AGI Stack microkernel runtime: active capability seams (services), mounted plugin fibers & dependency graph (plugins), redacted settings schemas (configs), runtime summary (runtime), live tools (tools), and environment diagnostics (diagnostics).",
                json!({
                    "type": "object",
                    "required": ["scope"],
                    "properties": {
                        "scope": {
                            "type": "string",
                            "enum": ["services", "plugins", "configs", "runtime", "tools", "diagnostics"]
                        }
                    }
                }),
            )),
            _ => None,
        }
    }

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        match name {
            PLUGIN_MARKET_TOOL | RUNTIME_INSPECT_TOOL => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::read_only()
            }
            PLUGIN_MANAGER_TOOL => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::elevated()
            }
            _ => agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed(),
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let args: Value = if input_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(input_json)
                .map_err(|e| CoreError::Tool(format!("invalid JSON for '{tool}': {e}")))?
        };
        let out = match tool {
            PLUGIN_MARKET_TOOL => self.handle_market(&args).await,
            PLUGIN_MANAGER_TOOL => self.handle_manager(&args).await,
            RUNTIME_INSPECT_TOOL => self.handle_inspect(&args).await,
            other => Err(format!("unknown plugin tool '{other}'")),
        }
        .map_err(CoreError::Tool)?;

        serde_json::to_string_pretty(&out)
            .map_err(|e| CoreError::Tool(format!("serialize tool output: {e}")))
    }
}

impl PluginToolsHost {
    async fn handle_market(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required field 'action'".to_string())?;
        match action {
            "list_indexes" => Ok(json!({ "indexes": self.manager.list_indexes() })),
            "search" => {
                let q = MarketSearchQuery {
                    query: args
                        .get("query")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    category: args
                        .get("category")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    kind: args.get("kind").and_then(Value::as_str).map(str::to_string),
                    sort: args.get("sort").and_then(Value::as_str).map(str::to_string),
                    page: args.get("page").and_then(Value::as_u64).unwrap_or(1) as usize,
                    page_size: args.get("page_size").and_then(Value::as_u64).unwrap_or(20) as usize,
                    ..Default::default()
                };
                let resp = self.manager.search_market(&q).await;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "versions" => {
                let pid = required_str(args, "plugin_id")?;
                let versions = self.manager.market_versions(pid).await?;
                Ok(json!({ "plugin_id": pid, "versions": versions }))
            }
            "detail" => {
                let target = args
                    .get("spec")
                    .or_else(|| args.get("plugin_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing 'plugin_id' or 'spec'".to_string())?;
                let detail = self.manager.inspect_spec(target).await?;
                serde_json::to_value(detail).map_err(|e| e.to_string())
            }
            other => Err(format!("unsupported plugin_market action '{other}'")),
        }
    }

    async fn handle_manager(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required field 'action'".to_string())?;
        match action {
            "list" => {
                let plugins = self.manager.list_plugins().await;
                Ok(json!({ "plugins": plugins }))
            }
            "inspect" => {
                let target = args
                    .get("spec")
                    .or_else(|| args.get("plugin_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing 'plugin_id' or 'spec'".to_string())?;
                let detail = self.manager.inspect_spec(target).await?;
                serde_json::to_value(detail).map_err(|e| e.to_string())
            }
            "enable" => {
                let pid = required_str(args, "plugin_id")?;
                let res = self.manager.toggle_plugin(pid, true, false).await?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            }
            "disable" => {
                let pid = required_str(args, "plugin_id")?;
                let cascade = args
                    .get("cascade")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let res = self.manager.toggle_plugin(pid, false, cascade).await?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            }
            "install" => {
                let spec = args
                    .get("spec")
                    .or_else(|| args.get("plugin_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing 'spec' or 'plugin_id'".to_string())?;
                let task = self.manager.enqueue_install(PluginInstallRequest {
                    spec: spec.to_string(),
                    allow_incompatible: args
                        .get("allow_incompatible")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    accept_risk: args
                        .get("accept_risk")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    risk_reason: args
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })?;
                let final_snap = if args.get("wait").and_then(Value::as_bool).unwrap_or(true) {
                    self.manager
                        .tasks()
                        .wait_for(&task.id, 10_000)
                        .await
                        .unwrap_or(task)
                } else {
                    task
                };
                serde_json::to_value(final_snap).map_err(|e| e.to_string())
            }
            "update" => {
                let pid = required_str(args, "plugin_id")?;
                let task = self.manager.enqueue_update(pid)?;
                let final_snap = if args.get("wait").and_then(Value::as_bool).unwrap_or(true) {
                    self.manager
                        .tasks()
                        .wait_for(&task.id, 10_000)
                        .await
                        .unwrap_or(task)
                } else {
                    task
                };
                serde_json::to_value(final_snap).map_err(|e| e.to_string())
            }
            "uninstall" => {
                let pid = required_str(args, "plugin_id")?;
                let task = self.manager.enqueue_uninstall(pid)?;
                let final_snap = if args.get("wait").and_then(Value::as_bool).unwrap_or(true) {
                    self.manager
                        .tasks()
                        .wait_for(&task.id, 10_000)
                        .await
                        .unwrap_or(task)
                } else {
                    task
                };
                serde_json::to_value(final_snap).map_err(|e| e.to_string())
            }
            "task_status" => {
                if let Some(tid) = args.get("task_id").and_then(Value::as_str) {
                    let task = self
                        .manager
                        .tasks()
                        .get(tid)
                        .ok_or_else(|| format!("unknown task '{tid}'"))?;
                    serde_json::to_value(task).map_err(|e| e.to_string())
                } else {
                    Ok(json!({ "tasks": self.manager.tasks().list() }))
                }
            }
            "list_exemptions" => Ok(json!({ "exemptions": self.manager.list_exemptions() })),
            "allow_version" => {
                let pid = required_str(args, "plugin_id")?;
                let ver = required_str(args, "version")?;
                let accept_risk = args
                    .get("accept_risk")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let reason = args
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("operator accepted compatibility risk");
                let ex = self.manager.set_exemption(pid, ver, accept_risk, reason)?;
                serde_json::to_value(ex).map_err(|e| e.to_string())
            }
            "revoke_version" => {
                let pid = required_str(args, "plugin_id")?;
                let revoked = self.manager.revoke_exemption(pid)?;
                Ok(json!({ "plugin_id": pid, "revoked": revoked }))
            }
            other => Err(format!("unsupported plugin_manager action '{other}'")),
        }
    }

    async fn handle_inspect(&self, args: &Value) -> Result<Value, String> {
        let scope = args
            .get("scope")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required field 'scope'".to_string())?;
        let kernel = self.manager.kernel();
        let rt = self.manager.runtime();
        match scope {
            "services" => {
                let active = rt.active_capabilities();
                Ok(json!({
                    "scope": "services",
                    "active_capabilities": active,
                    "handled_event_topics": kernel.events().handled_topics(),
                    "registered_routes": kernel.routes().list(),
                    "dependency_edges": rt.dependency_edges(),
                }))
            }
            "plugins" => Ok(json!({
                "scope": "plugins",
                "fibers": rt.list_fibers(),
                "dependency_edges": rt.dependency_edges(),
                "plugins": self.manager.list_plugins().await,
            })),
            "configs" => {
                let schemas = rt.settings().schemas();
                let namespaces: Vec<Value> = schemas
                    .into_iter()
                    .map(|s| {
                        let rev = rt.settings().revision(&s.namespace).unwrap_or(1);
                        let val = rt
                            .settings()
                            .get_redacted(&s.namespace)
                            .unwrap_or_else(|| json!({}));
                        json!({
                            "namespace": s.namespace,
                            "title": s.title,
                            "revision": rev,
                            "value": val,
                        })
                    })
                    .collect();
                Ok(json!({
                    "scope": "configs",
                    "namespaces": namespaces,
                }))
            }
            "runtime" => Ok(json!({
                "scope": "runtime",
                "profile": self.manager.profile_name(),
                "host_api_version": crate::manifest::AGISTACK_PLUGIN_API_VERSION,
                "active_plugins": kernel.active_manifests().into_iter().map(|m| m.id).collect::<Vec<_>>(),
                "routes_count": kernel.routes().list().len(),
                "event_catalog_count": kernel.events().catalog().len(),
                "pending_restarts": self.manager.pending_restarts(),
            })),
            "tools" => {
                let catalog = kernel
                    .events()
                    .run_intercept(
                        agistack_runtime::EventEnvelope::new(
                            "tools.catalog",
                            "agistack.plugin-tools",
                            &agistack_runtime::PrincipalContext::system(),
                            json!({ "tools": [] }),
                        ),
                        Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
                    )
                    .await
                    .unwrap_or_else(|_| json!({ "tools": [] }));
                let tools = catalog
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                Ok(json!({
                    "scope": "tools",
                    "count": tools.len(),
                    "tools": tools,
                }))
            }
            "diagnostics" => {
                serde_json::to_value(self.manager.diagnostics().await).map_err(|e| e.to_string())
            }
            other => Err(format!("unsupported runtime_inspect scope '{other}'")),
        }
    }
}

/// Zero-privilege plugin packaging `plugin_market`, `plugin_manager`, and `runtime_inspect`
/// strictly over `HostEventBus` (`tools.catalog` + `tools.invoke.*`).
pub struct PluginToolsPlugin {
    manager: Arc<PluginManager>,
}

impl PluginToolsPlugin {
    pub fn new(manager: Arc<PluginManager>) -> Self {
        Self { manager }
    }

    pub fn build_manifest() -> agistack_runtime::PluginManifestV2 {
        let mut m = agistack_runtime::PluginManifestV2::new(
            "agistack.plugin-tools",
            "Agent Plugin & Runtime Tools",
            env!("CARGO_PKG_VERSION"),
            agistack_runtime::PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Exposes plugin_market, plugin_manager, and runtime_inspect tools to agents via Host Event Bus."
                .into();
        m.category = "platform".into();
        m.provides = vec![
            format!("tool:{PLUGIN_MARKET_TOOL}"),
            format!("tool:{PLUGIN_MANAGER_TOOL}"),
            format!("tool:{RUNTIME_INSPECT_TOOL}"),
        ];
        m.permissions.required = vec![
            "event:intercept:tools.catalog".into(),
            format!("event:handle:tools.invoke.{PLUGIN_MARKET_TOOL}"),
            format!("event:handle:tools.invoke.{PLUGIN_MANAGER_TOOL}"),
            format!("event:handle:tools.invoke.{RUNTIME_INSPECT_TOOL}"),
        ];
        m.events
            .intercepts
            .push(agistack_runtime::EventInterceptSpec {
                topic: "tools.catalog".into(),
                priority: 40,
                description: "Advertise plugin management and inspection tools".into(),
            });
        for name in [
            PLUGIN_MARKET_TOOL,
            PLUGIN_MANAGER_TOOL,
            RUNTIME_INSPECT_TOOL,
        ] {
            m.events.handles.push(agistack_runtime::EventHandleSpec {
                topic: format!("tools.invoke.{name}"),
                description: format!("Invoke {name}"),
                input_schema: None,
                output_schema: None,
            });
        }
        m
    }
}

#[async_trait]
impl agistack_runtime::ZeroPrivilegePlugin for PluginToolsPlugin {
    fn manifest(&self) -> agistack_runtime::PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(
        &self,
        host: &agistack_runtime::ScopedHostApi,
    ) -> agistack_runtime::RuntimeResult<()> {
        let tool_host = Arc::new(PluginToolsHost::new(Arc::clone(&self.manager)));
        let defs: Vec<Value> = [
            PLUGIN_MARKET_TOOL,
            PLUGIN_MANAGER_TOOL,
            RUNTIME_INSPECT_TOOL,
        ]
        .into_iter()
        .filter_map(|name| tool_host.tool_definition(name))
        .map(|def| {
            json!({
                "plugin_id": "agistack.plugin-tools",
                "name": def.name,
                "description": def.description,
                "input_schema": def.input_schema,
                "read_only": def.name != PLUGIN_MANAGER_TOOL,
                "mutating": def.name == PLUGIN_MANAGER_TOOL,
                "elevated": def.name == PLUGIN_MANAGER_TOOL,
            })
        })
        .collect();

        host.events_intercept(
            "tools.catalog",
            40,
            Arc::new(move |mut env, next| {
                let extra = defs.clone();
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

        for name in [
            PLUGIN_MARKET_TOOL,
            PLUGIN_MANAGER_TOOL,
            RUNTIME_INSPECT_TOOL,
        ] {
            let th = Arc::clone(&tool_host);
            let tool_name = name.to_string();
            host.events_handle(
                format!("tools.invoke.{name}"),
                Arc::new(move |env| {
                    let th_inner = Arc::clone(&th);
                    let tname = tool_name.clone();
                    Box::pin(async move {
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                        let output = th_inner
                            .call(&tname, &raw)
                            .await
                            .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": output }))
                    })
                }),
            )?;
        }
        Ok(())
    }
}

pub struct PluginToolsFactory {
    manager: Arc<PluginManager>,
}

impl PluginToolsFactory {
    pub fn new(manager: Arc<PluginManager>) -> Self {
        Self { manager }
    }
}

impl crate::fiber_bridge::PluginFactory for PluginToolsFactory {
    fn manifest(&self) -> agistack_runtime::PluginManifestV2 {
        PluginToolsPlugin::build_manifest()
    }

    fn build(&self) -> Arc<dyn agistack_runtime::ZeroPrivilegePlugin> {
        Arc::new(PluginToolsPlugin::new(Arc::clone(&self.manager)))
    }
}

fn required_str<'a>(args: &'a Value, field: &str) -> Result<&'a str, String> {
    args.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("missing required string field '{field}'"))
}
