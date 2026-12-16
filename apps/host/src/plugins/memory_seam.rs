//! Thin Host capability seam (`host.memory.op`) exposing tenant-scoped
//! `MemoryRepository`, `GraphStore`, `VectorIndexPort`, and `EmbeddingPort`
//! to the portable `agistack.memory-graph` `wasm_module` plugin.

use std::sync::Arc;

use agistack_agent_runtime_contracts::{normalize_tenant_id, TOPIC_AGENT_CMD_AUTHORIZE};
use agistack_core::model::Memory;
use agistack_core::ports::{EmbeddingPort, GraphStore, MemoryRepository, VectorIndexPort};
use agistack_memory_graph_contracts::CreateMemoryRequest;
use agistack_plugins::PluginManager;
use agistack_runtime::{EventEnvelope, PrincipalContext, RuntimeError};
use agistack_tools_builtin::memory_tools;
use serde_json::{json, Value};

use crate::storage_adapters::{StaticTenantMemoryResolver, TenantMemoryResolver};

pub(crate) const TOPIC_HOST_MEMORY_OP: &str = "host.memory.op";

fn is_project_authorized(principal: &PrincipalContext, project_id: &str) -> bool {
    if principal.is_platform_superadmin() {
        return true;
    }
    let caller_tenant = normalize_tenant_id(&principal.tenant_id);
    let target = project_id.trim();
    target == caller_tenant || target.starts_with(&format!("{caller_tenant}:"))
}

fn resolve_authorized_project_id(
    principal: &PrincipalContext,
    requested: Option<&str>,
) -> Result<String, RuntimeError> {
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
        Err(RuntimeError::PermissionDenied {
            plugin: "agistack.memory-graph".into(),
            capability: "agistack.memory-graph:read".into(),
            reason: format!("cross-tenant access denied for project_id '{target}'"),
        })
    }
}

fn resolve_memory_tenant_id(principal: &PrincipalContext, project_id: &str) -> String {
    if !principal.is_platform_superadmin() {
        return normalize_tenant_id(&principal.tenant_id);
    }
    let trimmed = project_id.trim();
    let prefix = trimmed.split(':').next().unwrap_or(trimmed);
    normalize_tenant_id(prefix)
}

pub(crate) fn register_host_memory_seam(
    manager: &Arc<PluginManager>,
    memories: Arc<dyn MemoryRepository>,
    memory_resolver: Option<Arc<dyn TenantMemoryResolver>>,
    graph: Arc<dyn GraphStore>,
    vectors: Option<Arc<dyn VectorIndexPort>>,
    embedder: Option<Arc<dyn EmbeddingPort>>,
) {
    let resolver: Arc<dyn TenantMemoryResolver> = memory_resolver
        .unwrap_or_else(|| Arc::new(StaticTenantMemoryResolver::new(memories, vectors)));
    let weak = Arc::downgrade(manager);
    let effects = manager.kernel().context().effects();

    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_MEMORY_OP,
        Arc::new(move |env| {
            let res = Arc::clone(&resolver);
            let gr = Arc::clone(&graph);
            let emb = embedder.clone();
            let mgr_weak = weak.clone();
            Box::pin(async move {
                let principal = env.to_principal();
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "tool_call" => {
                        let tool = env
                            .payload
                            .get("tool")
                            .and_then(Value::as_str)
                            .ok_or_else(|| RuntimeError::Other("missing tool name".into()))?;
                        let mut project_id = normalize_tenant_id(&env.tenant_id);
                        if project_id == "default" && env.caller_superadmin {
                            if let Some(sid) = env
                                .payload
                                .get("session_id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.trim().is_empty() && *s != "__schema__")
                            {
                                if let Some(mgr) = mgr_weak.upgrade() {
                                    if let Ok(auth) = mgr
                                        .kernel()
                                        .events()
                                        .request(EventEnvelope::new(
                                            TOPIC_AGENT_CMD_AUTHORIZE,
                                            "host",
                                            &PrincipalContext::system(),
                                            json!({ "session_id": sid, "create_if_missing": false }),
                                        ))
                                        .await
                                    {
                                        if let Some(tid) =
                                            auth.get("tenant_id").and_then(Value::as_str)
                                        {
                                            project_id = normalize_tenant_id(tid);
                                        }
                                    }
                                }
                            }
                        }
                        let tenant_id = normalize_tenant_id(
                            project_id.split(':').next().unwrap_or(&project_id),
                        );
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let mem_repo = res.memories_for_tenant(&tenant_id);
                        let vec_idx = res.vectors_for_tenant(&tenant_id);
                        let output = match tool {
                            "memory_save" => {
                                memory_tools::tool_memory_save(
                                    &project_id,
                                    &mem_repo,
                                    vec_idx.as_ref(),
                                    emb.as_ref(),
                                    &raw,
                                )
                                .await
                            }
                            "memory_search" => {
                                memory_tools::tool_memory_search(
                                    &project_id,
                                    &mem_repo,
                                    vec_idx.as_ref(),
                                    emb.as_ref(),
                                    &raw,
                                )
                                .await
                            }
                            "graph_query" => {
                                memory_tools::tool_graph_query(&project_id, &gr, &raw).await
                            }
                            "graph_upsert" => {
                                memory_tools::tool_graph_upsert(&project_id, &gr, &raw).await
                            }
                            other => {
                                return Err(RuntimeError::Other(format!(
                                    "unknown memory/graph tool: {other}"
                                )))
                            }
                        }
                        .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": output }))
                    }
                    "list" => {
                        let req_proj = env.payload.get("project_id").and_then(Value::as_str);
                        let project_id = resolve_authorized_project_id(&principal, req_proj)?;
                        let tenant_id = resolve_memory_tenant_id(&principal, &project_id);
                        let repo = res.memories_for_tenant(&tenant_id);
                        let limit = env
                            .payload
                            .get("limit")
                            .and_then(Value::as_u64)
                            .map(|v| v as usize)
                            .unwrap_or(50)
                            .clamp(1, 500);
                        let items = if let Some(q) = env
                            .payload
                            .get("q")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                        {
                            repo.search_by_project(&project_id, q, limit).await
                        } else {
                            repo.list_by_project(&project_id, limit, 0).await
                        }
                        .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        serde_json::to_value(&items)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
                    }
                    "create" => {
                        let body_val = env.payload.get("body").cloned().unwrap_or(Value::Null);
                        let body: CreateMemoryRequest = serde_json::from_value(body_val)
                            .map_err(|e| RuntimeError::Other(format!("invalid body: {e}")))?;
                        let title = body.title.trim();
                        let content = body.content.trim();
                        if title.is_empty() || content.is_empty() {
                            return Err(RuntimeError::Other(
                                "title and content are required".into(),
                            ));
                        }
                        let req_proj = (!body.project_id.trim().is_empty())
                            .then_some(body.project_id.as_str());
                        let project_id = resolve_authorized_project_id(&principal, req_proj)?;
                        let tenant_id = resolve_memory_tenant_id(&principal, &project_id);
                        let repo = res.memories_for_tenant(&tenant_id);
                        let vectors = res.vectors_for_tenant(&tenant_id);
                        let memory = Memory {
                            id: format!("mem-{}", uuid::Uuid::new_v4()),
                            project_id: project_id.clone(),
                            title: title.to_string(),
                            content: content.to_string(),
                            author_id: principal.user_id.clone(),
                            content_type: "text".into(),
                            tags: body.tags,
                            entities: Vec::new(),
                            version: 1,
                            status: "active".into(),
                            created_at_ms: chrono::Utc::now().timestamp_millis(),
                            embedding: None,
                        };
                        let created = repo
                            .save(memory)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        if let (Some(vi), Some(em)) = (&vectors, &emb) {
                            let text = format!("{}\n{}", created.title, created.content);
                            if let Ok(vec) = em.embed(&text).await {
                                let _ = vi.upsert(&project_id, &created.id, &vec).await;
                            }
                        }
                        serde_json::to_value(&created)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
                    }
                    "delete" => {
                        let id = env
                            .payload
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if id.is_empty() {
                            return Err(RuntimeError::Other("memory id is required".into()));
                        }
                        let lookup_repo = if principal.is_platform_superadmin() {
                            res.superadmin_memories()
                        } else {
                            let caller_tenant = normalize_tenant_id(&principal.tenant_id);
                            res.memories_for_tenant(&caller_tenant)
                        };
                        let existing = lookup_repo
                            .find_by_id(id)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?
                            .ok_or_else(|| RuntimeError::Other(format!("memory '{id}' not found")))?;
                        if !is_project_authorized(&principal, &existing.project_id) {
                            return Err(RuntimeError::PermissionDenied {
                                plugin: "agistack.memory-graph".into(),
                                capability: "agistack.memory-graph:write".into(),
                                reason: format!("cross-tenant delete denied for memory '{id}'"),
                            });
                        }
                        let target_tenant =
                            resolve_memory_tenant_id(&principal, &existing.project_id);
                        let delete_repo = res.memories_for_tenant(&target_tenant);
                        let deleted = delete_repo
                            .delete(id)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        if let Some(vi) = res.vectors_for_tenant(&target_tenant) {
                            let _ = vi.remove(&existing.project_id, id).await;
                        }
                        Ok(json!({ "id": id, "deleted": deleted }))
                    }
                    "graph" => {
                        let req_proj = env.payload.get("project_id").and_then(Value::as_str);
                        let project_id = resolve_authorized_project_id(&principal, req_proj)?;
                        let (nodes, edges) = gr
                            .project_slice(&project_id)
                            .await
                            .unwrap_or_else(|_| (Vec::new(), Vec::new()));
                        Ok(json!({
                            "project_id": project_id,
                            "nodes": nodes,
                            "edges": edges,
                        }))
                    }
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.memory.op action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}
