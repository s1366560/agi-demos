//! Shared Axum application state backed by `HarnessRuntime`, `Context`, and storage ports.

use std::sync::Arc;

use agistack_core::ports::{GraphStore, MemoryRepository};
use agistack_harness::HarnessRuntime;
use agistack_mcp::McpManager;
use agistack_runtime::Context;

#[derive(Clone)]
pub struct ApiState {
    pub profile: String,
    pub runtime: Context,
    pub harness: Arc<HarnessRuntime>,
    pub memories: Option<Arc<dyn MemoryRepository>>,
    pub graph: Option<Arc<dyn GraphStore>>,
    pub mcp: Option<Arc<McpManager>>,
    /// Required bearer/IPC token for desktop mode (`--profile desktop`),
    /// or HMAC signing secret for cloud multi-tenant JWT sessions.
    pub ipc_secret: Option<String>,
    pub jwt_secret: Vec<u8>,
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
            ipc_secret: None,
            jwt_secret: b"agistack-dev-signing-secret-change-me".to_vec(),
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

    pub fn with_ipc_secret(mut self, secret: impl Into<String>) -> Self {
        self.ipc_secret = Some(secret.into());
        self
    }

    pub fn with_jwt_secret(mut self, secret: Vec<u8>) -> Self {
        self.jwt_secret = secret;
        self
    }

    /// Check desktop one-shot IPC secret (if configured) on incoming requests.
    pub fn authorize_ipc(
        &self,
        auth_header: Option<&str>,
        ipc_header: Option<&str>,
        query_token: Option<&str>,
    ) -> bool {
        let Some(expected) = &self.ipc_secret else {
            return true;
        };
        let bearer = auth_header
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim);
        bearer == Some(expected.as_str())
            || ipc_header.map(str::trim) == Some(expected.as_str())
            || query_token.map(str::trim) == Some(expected.as_str())
    }
}
