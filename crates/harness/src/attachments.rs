//! Local content-addressed attachment port (zero S3/MinIO), authoritative
//! `LocalImageOffloadAuthority` for Stage-1/Stage-2 compaction, and
//! `SessionQueryTools` (`session_search` over FTS5).

use std::sync::Arc;

use agistack_core::agent::image_offload::ImageOffloadAuthority;
use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const SESSION_SEARCH_TOOL: &str = "session_search";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub id: String,
    pub session_id: String,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: u64,
    pub sha256: String,
    pub created_at_ms: i64,
}

/// Host port backed by strictly local content-addressed storage (`data_dir/blobs/` + SQLite).
pub trait AttachmentStorePort: Send + Sync {
    fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> CoreResult<AttachmentMeta>;

    fn get_meta(&self, id: &str) -> CoreResult<Option<AttachmentMeta>>;

    fn read_bytes(&self, id: &str) -> CoreResult<Option<(AttachmentMeta, Vec<u8>)>>;

    fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<AttachmentMeta>>;

    fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool>;
}

/// Real `ImageOffloadAuthority` validating local content-addressed blobs before
/// `CompactionSeam` offloads historical image blocks from model context.
pub struct LocalImageOffloadAuthority {
    store: Arc<dyn AttachmentStorePort>,
}

impl LocalImageOffloadAuthority {
    pub fn new(store: Arc<dyn AttachmentStorePort>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl ImageOffloadAuthority for LocalImageOffloadAuthority {
    async fn permits(
        &self,
        session_id: &str,
        _generation: &str,
        media_id: &str,
    ) -> CoreResult<bool> {
        self.store.exists_for_session(session_id, media_id)
    }
}

/// Exposes `session_search` so agents can query past sessions via SQLite FTS5.
pub struct SessionQueryTools {
    persistence: Arc<dyn SessionPersistencePort>,
    tenant_id: Option<String>,
}

impl SessionQueryTools {
    pub fn new(persistence: Arc<dyn SessionPersistencePort>) -> Self {
        Self {
            persistence,
            tenant_id: None,
        }
    }

    pub fn for_tenant(
        persistence: Arc<dyn SessionPersistencePort>,
        tenant_id: impl Into<String>,
    ) -> Self {
        let raw = tenant_id.into();
        let normalized = if raw.trim().is_empty() {
            "default".to_string()
        } else {
            raw.trim().to_string()
        };
        Self {
            persistence,
            tenant_id: Some(normalized),
        }
    }
}

#[async_trait]
impl ToolHost for SessionQueryTools {
    fn list_tools(&self) -> Vec<String> {
        vec![SESSION_SEARCH_TOOL.into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == SESSION_SEARCH_TOOL).then(|| {
            ToolDefinition::new(
                SESSION_SEARCH_TOOL,
                "Search across all persisted sessions using full-text search to recall past decisions and fixes.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string", "minLength": 1 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                    }
                }),
            )
        })
    }

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        if name == SESSION_SEARCH_TOOL {
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::read_only()
        } else {
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed()
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if tool != SESSION_SEARCH_TOOL {
            return Err(CoreError::Tool(format!(
                "unknown session query tool: {tool}"
            )));
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            query: String,
            #[serde(default)]
            limit: Option<usize>,
        }
        let args: Args = serde_json::from_str(input_json)
            .map_err(|e| CoreError::Tool(format!("invalid session_search args: {e}")))?;
        let limit = args.limit.unwrap_or(10).clamp(1, 50);
        let hits = if let Some(tid) = &self.tenant_id {
            self.persistence
                .search_sessions_for_tenant(&args.query, tid, limit)
                .await?
        } else {
            self.persistence.search_sessions(&args.query, limit).await?
        };
        let rows: Vec<_> = hits
            .into_iter()
            .map(|(session_id, seq, snippet)| {
                json!({
                    "session_id": session_id,
                    "seq": seq,
                    "snippet": snippet,
                })
            })
            .collect();
        Ok(json!({ "query": args.query, "count": rows.len(), "hits": rows }).to_string())
    }
}
