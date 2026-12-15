//! Workspace language server plugin.
use agistack_dev_workspace_contracts::WorkspaceAccess;
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::detect::detect_workspace_lsps;
use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG};
use agistack_core::ports::ToolHost;
use agistack_lsp::{LspHost, LspServerConfig};
use async_trait::async_trait;
use serde_json::{json, Value};

pub const LSP_PLUGIN_ID: &str = "agistack.lsp";

#[derive(Default)]
struct LspState {
    host: Option<Arc<dyn ToolHost>>,
    language: Option<String>,
    command: Option<String>,
    workspace: PathBuf,
}

pub struct LspPlugin {
    access: Arc<dyn WorkspaceAccess>,
    state: Arc<RwLock<LspState>>,
}

impl LspPlugin {
    pub fn new(workspace_root: PathBuf, access: Arc<dyn WorkspaceAccess>) -> Self {
        Self {
            access,
            state: Arc::new(RwLock::new(LspState {
                host: None,
                language: None,
                command: None,
                workspace: workspace_root,
            })),
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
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
                if !ws_now.as_os_str().is_empty() {
                    Self::reconcile(&st, &ws_now, val);
                }
            });
        }
        let state = self.state.clone();
        let settings = host.clone();
        self.access
            .subscribe_with_optional_reload(
                host,
                Arc::new(move |roots, _| {
                    if let Some(root) = roots.first() {
                        Self::reconcile(&state, root, &settings.settings_get());
                    } else if let Ok(mut st) = state.write() {
                        *st = LspState::default();
                    }
                }),
            )
            .await?;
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
                        let th = s
                            .read()
                            .ok()
                            .and_then(|g| {
                                if env.payload["workspace_root"]
                                    .as_str()
                                    .is_some_and(|root| Path::new(root) != g.workspace)
                                {
                                    None
                                } else {
                                    g.host.clone()
                                }
                            })
                            .ok_or_else(|| RuntimeError::Other("no active LSP server".into()))?;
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
    access: Arc<dyn WorkspaceAccess>,
    workspace_root: PathBuf,
}

impl LspFactory {
    pub fn new(workspace_root: PathBuf, access: Arc<dyn WorkspaceAccess>) -> Self {
        Self {
            workspace_root,
            access,
        }
    }
}

impl PluginFactory for LspFactory {
    fn manifest(&self) -> PluginManifestV2 {
        LspPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(LspPlugin::new(
            self.workspace_root.clone(),
            self.access.clone(),
        ))
    }
}
