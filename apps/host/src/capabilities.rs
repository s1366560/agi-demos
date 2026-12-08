//! Host runtime capabilities & multi-workspace controller:
//! - Automatic LSP language detection & on-demand `LspHost` mounting
//! - On-demand `BrowserToolHost` (`agistack-adapters-browser`) & `CuaToolHost`
//!   (`agistack-adapters-cua`) mounting (default OFF = zero idle RSS overhead)
//! - Docker daemon probe (`agistack-sandbox-docker`)
//! - Atomic multi-workspace root switching & recent-workspace persistence.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_adapters_browser::{BridgeWsClient, BrowserToolHost};
use agistack_adapters_cua::{CuaClient, CuaToolHost};
use agistack_api::state::{
    HostCapabilitiesSnapshot, HostControlPort, WorkspaceInfoSnapshot, WorkspaceSwitchOutcome,
};
use agistack_core::ports::ToolHost;
use agistack_harness::{
    detect_workspace_lsps, AuditRecordInput, HarnessRuntime, TerminalManager,
    WorkspaceChangesService, WorktreeService,
};
use agistack_lsp::{LspHost, LspServerConfig};
use agistack_sandbox_docker::DockerContainerRuntime;
use agistack_storage_sqlite::SqliteStateStore;
use agistack_tools_builtin::BuiltinToolsHost;
use async_trait::async_trait;
use serde_json::{json, Value};

#[derive(Default)]
struct CapabilityState {
    lsp_auto_detect: bool,
    lsp_language: Option<String>,
    lsp_command: Option<String>,
    browser_mounted: bool,
    cua_mounted: bool,
    recent_workspaces: Vec<String>,
}

pub struct HostCapabilitiesController {
    harness: Arc<HarnessRuntime>,
    builtin_tools: Arc<BuiltinToolsHost>,
    workspace_changes: WorkspaceChangesService,
    worktrees: WorktreeService,
    terminals: TerminalManager,
    state_store: SqliteStateStore,
    vector_index_enabled: bool,
    state: RwLock<CapabilityState>,
}

pub struct HostCapabilitiesInit {
    pub harness: Arc<HarnessRuntime>,
    pub builtin_tools: Arc<BuiltinToolsHost>,
    pub workspace_changes: WorkspaceChangesService,
    pub worktrees: WorktreeService,
    pub terminals: TerminalManager,
    pub state_store: SqliteStateStore,
    pub initial_recent: Vec<String>,
    pub lsp_auto_detect: bool,
    pub vector_index_enabled: bool,
}

impl HostCapabilitiesController {
    pub fn new(init: HostCapabilitiesInit) -> Self {
        let initial_ws = init
            .builtin_tools
            .workspace_root()
            .canonicalize()
            .unwrap_or_else(|_| init.builtin_tools.workspace_root())
            .to_string_lossy()
            .into_owned();
        let mut recent = init.initial_recent;
        recent.retain(|p| p != &initial_ws);
        recent.insert(0, initial_ws);
        recent.truncate(12);

        Self {
            harness: init.harness,
            builtin_tools: init.builtin_tools,
            workspace_changes: init.workspace_changes,
            worktrees: init.worktrees,
            terminals: init.terminals,
            state_store: init.state_store,
            vector_index_enabled: init.vector_index_enabled,
            state: RwLock::new(CapabilityState {
                lsp_auto_detect: init.lsp_auto_detect,
                lsp_language: None,
                lsp_command: None,
                browser_mounted: false,
                cua_mounted: false,
                recent_workspaces: recent,
            }),
        }
    }

    /// Reconcile live `extensions` settings (LSP auto-detect, Browser bridge, CUA helper)
    /// without restarting the host process. Default OFF keeps idle RSS minimal.
    pub async fn apply_extensions(&self, val: &Value) {
        let lsp_auto = val
            .get("lsp_auto_detect")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let browser_enabled = val
            .get("browser_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let browser_url = val
            .get("browser_bridge_url")
            .and_then(Value::as_str)
            .unwrap_or("ws://127.0.0.1:9229/api/v1/browser-bridge/ws")
            .trim()
            .to_string();
        let cua_enabled = val
            .get("cua_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cua_helper = val
            .get("cua_helper_bin")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        if let Ok(mut guard) = self.state.write() {
            guard.lsp_auto_detect = lsp_auto;
        }

        // 1. LSP auto-detection / env override
        self.reconcile_lsp(&self.builtin_tools.workspace_root(), lsp_auto);

        // 2. Optional Browser adapter (on-demand mount)
        if browser_enabled {
            let token = std::env::var("AGISTACK_BROWSER_BRIDGE_TOKEN").unwrap_or_default();
            match BridgeWsClient::connect(&browser_url, &token).await {
                Ok(client) => {
                    let host: Arc<dyn ToolHost> = Arc::new(BrowserToolHost::new(client));
                    self.harness.register_dynamic_tool_provider("browser", host);
                    if let Ok(mut g) = self.state.write() {
                        g.browser_mounted = true;
                    }
                    self.record_capability_audit("browser", "mounted", &browser_url);
                }
                Err(err) => {
                    self.harness.remove_dynamic_tool_provider("browser");
                    if let Ok(mut g) = self.state.write() {
                        g.browser_mounted = false;
                    }
                    tracing::warn!(url = %browser_url, error = %err, "browser bridge unavailable");
                }
            }
        } else {
            self.harness.remove_dynamic_tool_provider("browser");
            if let Ok(mut g) = self.state.write() {
                g.browser_mounted = false;
            }
        }

        // 3. Optional Desktop CUA adapter (on-demand mount)
        if cua_enabled {
            let mut builder = CuaClient::builder();
            if !cua_helper.is_empty() {
                builder = builder.helper_path(PathBuf::from(&cua_helper));
            }
            let client = Arc::new(builder.build());
            let host: Arc<dyn ToolHost> = Arc::new(CuaToolHost::new(client));
            self.harness.register_dynamic_tool_provider("cua", host);
            if let Ok(mut g) = self.state.write() {
                g.cua_mounted = true;
            }
            self.record_capability_audit(
                "cua",
                "mounted",
                if cua_helper.is_empty() {
                    "default cua-helper"
                } else {
                    &cua_helper
                },
            );
        } else {
            self.harness.remove_dynamic_tool_provider("cua");
            if let Ok(mut g) = self.state.write() {
                g.cua_mounted = false;
            }
        }
    }

    pub fn reconcile_lsp(&self, workspace: &Path, auto_detect: bool) -> (bool, Option<String>) {
        // Explicit env override always wins when provided.
        let chosen: Option<(String, String, Vec<String>)> = std::env::var("AGISTACK_LSP_COMMAND")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|cmd| {
                let args = std::env::var("AGISTACK_LSP_ARGS")
                    .ok()
                    .map(|raw| raw.split_whitespace().map(str::to_string).collect())
                    .unwrap_or_default();
                let lang =
                    std::env::var("AGISTACK_LSP_LANGUAGE").unwrap_or_else(|_| "rust".to_string());
                (lang, cmd, args)
            })
            .or_else(|| {
                if !auto_detect {
                    return None;
                }
                detect_workspace_lsps(workspace)
                    .into_iter()
                    .find(|spec| spec.available_in_path)
                    .map(|spec| (spec.language_id, spec.command, spec.args))
            });

        if let Some((lang, cmd, args)) = chosen {
            match LspHost::new(LspServerConfig {
                language_id: lang.clone(),
                command: cmd.clone(),
                args,
                workspace_root: workspace.to_path_buf(),
                request_timeout_ms: 15_000,
            }) {
                Ok(host) => {
                    self.harness
                        .register_dynamic_tool_provider("lsp", Arc::new(host) as Arc<dyn ToolHost>);
                    if let Ok(mut g) = self.state.write() {
                        g.lsp_language = Some(lang.clone());
                        g.lsp_command = Some(cmd.clone());
                    }
                    self.record_capability_audit("lsp", "mounted", &format!("{lang} via {cmd}"));
                    return (true, Some(lang));
                }
                Err(err) => {
                    tracing::warn!(language = %lang, command = %cmd, error = %err, "LSP init skipped");
                }
            }
        }

        self.harness.remove_dynamic_tool_provider("lsp");
        if let Ok(mut g) = self.state.write() {
            g.lsp_language = None;
            g.lsp_command = None;
        }
        (false, None)
    }

    fn record_capability_audit(&self, name: &str, verdict: &str, rationale: &str) {
        self.harness.audit().record(AuditRecordInput {
            kind: "capability".into(),
            session_id: None,
            agent_id: "host-capabilities".into(),
            tool_name: name.to_string(),
            verdict: verdict.to_string(),
            rationale: rationale.to_string(),
            latency_ms: 0,
            payload: json!({ "capability": name, "state": verdict }),
        });
    }
}

#[async_trait]
impl HostControlPort for HostCapabilitiesController {
    async fn capabilities(&self) -> HostCapabilitiesSnapshot {
        let ws = self.builtin_tools.workspace_root();
        let detected_languages: Vec<String> = detect_workspace_lsps(&ws)
            .into_iter()
            .map(|d| {
                if d.available_in_path {
                    format!("{} ({})", d.language_id, d.command)
                } else {
                    format!("{} ({} missing)", d.language_id, d.command)
                }
            })
            .collect();
        let docker_available = DockerContainerRuntime::connect().await.is_ok();
        let (lsp_language, lsp_command, browser_mounted, cua_mounted) = self
            .state
            .read()
            .map(|g| {
                (
                    g.lsp_language.clone(),
                    g.lsp_command.clone(),
                    g.browser_mounted,
                    g.cua_mounted,
                )
            })
            .unwrap_or((None, None, false, false));

        let dynamic_providers = self.harness.list_dynamic_tool_providers();
        HostCapabilitiesSnapshot {
            lsp_active: dynamic_providers.iter().any(|p| p == "lsp"),
            lsp_language,
            lsp_command,
            detected_languages,
            docker_available,
            sandbox_backend: self.builtin_tools.sandbox_backend().as_str().to_string(),
            browser_mounted,
            cua_mounted,
            vector_index_enabled: self.vector_index_enabled,
            dynamic_providers,
        }
    }

    fn workspace_info(&self) -> WorkspaceInfoSnapshot {
        let current_root = self
            .builtin_tools
            .workspace_root()
            .canonicalize()
            .unwrap_or_else(|_| self.builtin_tools.workspace_root())
            .to_string_lossy()
            .into_owned();
        let recent_workspaces = self
            .state
            .read()
            .map(|g| g.recent_workspaces.clone())
            .unwrap_or_else(|_| vec![current_root.clone()]);
        WorkspaceInfoSnapshot {
            current_root,
            recent_workspaces,
        }
    }

    async fn switch_workspace(&self, raw_path: &str) -> Result<WorkspaceSwitchOutcome, String> {
        let candidate = PathBuf::from(raw_path.trim());
        if !candidate.is_dir() {
            return Err(format!("workspace directory does not exist: {raw_path}"));
        }
        let canon = candidate.canonicalize().unwrap_or(candidate);
        let root_str = canon.to_string_lossy().into_owned();

        // Atomically rebind every workspace-scoped subsystem.
        self.builtin_tools.set_workspace_root(&canon);
        self.workspace_changes.set_workspace_root(&canon);
        self.worktrees.set_workspace_root(&canon);
        self.terminals.set_workspace_root(&canon);
        let summary = self.harness.switch_workspace(&canon);

        let lsp_auto = self.state.read().map(|g| g.lsp_auto_detect).unwrap_or(true);
        let (lsp_active, lsp_language) = self.reconcile_lsp(&canon, lsp_auto);

        let recent_workspaces = if let Ok(mut guard) = self.state.write() {
            guard.recent_workspaces.retain(|p| p != &root_str);
            guard.recent_workspaces.insert(0, root_str.clone());
            guard.recent_workspaces.truncate(12);
            guard.recent_workspaces.clone()
        } else {
            vec![root_str.clone()]
        };

        let _ = self.state_store.save_setting(
            "workspaces",
            &json!({ "current_root": root_str, "recent": recent_workspaces }).to_string(),
            chrono::Utc::now().timestamp_millis(),
        );

        Ok(WorkspaceSwitchOutcome {
            current_root: root_str,
            recent_workspaces,
            skills_count: summary.skills_count,
            workflows_count: summary.workflows_count,
            rules_count: summary.rules_count,
            lsp_active,
            lsp_language,
        })
    }
}
