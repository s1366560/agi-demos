//! Zero-privilege `agistack.memory-graph` and `agistack.observability` plugins.

use std::sync::Arc;

use agistack_core::model::Memory;
use agistack_core::ports::{
    CoreError, CoreResult, EmbeddingPort, GraphStore, MemoryRepository, ToolHost, VectorIndexPort,
};
use agistack_core::tool_definition::ToolDefinition;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_SESSION_DISTILL, TOPIC_TOOLS_CATALOG,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventInterceptSpec, PluginDependencySpec,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginUiCommandSpec,
    PluginUiRenderer, PluginUiViewSpec, PrincipalContext, RouteAuthMode, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_tools_builtin::memory_tools;
use async_trait::async_trait;
use serde_json::{json, Value};

use super::agent_runtime_auth::{normalize_tenant_id, validate_session_id};

pub const MEMORY_PLUGIN_ID: &str = "agistack.memory-graph";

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

// ---------------------------------------------------------------------------
// Local ToolHost exposing memory_save, memory_search, graph_query, graph_upsert
// strictly owned by `agistack.memory-graph`.
// ---------------------------------------------------------------------------

struct MemoryGraphToolHost {
    project_id: String,
    memories: Arc<dyn MemoryRepository>,
    graph: Arc<dyn GraphStore>,
    vectors: Option<Arc<dyn VectorIndexPort>>,
    embedder: Option<Arc<dyn EmbeddingPort>>,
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

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        match name {
            "memory_search" | "graph_query" => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::read_only()
            }
            "memory_save" | "graph_upsert" => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::workspace_write()
            }
            _ => agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed(),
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

// ---------------------------------------------------------------------------
// 1. agistack.memory-graph
// ---------------------------------------------------------------------------

pub struct MemoryGraphPlugin {
    memories: Arc<dyn MemoryRepository>,
    graph: Arc<dyn GraphStore>,
    vectors: Option<Arc<dyn VectorIndexPort>>,
    embedder: Option<Arc<dyn EmbeddingPort>>,
}

impl MemoryGraphPlugin {
    pub fn new(
        memories: Arc<dyn MemoryRepository>,
        graph: Arc<dyn GraphStore>,
        vectors: Option<Arc<dyn VectorIndexPort>>,
        embedder: Option<Arc<dyn EmbeddingPort>>,
    ) -> Self {
        Self {
            memories,
            graph,
            vectors,
            embedder,
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            MEMORY_PLUGIN_ID,
            "Memory & Knowledge Graph",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Semantic memory repository, vector search, knowledge graph explorer, and session distillation."
                .into();
        m.category = "memory".into();
        m.provides = vec![
            "capability:memory-graph".into(),
            "tool:memory_save".into(),
            "tool:memory_search".into(),
            "tool:graph_query".into(),
            "tool:graph_upsert".into(),
        ];
        m.dependencies = vec![PluginDependencySpec {
            target: "capability:agent-runtime".into(),
            version_range: None,
            optional: true,
        }];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            "event:handle:tools.invoke.*".into(),
            format!("event:request:{TOPIC_AGENT_CMD_AUTHORIZE}"),
            format!("event:request:{TOPIC_AGENT_SESSION_DISTILL}"),
            "route:register:/memories*".into(),
            "route:register:/graph*".into(),
            "route:register:/distill/*".into(),
            "ui:view".into(),
        ];
        m.permissions.declares = vec![
            DeclaredPermission {
                id: format!("{MEMORY_PLUGIN_ID}:read"),
                description: "Read memories and knowledge graph slices".into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            DeclaredPermission {
                id: format!("{MEMORY_PLUGIN_ID}:write"),
                description: "Create, distill, or delete memories".into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            },
        ];
        m.events.intercepts = vec![EventInterceptSpec {
            topic: TOPIC_TOOLS_CATALOG.into(),
            priority: 25,
            description: "Advertise memory_save, memory_search, graph_query, graph_upsert tools"
                .into(),
        }];
        for t in [
            "memory_save",
            "memory_search",
            "graph_query",
            "graph_upsert",
        ] {
            m.events.handles.push(EventHandleSpec {
                topic: tool_invoke_topic(t),
                description: format!("Execute {t}"),
                input_schema: None,
                output_schema: None,
            });
        }
        m.routes = vec![
            PluginRouteSpec {
                method: "GET".into(),
                path: "/memories".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{MEMORY_PLUGIN_ID}:read")),
                description: "List or search memories".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/memories".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{MEMORY_PLUGIN_ID}:write")),
                description: "Create a memory record".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "DELETE".into(),
                path: "/memories/{id}".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{MEMORY_PLUGIN_ID}:write")),
                description: "Delete a memory record".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "GET".into(),
                path: "/graph".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{MEMORY_PLUGIN_ID}:read")),
                description: "Read knowledge graph nodes and edges".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/distill/{session_id}".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{MEMORY_PLUGIN_ID}:write")),
                description: "Distill a session transcript into memories and graph entities".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m.ui.views.push(PluginUiViewSpec {
            id: "memory".into(),
            title: "Memory & Graph".into(),
            description: "Semantic memory cards, search, and knowledge graph".into(),
            icon: "brain".into(),
            nav_group: "workspace".into(),
            order: 50,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-memory".into(),
            title: "Open Memory & Knowledge Graph".into(),
            keywords: vec!["memory".into(), "graph".into(), "knowledge".into()],
            view_id: Some(format!("{MEMORY_PLUGIN_ID}:memory")),
            event_topic: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for MemoryGraphPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // Advertise memory & graph tools on `tools.catalog`.
        let sample = MemoryGraphToolHost {
            project_id: "default".into(),
            memories: Arc::clone(&self.memories),
            graph: Arc::clone(&self.graph),
            vectors: self.vectors.clone(),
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

        // Handle each memory/graph tool with dynamic per-tenant project_id resolution.
        for tool_name in [
            "memory_save",
            "memory_search",
            "graph_query",
            "graph_upsert",
        ] {
            let memories = Arc::clone(&self.memories);
            let graph = Arc::clone(&self.graph);
            let vectors = self.vectors.clone();
            let embedder = self.embedder.clone();
            let host_c = host.clone();
            let tname = tool_name.to_string();
            host.events_handle(
                tool_invoke_topic(tool_name),
                Arc::new(move |env| {
                    let mems = Arc::clone(&memories);
                    let gr = Arc::clone(&graph);
                    let vecs = vectors.clone();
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
                                if let Ok(auth) = h
                                    .events_request(
                                        &PrincipalContext::system(),
                                        TOPIC_AGENT_CMD_AUTHORIZE,
                                        json!({ "session_id": sid, "create_if_missing": false }),
                                    )
                                    .await
                                {
                                    if let Some(tid) = auth.get("tenant_id").and_then(Value::as_str)
                                    {
                                        project_id = normalize_tenant_id(tid);
                                    }
                                }
                            }
                        }
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let th = MemoryGraphToolHost {
                            project_id,
                            memories: mems,
                            graph: gr,
                            vectors: vecs,
                            embedder: emb,
                        };
                        let output = th
                            .call(&name, &raw)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": output }))
                    })
                }),
            )?;
        }

        {
            let mems = Arc::clone(&self.memories);
            host.routes_register(
                "GET",
                "/memories",
                route_handler(move |req| {
                    let repo = Arc::clone(&mems);
                    async move {
                        let project_id = match resolve_authorized_project_id(
                            &req.principal,
                            req.query_param("project_id"),
                        ) {
                            Ok(p) => p,
                            Err(resp) => return resp,
                        };
                        let limit = req
                            .query_param("limit")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(50)
                            .clamp(1, 500);
                        let res = if let Some(q) =
                            req.query_param("q").filter(|s| !s.trim().is_empty())
                        {
                            repo.search_by_project(&project_id, q, limit).await
                        } else {
                            repo.list_by_project(&project_id, limit, 0).await
                        };
                        match res {
                            Ok(items) => PluginHttpResponse::ok_json(&items),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let mems = Arc::clone(&self.memories);
            let vecs = self.vectors.clone();
            let emb = self.embedder.clone();
            host.routes_register(
                "POST",
                "/memories",
                route_handler(move |req| {
                    let repo = Arc::clone(&mems);
                    let vectors = vecs.clone();
                    let embedder = emb.clone();
                    async move {
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let title = body
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        let content = body
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if title.is_empty() || content.is_empty() {
                            return PluginHttpResponse::error(
                                400,
                                "title and content are required",
                            );
                        }
                        let project_id = match resolve_authorized_project_id(
                            &req.principal,
                            body.get("project_id").and_then(Value::as_str),
                        ) {
                            Ok(p) => p,
                            Err(resp) => return resp,
                        };
                        let tags = body
                            .get("tags")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let memory = Memory {
                            id: format!("mem-{}", uuid::Uuid::new_v4()),
                            project_id: project_id.clone(),
                            title: title.to_string(),
                            content: content.to_string(),
                            author_id: req.principal.user_id.clone(),
                            content_type: "text".into(),
                            tags,
                            entities: Vec::new(),
                            version: 1,
                            status: "active".into(),
                            created_at_ms: chrono::Utc::now().timestamp_millis(),
                            embedding: None,
                        };
                        match repo.save(memory).await {
                            Ok(created) => {
                                if let (Some(vi), Some(em)) = (&vectors, &embedder) {
                                    let text = format!("{}\n{}", created.title, created.content);
                                    if let Ok(vec) = em.embed(&text).await {
                                        let _ = vi.upsert(&project_id, &created.id, &vec).await;
                                    }
                                }
                                PluginHttpResponse::ok_json(&created)
                            }
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let mems = Arc::clone(&self.memories);
            host.routes_register(
                "DELETE",
                "/memories/{id}",
                route_handler(move |req| {
                    let repo = Arc::clone(&mems);
                    async move {
                        let id = req.param("id").unwrap_or("").trim();
                        if id.is_empty() {
                            return PluginHttpResponse::error(400, "memory id is required");
                        }
                        let existing = match repo.find_by_id(id).await {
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
                        match repo.delete(id).await {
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
                        let (nodes, edges) = g
                            .project_slice(&project_id)
                            .await
                            .unwrap_or_else(|_| (Vec::new(), Vec::new()));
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
                        match h
                            .events_request(
                                &req.principal,
                                TOPIC_AGENT_SESSION_DISTILL,
                                json!({ "session_id": sid }),
                            )
                            .await
                        {
                            Ok(outcome) => PluginHttpResponse::ok_json(&outcome),
                            Err(RuntimeError::PermissionDenied { reason, .. }) => {
                                PluginHttpResponse::error(403, reason)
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
    memories: Arc<dyn MemoryRepository>,
    graph: Arc<dyn GraphStore>,
    vectors: Option<Arc<dyn VectorIndexPort>>,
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
            memories,
            graph,
            vectors,
            embedder,
        }
    }
}

impl PluginFactory for MemoryGraphFactory {
    fn manifest(&self) -> PluginManifestV2 {
        MemoryGraphPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(MemoryGraphPlugin::new(
            Arc::clone(&self.memories),
            Arc::clone(&self.graph),
            self.vectors.clone(),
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
}
