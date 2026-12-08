//! Shared Axum application state backed by `HarnessRuntime`, `Context`, and storage ports.

use std::sync::{Arc, RwLock};

use agistack_core::ports::{GraphStore, MemoryRepository};
use agistack_harness::{HarnessRuntime, TerminalManager, WorkspaceChangesService, WorktreeService};
use agistack_mcp::McpManager;
use agistack_runtime::Context;
use agistack_vault_auth::{
    verify_api_key_hash, verify_session_token, ApplicationCredentialVault, TenantRole,
};
use async_trait::async_trait;

#[derive(Debug, Clone, Default)]
pub struct HostCapabilitiesSnapshot {
    pub lsp_active: bool,
    pub lsp_language: Option<String>,
    pub lsp_command: Option<String>,
    pub detected_languages: Vec<String>,
    pub docker_available: bool,
    pub sandbox_backend: String,
    pub browser_mounted: bool,
    pub cua_mounted: bool,
    pub vector_index_enabled: bool,
    pub dynamic_providers: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceInfoSnapshot {
    pub current_root: String,
    pub recent_workspaces: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceSwitchOutcome {
    pub current_root: String,
    pub recent_workspaces: Vec<String>,
    pub skills_count: usize,
    pub workflows_count: usize,
    pub rules_count: usize,
    pub lsp_active: bool,
    pub lsp_language: Option<String>,
}

/// Host-level control hook bridging `agistack-api` to runtime capabilities
/// (LSP auto-detect, Docker daemon check, Browser/CUA mount state, multi-workspace switch).
#[async_trait]
pub trait HostControlPort: Send + Sync {
    async fn capabilities(&self) -> HostCapabilitiesSnapshot;
    fn workspace_info(&self) -> WorkspaceInfoSnapshot;
    async fn switch_workspace(&self, path: &str) -> Result<WorkspaceSwitchOutcome, String>;
}

#[derive(Clone)]
pub struct ApiState {
    pub profile: String,
    pub runtime: Context,
    pub harness: Arc<HarnessRuntime>,
    pub memories: Option<Arc<dyn MemoryRepository>>,
    pub graph: Option<Arc<dyn GraphStore>>,
    pub mcp: Option<Arc<McpManager>>,
    pub workspace_changes: Option<WorkspaceChangesService>,
    pub worktrees: Option<WorktreeService>,
    pub terminals: Option<TerminalManager>,
    pub vault: Option<Arc<ApplicationCredentialVault>>,
    pub host_control: Option<Arc<dyn HostControlPort>>,
    /// Required bearer/IPC token for desktop mode (`--profile desktop`).
    pub ipc_secret: Option<String>,
    /// When true in cloud mode, enforces signed HMAC session tokens or `as_sk_` API keys.
    pub require_auth: bool,
    pub jwt_secret: Vec<u8>,
    api_key_hashes: Arc<RwLock<Vec<(String, String, TenantRole)>>>,
}

impl ApiState {
    pub fn new(profile: impl Into<String>, runtime: Context, harness: Arc<HarnessRuntime>) -> Self {
        Self {
            profile: profile.into(),
            runtime,
            harness,
            memories: None,
            graph: None,
            mcp: None,
            workspace_changes: None,
            worktrees: None,
            terminals: None,
            vault: None,
            host_control: None,
            ipc_secret: None,
            require_auth: false,
            jwt_secret: b"agistack-dev-signing-secret-change-me".to_vec(),
            api_key_hashes: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub fn with_memories(mut self, repo: Arc<dyn MemoryRepository>) -> Self {
        self.memories = Some(repo);
        self
    }

    pub fn with_graph(mut self, graph: Arc<dyn GraphStore>) -> Self {
        self.graph = Some(graph);
        self
    }

    pub fn with_mcp(mut self, mcp: Arc<McpManager>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    pub fn with_workspace_changes(mut self, svc: WorkspaceChangesService) -> Self {
        self.workspace_changes = Some(svc);
        self
    }

    pub fn with_worktrees(mut self, svc: WorktreeService) -> Self {
        self.worktrees = Some(svc);
        self
    }

    pub fn with_terminals(mut self, mgr: TerminalManager) -> Self {
        self.terminals = Some(mgr);
        self
    }

    pub fn with_vault(mut self, vault: Arc<ApplicationCredentialVault>) -> Self {
        self.vault = Some(vault);
        self
    }

    pub fn with_host_control(mut self, ctrl: Arc<dyn HostControlPort>) -> Self {
        self.host_control = Some(ctrl);
        self
    }

    pub fn with_ipc_secret(mut self, secret: impl Into<String>) -> Self {
        self.ipc_secret = Some(secret.into());
        self
    }

    pub fn with_require_auth(mut self, enabled: bool) -> Self {
        self.require_auth = enabled;
        self
    }

    pub fn with_jwt_secret(mut self, secret: Vec<u8>) -> Self {
        self.jwt_secret = secret;
        self
    }

    pub fn register_api_key(&self, key_id: String, key_hash: String, role: TenantRole) {
        if let Ok(mut guard) = self.api_key_hashes.write() {
            guard.push((key_id, key_hash, role));
        }
    }

    /// Check desktop one-shot IPC secret (if configured) or Cloud JWT / `as_sk_` API keys.
    pub fn authorize_request(
        &self,
        auth_header: Option<&str>,
        ipc_header: Option<&str>,
        api_key_header: Option<&str>,
        query_token: Option<&str>,
        path: &str,
    ) -> bool {
        if let Some(expected) = &self.ipc_secret {
            let bearer = auth_header
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::trim);
            return bearer == Some(expected.as_str())
                || ipc_header.map(str::trim) == Some(expected.as_str())
                || query_token.map(str::trim) == Some(expected.as_str());
        }

        if !self.require_auth {
            return true;
        }

        // Public bootstrap endpoints exempt from Cloud bearer enforcement.
        if path == "/auth/login" || path == "/profile" || path.ends_with("/auth/login") {
            return true;
        }

        let candidate = auth_header
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .or_else(|| api_key_header.map(str::trim))
            .or_else(|| query_token.map(str::trim));

        let Some(token) = candidate.filter(|t| !t.is_empty()) else {
            return false;
        };

        if token.starts_with("as_sk_") {
            return self
                .api_key_hashes
                .read()
                .map(|g| {
                    g.iter()
                        .any(|(_, hash, _)| verify_api_key_hash(token, hash))
                })
                .unwrap_or(false);
        }

        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        verify_session_token(token, &self.jwt_secret, now_secs).is_ok()
    }
}
