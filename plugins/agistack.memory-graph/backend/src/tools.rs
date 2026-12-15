//! ToolHost and multi-tenant project authorization helpers extracted from
//! `memory_observability.rs` so both modules stay compact and focused.

use std::sync::Arc;

use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{
    CoreError, CoreResult, EmbeddingPort, GraphStore, MemoryRepository, ToolHost, VectorIndexPort,
};
use agistack_core::tool_definition::ToolDefinition;
use agistack_plugin_sdk::native::{PluginHttpResponse, PrincipalContext};
use agistack_tools_builtin::memory_tools;
use async_trait::async_trait;
use serde_json::json;

use agistack_agent_runtime_contracts::normalize_tenant_id;

pub(super) fn is_project_authorized(principal: &PrincipalContext, project_id: &str) -> bool {
    if principal.is_platform_superadmin() {
        return true;
    }
    let caller_tenant = normalize_tenant_id(&principal.tenant_id);
    let target = project_id.trim();
    target == caller_tenant || target.starts_with(&format!("{caller_tenant}:"))
}

pub(super) fn resolve_authorized_project_id(
    principal: &PrincipalContext,
    requested: Option<&str>,
) -> Result<String, PluginHttpResponse> {
    let caller_tenant = normalize_tenant_id(&principal.tenant_id);
    let requested_clean = requested.map(str::trim).filter(|s| !s.is_empty());
    if principal.is_platform_superadmin() {
        return Ok(requested_clean.unwrap_or("default").to_string());
    }
    let Some(target) = requested_clean else {
        return Ok(caller_tenant);
    };
    if is_project_authorized(principal, target) {
        Ok(target.to_string())
    } else {
        Err(PluginHttpResponse::error(
            403,
            format!("cross-tenant access denied for project_id '{target}'"),
        ))
    }
}

/// Derive the owning `tenant_id` for a memory/vector operation from caller identity + project_id.
///
/// - Regular tenant principals ALWAYS map to their own `principal.tenant_id`.
/// - Platform superadmins map `"tenant_x"` or `"tenant_x:proj"` to `"tenant_x"`.
pub(super) fn resolve_memory_tenant_id(principal: &PrincipalContext, project_id: &str) -> String {
    if !principal.is_platform_superadmin() {
        return normalize_tenant_id(&principal.tenant_id);
    }
    let trimmed = project_id.trim();
    let prefix = trimmed.split(':').next().unwrap_or(trimmed);
    normalize_tenant_id(prefix)
}

/// Local [`ToolHost`] exposing `memory_save`, `memory_search`, `graph_query`, `graph_upsert`
/// strictly owned by `agistack.memory-graph`.
pub(super) struct MemoryGraphToolHost {
    pub project_id: String,
    pub memories: Arc<dyn MemoryRepository>,
    pub graph: Arc<dyn GraphStore>,
    pub vectors: Option<Arc<dyn VectorIndexPort>>,
    pub embedder: Option<Arc<dyn EmbeddingPort>>,
}

#[async_trait]
impl ToolHost for MemoryGraphToolHost {
    fn list_tools(&self) -> Vec<String> {
        vec![
            "memory_save".into(),
            "memory_search".into(),
            "graph_query".into(),
            "graph_upsert".into(),
        ]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            "memory_save" => Some(ToolDefinition::new(
                "memory_save",
                "Save a durable semantic memory into the current project.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title", "content"],
                    "properties": {
                        "title": { "type": "string", "minLength": 1 },
                        "content": { "type": "string", "minLength": 1 },
                        "tags": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            "memory_search" => Some(ToolDefinition::new(
                "memory_search",
                "Search semantic memories in the current project.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string", "minLength": 1 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 }
                    }
                }),
            )),
            "graph_query" => Some(ToolDefinition::new(
                "graph_query",
                "Search entities and traverse connected subgraphs in the project knowledge graph.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string", "minLength": 1 },
                        "depth": { "type": "integer", "minimum": 0, "maximum": 3, "default": 1 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 10 }
                    }
                }),
            )),
            "graph_upsert" => Some(ToolDefinition::new(
                "graph_upsert",
                "Upsert a directed entity relationship into the project knowledge graph.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source", "relation", "target"],
                    "properties": {
                        "source": { "type": "string", "minLength": 1 },
                        "relation": { "type": "string", "minLength": 1 },
                        "target": { "type": "string", "minLength": 1 },
                        "source_type": { "type": "string" },
                        "target_type": { "type": "string" },
                        "fact": { "type": "string" }
                    }
                }),
            )),
            _ => None,
        }
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        match name {
            "memory_search" | "graph_query" => ToolRiskMetadata::read_only(),
            "memory_save" | "graph_upsert" => ToolRiskMetadata::workspace_write(),
            _ => ToolRiskMetadata::fail_closed(),
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            "memory_save" => {
                memory_tools::tool_memory_save(
                    &self.project_id,
                    &self.memories,
                    self.vectors.as_ref(),
                    self.embedder.as_ref(),
                    input_json,
                )
                .await
            }
            "memory_search" => {
                memory_tools::tool_memory_search(
                    &self.project_id,
                    &self.memories,
                    self.vectors.as_ref(),
                    self.embedder.as_ref(),
                    input_json,
                )
                .await
            }
            "graph_query" => {
                memory_tools::tool_graph_query(&self.project_id, &self.graph, input_json).await
            }
            "graph_upsert" => {
                memory_tools::tool_graph_upsert(&self.project_id, &self.graph, input_json).await
            }
            _ => Err(CoreError::Tool(format!(
                "unknown memory/graph tool: {tool}"
            ))),
        }
    }
}
