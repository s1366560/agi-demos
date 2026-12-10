//! Optional zero-privilege external capability plugins (zero idle RSS when disabled):
//! - `agistack.lsp`: on-demand stdio Language Server host with auto-detection.
//! - `agistack.browser`: optional WebSocket Browser Automation adapter.
//! - `agistack.cua`: optional Desktop Computer-Use Automation adapter.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_adapters_browser::{BridgeWsClient, BrowserToolHost};
use agistack_adapters_cua::{CuaClient, CuaToolHost};
use agistack_core::ports::ToolHost;
use agistack_harness::detect_workspace_lsps;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_TOOLS_CATALOG, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_lsp::{LspHost, LspServerConfig};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, EventHandleSpec, EventInterceptSpec, EventSubscribeSpec, PluginHttpResponse,
    PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, RouteAuthMode, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

pub const LSP_PLUGIN_ID: &str = "agistack.lsp";
pub const BROWSER_PLUGIN_ID: &str = "agistack.browser";
pub const CUA_PLUGIN_ID: &str = "agistack.cua";

#[derive(Default)]
struct LspState {
    host: Option<Arc<dyn ToolHost>>,
    language: Option<String>,
    command: Option<String>,
    workspace: PathBuf,
}

pub struct LspPlugin {
    state: Arc<RwLock<LspState>>,
}

impl LspPlugin {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            state: Arc::new(RwLock::new(LspState {
                host: None,
                language: None,
                command: None,
                workspace: workspace_root,
            })),
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            LSP_PLUGIN_ID,
            "LSP Code Intelligence",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "On-demand stdio Language Server host (goToDefinition, findReferences, goToImplementation, hover)."
                .into();
        m.category = "developer-tools".into();
        m.provides = vec!["capability:lsp".into(), "tool:lsp".into()];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:handle:{}", tool_invoke_topic("lsp")),
            format!("event:subscribe:{TOPIC_WORKSPACE_SWITCHED}"),
            "route:register:/status".into(),
        ];
        m.events.intercepts = vec![EventInterceptSpec {
            topic: TOPIC_TOOLS_CATALOG.into(),
            priority: 35,
            description: "Advertise lsp tool when language server is active".into(),
        }];
        m.events.handles = vec![EventHandleSpec {
            topic: tool_invoke_topic("lsp"),
            description: "Execute 4-operation LSP code intelligence query".into(),
            input_schema: None,
            output_schema: None,
        }];
        m.events.subscribes = vec![EventSubscribeSpec {
            topic: TOPIC_WORKSPACE_SWITCHED.into(),
            description: "Re-detect workspace LSP server on workspace switch".into(),
        }];
        m.routes = vec![PluginRouteSpec {
            method: "GET".into(),
            path: "/status".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Inspect active LSP server and detected languages".into(),
            request_schema: None,
            response_schema: None,
        }];
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "auto_detect": { "type": "boolean", "title": "Auto-detect Workspace LSP" },
                "command": { "type": "string", "title": "Explicit LSP Command (Optional)" },
                "language": { "type": "string", "title": "Language ID (Optional)" }
            }
        }));
        m.settings.defaults = json!({ "auto_detect": true, "command": "", "language": "" });
        m
    }

    fn reconcile(state: &Arc<RwLock<LspState>>, workspace: &Path, settings: &Value) {
        let auto_detect = settings
            .get("auto_detect")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let cmd_override = settings
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                std::env::var("AGISTACK_LSP_COMMAND")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        let chosen: Option<(String, String, Vec<String>)> = if let Some(cmd) = cmd_override {
            let lang = settings
                .get("language")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| std::env::var("AGISTACK_LSP_LANGUAGE").ok())
                .unwrap_or_else(|| "rust".into());
            let args = std::env::var("AGISTACK_LSP_ARGS")
                .ok()
                .map(|r| r.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default();
            Some((lang, cmd, args))
        } else if auto_detect {
            detect_workspace_lsps(workspace)
                .into_iter()
                .find(|s| s.available_in_path)
                .map(|s| (s.language_id, s.command, s.args))
        } else {
            None
        };

        let mut next_host: Option<Arc<dyn ToolHost>> = None;
        let mut next_lang = None;
        let mut next_cmd = None;
        if let Some((lang, cmd, args)) = chosen {
            if let Ok(h) = LspHost::new(LspServerConfig {
                language_id: lang.clone(),
                command: cmd.clone(),
                args,
                workspace_root: workspace.to_path_buf(),
                request_timeout_ms: 15_000,
            }) {
                next_host = Some(Arc::new(h));
                next_lang = Some(lang);
                next_cmd = Some(cmd);
            }
        }
        if let Ok(mut g) = state.write() {
            g.workspace = workspace.to_path_buf();
            g.host = next_host;
            g.language = next_lang;
            g.command = next_cmd;
        }
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for LspPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let ws = self
            .state
            .read()
            .map(|g| g.workspace.clone())
            .unwrap_or_else(|_| PathBuf::from("."));
        Self::reconcile(&self.state, &ws, &host.settings_get());

        {
            let st = Arc::clone(&self.state);
            host.on_settings_change(move |val| {
                let ws_now = st
                    .read()
                    .map(|g| g.workspace.clone())
                    .unwrap_or_else(|_| PathBuf::from("."));
                Self::reconcile(&st, &ws_now, val);
            });
        }
        {
            let st = Arc::clone(&self.state);
            let h = host.clone();
            host.events_subscribe(
                TOPIC_WORKSPACE_SWITCHED,
                "*",
                Arc::new(move |env| {
                    let s = Arc::clone(&st);
                    let settings = h.settings_get();
                    Box::pin(async move {
                        if let Some(root) = env.payload.get("root").and_then(Value::as_str) {
                            Self::reconcile(&s, Path::new(root), &settings);
                        }
                    })
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            host.events_intercept(
                TOPIC_TOOLS_CATALOG,
                35,
                Arc::new(move |mut env, next| {
                    let s = Arc::clone(&st);
                    Box::pin(async move {
                        let maybe_host = s.read().ok().and_then(|g| g.host.clone());
                        if let Some(th) = maybe_host {
                            if let Some(def) = th.tool_definition("lsp") {
                                let mut arr = env
                                    .payload
                                    .get("tools")
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default();
                                arr.push(json!({
                                    "plugin_id": LSP_PLUGIN_ID,
                                    "name": def.name,
                                    "description": def.description,
                                    "input_schema": def.input_schema,
                                    "read_only": true,
                                    "mutating": false,
                                    "elevated": false,
                                }));
                                env.payload["tools"] = Value::Array(arr);
                            }
                        }
                        next(env).await
                    })
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            host.events_handle(
                tool_invoke_topic("lsp"),
                Arc::new(move |env| {
                    let s = Arc::clone(&st);
                    Box::pin(async move {
                        let th =
                            s.read().ok().and_then(|g| g.host.clone()).ok_or_else(|| {
                                RuntimeError::Other("no active LSP server".into())
                            })?;
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let out = th
                            .call("lsp", &raw)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            host.routes_register(
                "GET",
                "/status",
                route_handler(move |_| {
                    let s = Arc::clone(&st);
                    async move {
                        let (active, language, command, ws) = s
                            .read()
                            .map(|g| {
                                (
                                    g.host.is_some(),
                                    g.language.clone(),
                                    g.command.clone(),
                                    g.workspace.clone(),
                                )
                            })
                            .unwrap_or((false, None, None, PathBuf::from(".")));
                        let detected: Vec<String> = detect_workspace_lsps(&ws)
                            .into_iter()
                            .map(|d| {
                                if d.available_in_path {
                                    format!("{} ({})", d.language_id, d.command)
                                } else {
                                    format!("{} ({} missing)", d.language_id, d.command)
                                }
                            })
                            .collect();
                        PluginHttpResponse::ok_json(&json!({
                            "active": active,
                            "language": language,
                            "command": command,
                            "detected_languages": detected,
                        }))
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub struct LspFactory {
    workspace_root: PathBuf,
}

impl LspFactory {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self { workspace_root }
    }
}

impl PluginFactory for LspFactory {
    fn manifest(&self) -> PluginManifestV2 {
        LspPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(LspPlugin::new(self.workspace_root.clone()))
    }
}

// ---------------------------------------------------------------------------
// 4. agistack.browser (Optional, default OFF)
// ---------------------------------------------------------------------------

pub struct BrowserAdapterPlugin;

impl BrowserAdapterPlugin {
    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            BROWSER_PLUGIN_ID,
            "Browser Bridge Automation",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Optional WebSocket Browser Bridge automation tools (zero idle RSS when disabled)."
                .into();
        m.category = "automation".into();
        m.provides = vec!["capability:browser".into()];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            "event:handle:tools.invoke.*".into(),
            "route:register:/status".into(),
        ];
        m.routes = vec![PluginRouteSpec {
            method: "GET".into(),
            path: "/status".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Inspect browser bridge connection status".into(),
            request_schema: None,
            response_schema: None,
        }];
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "bridge_url": { "type": "string", "title": "Browser Bridge WebSocket URL" }
            }
        }));
        m.settings.defaults = json!({
            "bridge_url": "ws://127.0.0.1:9229/api/v1/browser-bridge/ws"
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for BrowserAdapterPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let settings = host.settings_get();
        let url = settings
            .get("bridge_url")
            .and_then(Value::as_str)
            .unwrap_or("ws://127.0.0.1:9229/api/v1/browser-bridge/ws")
            .to_string();
        let token = std::env::var("AGISTACK_BROWSER_BRIDGE_TOKEN").unwrap_or_default();
        let connected = match BridgeWsClient::connect(&url, &token).await {
            Ok(client) => {
                let th: Arc<dyn ToolHost> = Arc::new(BrowserToolHost::new(client));
                agistack_harness::event_bridge::register_tool_host_on_event_bus(
                    host,
                    th,
                    &[],
                    &["browser"],
                    &["browser"],
                )?;
                true
            }
            Err(err) => {
                tracing::warn!(url = %url, error = %err, "browser bridge unavailable on activation");
                false
            }
        };
        host.routes_register(
            "GET",
            "/status",
            route_handler(move |_| {
                let u = url.clone();
                async move {
                    PluginHttpResponse::ok_json(&json!({
                        "connected": connected,
                        "bridge_url": u,
                    }))
                }
            }),
        )?;
        Ok(())
    }
}

pub struct BrowserAdapterFactory;

impl PluginFactory for BrowserAdapterFactory {
    fn manifest(&self) -> PluginManifestV2 {
        BrowserAdapterPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(BrowserAdapterPlugin)
    }
}

// ---------------------------------------------------------------------------
// 5. agistack.cua (Optional, default OFF)
// ---------------------------------------------------------------------------

pub struct CuaAdapterPlugin;

impl CuaAdapterPlugin {
    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            CUA_PLUGIN_ID,
            "Desktop Computer-Use Automation",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Optional native Computer-Use helper tools (zero idle RSS when disabled).".into();
        m.category = "automation".into();
        m.provides = vec!["capability:cua".into()];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            "event:handle:tools.invoke.*".into(),
            "route:register:/status".into(),
        ];
        m.routes = vec![PluginRouteSpec {
            method: "GET".into(),
            path: "/status".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Inspect desktop CUA helper status".into(),
            request_schema: None,
            response_schema: None,
        }];
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "helper_bin": { "type": "string", "title": "CUA Helper Binary Path (Optional)" }
            }
        }));
        m.settings.defaults = json!({ "helper_bin": "" });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for CuaAdapterPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let helper = host
            .settings_get()
            .get("helper_bin")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let mut builder = CuaClient::builder();
        if !helper.is_empty() {
            builder = builder.helper_path(PathBuf::from(&helper));
        }
        let client = Arc::new(builder.build());
        let th: Arc<dyn ToolHost> = Arc::new(CuaToolHost::new(client));
        agistack_harness::event_bridge::register_tool_host_on_event_bus(
            host,
            th,
            &[],
            &["cua"],
            &["cua"],
        )?;
        host.routes_register(
            "GET",
            "/status",
            route_handler(move |_| {
                let h_bin = helper.clone();
                async move {
                    PluginHttpResponse::ok_json(&json!({
                        "mounted": true,
                        "helper_bin": if h_bin.is_empty() { "default" } else { h_bin.as_str() },
                    }))
                }
            }),
        )?;
        Ok(())
    }
}

pub struct CuaAdapterFactory;

impl PluginFactory for CuaAdapterFactory {
    fn manifest(&self) -> PluginManifestV2 {
        CuaAdapterPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(CuaAdapterPlugin)
    }
}
