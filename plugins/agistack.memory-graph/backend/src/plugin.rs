//! Zero-privilege `agistack.memory-graph` plugin wired dynamically through
//! [`TenantMemoryResolver`] for per-request multi-tenant PostgreSQL/SQLite memory & vector isolation.

use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::sync::Arc;

use crate::adapter;
use agistack_agent_runtime_contracts::{
    tool_invoke_topic, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_TOOLS_CATALOG,
};
use agistack_core::ports::{
    EmbeddingPort, GraphStore, MemoryRepository, ToolHost, VectorIndexPort,
};
use agistack_memory_graph_contracts::CreateMemoryRequest;
use agistack_memory_graph_contracts::TOPIC_AGENT_SESSION_DISTILL;
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::tools::{
    is_project_authorized, resolve_authorized_project_id, resolve_memory_tenant_id,
    MemoryGraphToolHost,
};
use crate::{StaticTenantMemoryResolver, TenantMemoryResolver};
use agistack_agent_runtime_contracts::{normalize_tenant_id, validate_session_id};

pub const MEMORY_PLUGIN_ID: &str = "agistack.memory-graph";

pub struct MemoryGraphPlugin {
    memory_resolver: Arc<dyn TenantMemoryResolver>,
    graph: Arc<dyn GraphStore>,
    embedder: Option<Arc<dyn EmbeddingPort>>,
}

impl MemoryGraphPlugin {
    pub fn with_resolver(
        memory_resolver: Arc<dyn TenantMemoryResolver>,
        graph: Arc<dyn GraphStore>,
        embedder: Option<Arc<dyn EmbeddingPort>>,
    ) -> Self {
        Self {
            memory_resolver,
            graph,
            embedder,
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut manifest = crate::manifest();
        manifest.runtime.parallel = false;
        manifest
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for MemoryGraphPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let sample = MemoryGraphToolHost {
            project_id: "default".into(),
            memories: self.memory_resolver.memories_for_tenant("default"),
            graph: Arc::clone(&self.graph),
            vectors: self.memory_resolver.vectors_for_tenant("default"),
            embedder: self.embedder.clone(),
        };
        let defs: Vec<Value> = sample
            .tool_definitions()
            .unwrap_or_default()
            .into_iter()
            .map(|d| {
                let risk = sample.tool_risk(&d.name);
                json!({
                    "plugin_id": MEMORY_PLUGIN_ID,
                    "name": d.name,
                    "description": d.description,
                    "input_schema": d.input_schema,
                    "read_only": risk.read_only,
                    "mutating": risk.mutating,
                    "elevated": risk.elevated,
                })
            })
            .collect();
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            20,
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

        // Handle each memory/graph tool with dynamic per-tenant resolution.
        for tool_name in [
            "memory_save",
            "memory_search",
            "graph_query",
            "graph_upsert",
        ] {
            let resolver = Arc::clone(&self.memory_resolver);
            let graph = Arc::clone(&self.graph);
            let embedder = self.embedder.clone();
            let host_c = host.clone();
            let tname = tool_name.to_string();
            host.events_handle(
                tool_invoke_topic(tool_name),
                Arc::new(move |env| {
                    let res = Arc::clone(&resolver);
                    let gr = Arc::clone(&graph);
                    let emb = embedder.clone();
                    let h = host_c.clone();
                    let name = tname.clone();
                    Box::pin(async move {
                        let mut project_id = normalize_tenant_id(&env.tenant_id);
                        if project_id == "default" && env.caller_superadmin {
                            if let Some(sid) = env
                                .payload
                                .get("session_id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.trim().is_empty() && *s != "__schema__")
                            {
                                let auth = h
                                    .events_request_to(
                                        &env.to_principal(),
                                        AGENT_RUNTIME_PLUGIN_ID,
                                        TOPIC_AGENT_CMD_AUTHORIZE,
                                        json!({ "session_id": sid, "create_if_missing": false }),
                                    )
                                    .await?;
                                let tenant = auth["tenant_id"]
                                    .as_str()
                                    .filter(|v| !v.trim().is_empty() && auth["session_id"] == sid)
                                    .ok_or_else(|| {
                                        RuntimeError::Other(
                                            "invalid memory session authorization".into(),
                                        )
                                    })?;
                                project_id = normalize_tenant_id(tenant);
                            }
                        }
                        let tenant_id = normalize_tenant_id(
                            project_id.split(':').next().unwrap_or(&project_id),
                        );
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        if name == "memory_save" {
                            let writer = adapter::Writer {
                                project: project_id,
                                repo: res.memories_for_tenant(&tenant_id),
                                vectors: res.vectors_for_tenant(&tenant_id),
                                embedder: emb,
                            };
                            let saved = writer.save(&h, &env.to_principal(), args, true).await?;
                            return Ok(json!({"output":saved.to_string()}));
                        }
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let th = MemoryGraphToolHost {
                            project_id,
                            memories: res.memories_for_tenant(&tenant_id),
                            graph: gr,
                            vectors: res.vectors_for_tenant(&tenant_id),
                            embedder: emb,
                        };
                        let output = th.call(&name, &raw).await.map_err(|e| match e {
                            agistack_core::ports::CoreError::ToolRejected(msg) => {
                                env.reject_tool(msg)
                            }
                            other => RuntimeError::Other(other.to_string()),
                        })?;
                        Ok(json!({ "output": output }))
                    })
                }),
            )?;
        }

        {
            let resolver = Arc::clone(&self.memory_resolver);
            let api = host.clone();
            host.routes_register(
                "GET",
                "/memories",
                route_handler(move |req| {
                    let res = Arc::clone(&resolver);
                    let api = api.clone();
                    async move {
                        let project_id = match resolve_authorized_project_id(
                            &req.principal,
                            req.query_param("project_id"),
                        ) {
                            Ok(p) => p,
                            Err(resp) => return resp,
                        };
                        let tenant_id = resolve_memory_tenant_id(&req.principal, &project_id);
                        let repo = res.memories_for_tenant(&tenant_id);
                        let limit = req
                            .query_param("limit")
                            .and_then(|s| s.parse::<usize>().ok());
                        let limit = match adapter::limit(&api, &req.principal, limit).await {
                            Ok(n) => n,
                            Err(_) => {
                                return PluginHttpResponse::error(503, "memory policy unavailable")
                            }
                        };
                        let query_res = if let Some(q) =
                            req.query_param("q").filter(|s| !s.trim().is_empty())
                        {
                            repo.search_by_project(&project_id, q, limit).await
                        } else {
                            repo.list_by_project(&project_id, limit, 0).await
                        };
                        match query_res {
                            Ok(items) => PluginHttpResponse::ok_json(&items),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let resolver = Arc::clone(&self.memory_resolver);
            let emb = self.embedder.clone();
            let api = host.clone();
            host.routes_register(
                "POST",
                "/memories",
                route_handler(move |req| {
                    let res = Arc::clone(&resolver);
                    let embedder = emb.clone();
                    let api = api.clone();
                    async move {
                        let body: CreateMemoryRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let title = body.title.trim();
                        let content = body.content.trim();
                        if title.is_empty() || content.is_empty() {
                            return PluginHttpResponse::error(
                                400,
                                "title and content are required",
                            );
                        }
                        let req_project = (!body.project_id.trim().is_empty())
                            .then_some(body.project_id.as_str());
                        let project_id =
                            match resolve_authorized_project_id(&req.principal, req_project) {
                                Ok(p) => p,
                                Err(resp) => return resp,
                            };
                        let tenant_id = resolve_memory_tenant_id(&req.principal, &project_id);
                        let repo = res.memories_for_tenant(&tenant_id);
                        let vectors = res.vectors_for_tenant(&tenant_id);
                        let writer = adapter::Writer {
                            project: project_id,
                            repo,
                            vectors,
                            embedder,
                        };
                        let input = json!({"title":title,"content":content,"tags":body.tags});
                        match writer.save(&api, &req.principal, input, false).await {
                            Ok(saved) => PluginHttpResponse::ok_json(&saved),
                            Err(_) => PluginHttpResponse::error(503, "memory write unavailable"),
                        }
                    }
                }),
            )?;
        }
        {
            let resolver = Arc::clone(&self.memory_resolver);
            let api = host.clone();
            host.routes_register(
                "DELETE",
                "/memories/{id}",
                route_handler(move |req| {
                    let res = Arc::clone(&resolver);
                    let api = api.clone();
                    async move {
                        let id = req.param("id").unwrap_or("").trim();
                        if id.is_empty() {
                            return PluginHttpResponse::error(400, "memory id is required");
                        }
                        let lookup_repo = if req.principal.is_platform_superadmin() {
                            res.superadmin_memories()
                        } else {
                            let caller_tenant = normalize_tenant_id(&req.principal.tenant_id);
                            res.memories_for_tenant(&caller_tenant)
                        };
                        let existing = match lookup_repo.find_by_id(id).await {
                            Ok(Some(m)) => m,
                            Ok(None) => {
                                return PluginHttpResponse::error(
                                    404,
                                    format!("memory '{id}' not found"),
                                )
                            }
                            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
                        };
                        if !is_project_authorized(&req.principal, &existing.project_id) {
                            return PluginHttpResponse::error(
                                403,
                                format!("cross-tenant delete denied for memory '{id}'"),
                            );
                        }
                        let target_tenant =
                            resolve_memory_tenant_id(&req.principal, &existing.project_id);
                        let delete_repo = res.memories_for_tenant(&target_tenant);
                        if api
                            .require_capability(
                                &req.principal.tenant_id,
                                "route:register:/memories/{id}",
                            )
                            .is_err()
                            || api
                                .check_principal_permission(
                                    &req.principal,
                                    "agistack.memory-graph:write",
                                )
                                .is_err()
                        {
                            return PluginHttpResponse::error(403, "memory delete denied");
                        }
                        // Coupled stores invalidate the revision and vector in the
                        // same transaction. A delayed remove could delete a new row.
                        match delete_repo.delete(id).await {
                            Ok(deleted) => PluginHttpResponse::ok_json(
                                &json!({ "id": id, "deleted": deleted }),
                            ),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let graph = Arc::clone(&self.graph);
            host.routes_register(
                "GET",
                "/graph",
                route_handler(move |req| {
                    let g = Arc::clone(&graph);
                    async move {
                        let project_id = match resolve_authorized_project_id(
                            &req.principal,
                            req.query_param("project_id"),
                        ) {
                            Ok(p) => p,
                            Err(resp) => return resp,
                        };
                        let Ok((nodes, edges)) = g.project_slice(&project_id).await else {
                            return PluginHttpResponse::error(503, "Knowledge graph unavailable");
                        };
                        PluginHttpResponse::ok_json(&json!({
                            "project_id": project_id,
                            "nodes": nodes,
                            "edges": edges,
                        }))
                    }
                }),
            )?;
        }
        {
            let host_c = host.clone();
            host.routes_register(
                "POST",
                "/distill/{session_id}",
                route_handler(move |req| {
                    let h = host_c.clone();
                    async move {
                        let sid = match validate_session_id(req.param("session_id").unwrap_or("")) {
                            Ok(v) => v.to_string(),
                            Err(e) => return e.into_http_response(),
                        };
                        let plan=match adapter::distill(&h,&req.principal).await{
                            Ok(plan)=>plan,
                            Err(_)=>return PluginHttpResponse::error(503,"memory policy unavailable"),
                        };
                        match h
                            .events_request_to(
                                &req.principal,
                                AGENT_RUNTIME_PLUGIN_ID,
                                TOPIC_AGENT_SESSION_DISTILL,
                                json!({ "session_id": sid,"distill_plan":plan }),
                            )
                            .await
                        {
                            Ok(outcome) => PluginHttpResponse::ok_json(&outcome),
                            Err(RuntimeError::PermissionDenied { reason, .. }) => {
                                PluginHttpResponse::error(403, reason)
                            }
                            Err(RuntimeError::Other(msg))
                                if msg == format!(
                                    "no active plugin handles event topic '{TOPIC_AGENT_SESSION_DISTILL}'"
                                ) =>
                            {
                                PluginHttpResponse::json(503, &json!({
                                    "code": "agent_unavailable",
                                    "capability": TOPIC_AGENT_SESSION_DISTILL,
                                    "error": "Session distillation requires an active Agent Runtime",
                                }))
                            }
                            Err(RuntimeError::Other(msg))
                                if msg.contains("not found")
                                    || msg.contains("was deleted")
                                    || msg.contains("no longer exists") =>
                            {
                                PluginHttpResponse::error(404, msg)
                            }
                            Err(e) => PluginHttpResponse::error(502, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub struct MemoryGraphFactory {
    memory_resolver: Arc<dyn TenantMemoryResolver>,
    graph: Arc<dyn GraphStore>,
    embedder: Option<Arc<dyn EmbeddingPort>>,
}

impl MemoryGraphFactory {
    pub fn new(
        memories: Arc<dyn MemoryRepository>,
        graph: Arc<dyn GraphStore>,
        vectors: Option<Arc<dyn VectorIndexPort>>,
        embedder: Option<Arc<dyn EmbeddingPort>>,
    ) -> Self {
        Self {
            memory_resolver: Arc::new(StaticTenantMemoryResolver::new(memories, vectors)),
            graph,
            embedder,
        }
    }

    pub fn with_memory_resolver(mut self, memory_resolver: Arc<dyn TenantMemoryResolver>) -> Self {
        self.memory_resolver = memory_resolver;
        self
    }
}

impl PluginFactory for MemoryGraphFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    fn manifest(&self) -> PluginManifestV2 {
        MemoryGraphPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(MemoryGraphPlugin::with_resolver(
            Arc::clone(&self.memory_resolver),
            Arc::clone(&self.graph),
            self.embedder.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::tool_pipeline::ToolRiskMetadata;

    #[test]
    fn memory_graph_tool_host_risk_is_explicit_and_fails_closed() {
        let store = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
        let host = MemoryGraphToolHost {
            project_id: "default".into(),
            memories: Arc::new(store.memories()),
            graph: Arc::new(store.graph()),
            vectors: None,
            embedder: None,
        };
        assert_eq!(
            host.tool_risk("memory_search"),
            ToolRiskMetadata::read_only()
        );
        assert_eq!(host.tool_risk("graph_query"), ToolRiskMetadata::read_only());
        assert_eq!(
            host.tool_risk("memory_save"),
            ToolRiskMetadata::workspace_write()
        );
        assert_eq!(
            host.tool_risk("graph_upsert"),
            ToolRiskMetadata::workspace_write()
        );
        assert_eq!(
            host.tool_risk("unknown_memory_tool"),
            ToolRiskMetadata::fail_closed()
        );
    }

    #[tokio::test]
    async fn memory_graph_invalid_args_return_tool_rejected() {
        let store = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
        let host = MemoryGraphToolHost {
            project_id: "default".into(),
            memories: Arc::new(store.memories()),
            graph: Arc::new(store.graph()),
            vectors: None,
            embedder: None,
        };
        assert!(matches!(
            host.call("memory_search", "{}").await.unwrap_err(),
            agistack_core::ports::CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            host.call("graph_query", "{}").await.unwrap_err(),
            agistack_core::ports::CoreError::ToolRejected(_)
        ));
    }
}
