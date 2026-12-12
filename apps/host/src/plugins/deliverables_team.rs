//! Zero-privilege `agistack.deliverables` and `agistack.subagent-team` plugins.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_core::agent::session::{SessionEventPayload, SubagentCatalogEntry};
use agistack_core::ports::ToolHost;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_SESSION_DELETED,
    TOPIC_AGENT_SUBAGENT_CANCEL, TOPIC_AGENT_SUBAGENT_LIST, TOPIC_AGENT_SUBAGENT_SPAWN,
    TOPIC_AGENT_SUBAGENT_WAIT, TOPIC_TOOLS_CATALOG, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_harness::{
    DeliverablesService, DeliverablesTools, StatePersistencePort, WorkspaceChangesService,
    CANCEL_SUBAGENT_TOOL, LIST_SUBAGENTS_TOOL, PRESENT_DELIVERABLE_TOOL, SPAWN_SUBAGENT_TOOL,
    TEAM_TASK_CREATE_TOOL, TEAM_TASK_LIST_TOOL, TEAM_TASK_UPDATE_TOOL, WAIT_SUBAGENT_TOOL,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventInterceptSpec, EventSubscribeSpec,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginUiCommandSpec,
    PluginUiRenderer, PluginUiViewSpec, PrincipalContext, RouteAuthMode, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::agent_runtime::AGENT_RUNTIME_PLUGIN_ID;
use super::agent_runtime_auth::{authorize_session_via_bus, normalize_tenant_id};

pub const DELIVERABLES_PLUGIN_ID: &str = "agistack.deliverables";
pub const TEAM_PLUGIN_ID: &str = "agistack.subagent-team";

// ---------------------------------------------------------------------------
// 1. agistack.deliverables
// ---------------------------------------------------------------------------

pub struct DeliverablesPlugin {
    deliverables: DeliverablesService,
    changes: Arc<RwLock<WorkspaceChangesService>>,
}

impl DeliverablesPlugin {
    pub fn new(
        workspace_root: PathBuf,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        let deliverables = DeliverablesService::new();
        if let Some(store) = persistence {
            let _ = deliverables.attach_persistence(store);
        }
        Self {
            deliverables,
            changes: Arc::new(RwLock::new(WorkspaceChangesService::new(workspace_root))),
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            DELIVERABLES_PLUGIN_ID,
            "Changes & Deliverables",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Git workspace diff/revert inspector and structured agent deliverable cards.".into();
        m.category = "developer-tools".into();
        m.provides = vec![
            "capability:deliverables".into(),
            format!("tool:{PRESENT_DELIVERABLE_TOOL}"),
        ];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!(
                "event:handle:{}",
                tool_invoke_topic(PRESENT_DELIVERABLE_TOOL)
            ),
            format!("event:request:{TOPIC_AGENT_CMD_AUTHORIZE}"),
            format!("event:subscribe:{TOPIC_WORKSPACE_SWITCHED}"),
            format!("event:subscribe:{TOPIC_AGENT_SESSION_DELETED}"),
            "route:register:/sessions/*".into(),
            "route:register:/changes".into(),
            "route:register:/revert".into(),
            "ui:view".into(),
        ];
        m.permissions.declares = vec![
            DeclaredPermission {
                id: format!("{DELIVERABLES_PLUGIN_ID}:read"),
                description: "Read session deliverables and workspace changes".into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            DeclaredPermission {
                id: format!("{DELIVERABLES_PLUGIN_ID}:write"),
                description: "Revert workspace files".into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            },
        ];
        m.events.subscribes = vec![
            EventSubscribeSpec {
                topic: TOPIC_WORKSPACE_SWITCHED.into(),
                description: "Re-root Git changes service on workspace switch".into(),
            },
            EventSubscribeSpec {
                topic: TOPIC_AGENT_SESSION_DELETED.into(),
                description: "Evict cached session deliverables when a session is deleted".into(),
            },
        ];
        m.events.intercepts = vec![EventInterceptSpec {
            topic: TOPIC_TOOLS_CATALOG.into(),
            priority: 30,
            description: "Advertise present_deliverable tool".into(),
        }];
        m.events.handles = vec![EventHandleSpec {
            topic: tool_invoke_topic(PRESENT_DELIVERABLE_TOOL),
            description: "Emit a structured deliverable card".into(),
            input_schema: None,
            output_schema: None,
        }];
        m.routes = vec![
            PluginRouteSpec {
                method: "GET".into(),
                path: "/sessions/{id}/deliverables".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{DELIVERABLES_PLUGIN_ID}:read")),
                description: "List deliverables for session".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "GET".into(),
                path: "/changes".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{DELIVERABLES_PLUGIN_ID}:read")),
                description: "Inspect Git working tree changes".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/revert".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{DELIVERABLES_PLUGIN_ID}:write")),
                description: "Revert a file in the Git workspace".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m.ui.views.push(PluginUiViewSpec {
            id: "changes".into(),
            title: "Changes".into(),
            description: "Git workspace diffs, file revert, and session deliverables".into(),
            icon: "file-diff".into(),
            nav_group: "workspace".into(),
            order: 20,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-changes".into(),
            title: "Open Changes & Deliverables".into(),
            keywords: vec![
                "git".into(),
                "diff".into(),
                "deliverables".into(),
                "changes".into(),
            ],
            view_id: Some(format!("{DELIVERABLES_PLUGIN_ID}:changes")),
            event_topic: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for DeliverablesPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let sample = DeliverablesTools::new("__schema__", self.deliverables.clone());
        let defs: Vec<Value> = sample
            .tool_definitions()
            .unwrap_or_default()
            .into_iter()
            .map(|d| {
                json!({
                    "plugin_id": DELIVERABLES_PLUGIN_ID,
                    "name": d.name,
                    "description": d.description,
                    "input_schema": d.input_schema,
                    "read_only": false,
                    "mutating": false,
                    "elevated": false,
                })
            })
            .collect();
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            30,
            Arc::new(move |mut env, next| {
                let extra = defs.clone();
                Box::pin(async move {
                    let mut arr = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    arr.extend(extra);
                    env.payload["tools"] = Value::Array(arr);
                    next(env).await
                })
            }),
        )?;

        {
            let deliv = self.deliverables.clone();
            host.events_handle(
                tool_invoke_topic(PRESENT_DELIVERABLE_TOOL),
                Arc::new(move |env| {
                    let d = deliv.clone();
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let out = if !env.caller_superadmin {
                            let caller_tenant = normalize_tenant_id(&env.tenant_id);
                            let title = args
                                .get("title")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .ok_or_else(|| {
                                    RuntimeError::Other(
                                        "invalid present_deliverable args: missing title".into(),
                                    )
                                })?
                                .to_string();
                            let kind = args
                                .get("kind")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    RuntimeError::Other(
                                        "invalid present_deliverable args: missing kind".into(),
                                    )
                                })?
                                .to_string();
                            let content = args
                                .get("content")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    RuntimeError::Other(
                                        "invalid present_deliverable args: missing content".into(),
                                    )
                                })?
                                .to_string();
                            let path = args.get("path").and_then(Value::as_str).map(str::to_string);
                            let item = d
                                .add_for_tenant(sid, &caller_tenant, title, kind, content, path)
                                .map_err(|e| RuntimeError::Other(e.to_string()))?
                                .ok_or_else(|| RuntimeError::PermissionDenied {
                                    plugin: DELIVERABLES_PLUGIN_ID.to_string(),
                                    capability: format!("{DELIVERABLES_PLUGIN_ID}:write"),
                                    reason: format!(
                                        "session '{sid}' deleted or not owned by caller tenant"
                                    ),
                                })?;
                            serde_json::to_string(&item).unwrap_or_default()
                        } else {
                            let raw = serde_json::to_string(&args)
                                .map_err(|e| RuntimeError::Other(e.to_string()))?;
                            let th = DeliverablesTools::new(sid, d);
                            th.call(PRESENT_DELIVERABLE_TOOL, &raw)
                                .await
                                .map_err(|e| RuntimeError::Other(e.to_string()))?
                        };
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }

        {
            let changes = Arc::clone(&self.changes);
            host.events_subscribe(
                TOPIC_WORKSPACE_SWITCHED,
                "*",
                Arc::new(move |env| {
                    let ch = Arc::clone(&changes);
                    Box::pin(async move {
                        if !env.caller_superadmin {
                            return;
                        }
                        if let Some(root) = env.payload.get("root").and_then(Value::as_str) {
                            if let Ok(mut g) = ch.write() {
                                *g = WorkspaceChangesService::new(PathBuf::from(root));
                            }
                        }
                    })
                }),
            )?;
        }

        {
            let deliv = self.deliverables.clone();
            host.events_subscribe(
                TOPIC_AGENT_SESSION_DELETED,
                "*",
                Arc::new(move |env| {
                    let d = deliv.clone();
                    Box::pin(async move {
                        if env.source_plugin != AGENT_RUNTIME_PLUGIN_ID {
                            return;
                        }
                        if let Some(sid) = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            d.remove_session(sid);
                        }
                    })
                }),
            )?;
        }

        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
        {
            let deliv = self.deliverables.clone();
            let host_c = host.clone();
            host.routes_register(
                "GET",
                "/sessions/{id}/deliverables",
                route_handler(move |req| {
                    let d = deliv.clone();
                    let h = host_c.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) = authorize_session_via_bus(&h, &req.principal, sid).await
                        {
                            return resp;
                        }
                        PluginHttpResponse::ok_json(&d.list(sid))
                    }
                }),
            )?;
        }
        {
            let changes = Arc::clone(&self.changes);
            host.routes_register(
                "GET",
                "/changes",
                route_handler(move |req| {
                    let ch = Arc::clone(&changes);
                    async move {
                        if is_cloud && !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: host workspace git changes require platform superadmin in cloud profile",
                            );
                        }
                        let svc = ch.read().ok().map(|g| g.clone());
                        let Some(svc) = svc else {
                            return PluginHttpResponse::error(500, "changes lock poisoned");
                        };
                        match svc.list_changes() {
                            Ok(list) => PluginHttpResponse::ok_json(&list),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let changes = Arc::clone(&self.changes);
            host.routes_register(
                "POST",
                "/revert",
                route_handler(move |req| {
                    let ch = Arc::clone(&changes);
                    async move {
                        if is_cloud && !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: host workspace git revert requires platform superadmin in cloud profile",
                            );
                        }
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let path = body.get("path").and_then(Value::as_str).unwrap_or("");
                        let svc = ch.read().ok().map(|g| g.clone());
                        let Some(svc) = svc else {
                            return PluginHttpResponse::error(500, "changes lock poisoned");
                        };
                        match svc.revert_file(path) {
                            Ok(reverted) => PluginHttpResponse::ok_json(
                                &json!({ "path": path, "reverted": reverted }),
                            ),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        Ok(())
    }
}

pub struct DeliverablesFactory {
    workspace_root: PathBuf,
    persistence: Option<Arc<dyn StatePersistencePort>>,
}

impl DeliverablesFactory {
    pub fn new(
        workspace_root: PathBuf,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        Self {
            workspace_root,
            persistence,
        }
    }
}

impl PluginFactory for DeliverablesFactory {
    fn manifest(&self) -> PluginManifestV2 {
        DeliverablesPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(DeliverablesPlugin::new(
            self.workspace_root.clone(),
            self.persistence.clone(),
        ))
    }
}

// ---------------------------------------------------------------------------
// 2. agistack.subagent-team
// ---------------------------------------------------------------------------

pub struct SubagentTeamPlugin;

impl SubagentTeamPlugin {
    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            TEAM_PLUGIN_ID,
            "Subagent & Team Task Board",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Hierarchical subagent spawning and collaborative team task board orchestration."
                .into();
        m.category = "collaboration".into();
        m.provides = vec![
            "capability:subagent-team".into(),
            format!("tool:{SPAWN_SUBAGENT_TOOL}"),
            format!("tool:{WAIT_SUBAGENT_TOOL}"),
            format!("tool:{LIST_SUBAGENTS_TOOL}"),
            format!("tool:{CANCEL_SUBAGENT_TOOL}"),
            format!("tool:{TEAM_TASK_CREATE_TOOL}"),
            format!("tool:{TEAM_TASK_LIST_TOOL}"),
            format!("tool:{TEAM_TASK_UPDATE_TOOL}"),
        ];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:handle:{}", tool_invoke_topic(SPAWN_SUBAGENT_TOOL)),
            format!("event:handle:{}", tool_invoke_topic(WAIT_SUBAGENT_TOOL)),
            format!("event:handle:{}", tool_invoke_topic(LIST_SUBAGENTS_TOOL)),
            format!("event:handle:{}", tool_invoke_topic(CANCEL_SUBAGENT_TOOL)),
            format!("event:request:{TOPIC_AGENT_SUBAGENT_SPAWN}"),
            format!("event:request:{TOPIC_AGENT_SUBAGENT_LIST}"),
            format!("event:request:{TOPIC_AGENT_SUBAGENT_WAIT}"),
            format!("event:request:{TOPIC_AGENT_SUBAGENT_CANCEL}"),
            "route:register:/status".into(),
            "ui:view".into(),
        ];
        m.events.intercepts = vec![EventInterceptSpec {
            topic: TOPIC_TOOLS_CATALOG.into(),
            priority: 30,
            description: "Advertise subagent coordination tools".into(),
        }];
        m.events.handles = vec![
            EventHandleSpec {
                topic: tool_invoke_topic(SPAWN_SUBAGENT_TOOL),
                description: "Spawn or fork a child subagent via Host Event Bus".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: tool_invoke_topic(WAIT_SUBAGENT_TOOL),
                description: "Wait for a background child subagent to settle".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: tool_invoke_topic(LIST_SUBAGENTS_TOOL),
                description: "List subagents in this session tree".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: tool_invoke_topic(CANCEL_SUBAGENT_TOOL),
                description: "Cancel an active subagent and its descendants".into(),
                input_schema: None,
                output_schema: None,
            },
        ];
        m.routes = vec![PluginRouteSpec {
            method: "GET".into(),
            path: "/status".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Inspect subagent & team plugin status".into(),
            request_schema: None,
            response_schema: None,
        }];
        m.ui.views.push(PluginUiViewSpec {
            id: "team".into(),
            title: "Team".into(),
            description: "Subagent hierarchy and collaborative team task board".into(),
            icon: "git-branch".into(),
            nav_group: "workspace".into(),
            order: 40,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-team".into(),
            title: "Open Team & Subagents".into(),
            keywords: vec!["team".into(), "subagent".into(), "tasks".into()],
            view_id: Some(format!("{TEAM_PLUGIN_ID}:team")),
            event_topic: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for SubagentTeamPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            30,
            Arc::new(|mut env, next| {
                Box::pin(async move {
                    let mut arr = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let can_spawn = env
                        .payload
                        .get("can_spawn")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    if can_spawn {
                        arr.push(json!({
                            "plugin_id": TEAM_PLUGIN_ID,
                            "name": SPAWN_SUBAGENT_TOOL,
                            "description": "Spawn or zero-copy fork an isolated child subagent (supports wait=false and external_backend).",
                            "input_schema": {
                                "type": "object",
                                "required": ["prompt"],
                                "properties": {
                                    "prompt": { "type": "string" },
                                    "preset_id": { "type": "string" },
                                    "role": { "type": "string" },
                                    "mode": { "type": "string", "enum": ["fork", "spawn", "external"] },
                                    "external_backend": { "type": "string" },
                                    "wait": { "type": "boolean" },
                                    "allowed_tools": { "type": "array", "items": { "type": "string" } },
                                    "max_steps": { "type": "integer", "minimum": 1 },
                                    "writable_scopes": { "type": "array", "items": { "type": "string" } }
                                }
                            },
                            "read_only": false,
                            "mutating": true,
                            "elevated": false,
                        }));
                    }
                    arr.push(json!({
                        "plugin_id": TEAM_PLUGIN_ID,
                        "name": WAIT_SUBAGENT_TOOL,
                        "description": "Wait for a background subagent to settle and return its summary.",
                        "input_schema": {
                            "type": "object",
                            "required": ["target"],
                            "properties": { "target": { "type": "string" } }
                        },
                        "read_only": true,
                        "mutating": false,
                        "elevated": false,
                    }));
                    arr.push(json!({
                        "plugin_id": TEAM_PLUGIN_ID,
                        "name": LIST_SUBAGENTS_TOOL,
                        "description": "List subagents in this session tree.",
                        "input_schema": { "type": "object", "properties": {} },
                        "read_only": true,
                        "mutating": false,
                        "elevated": false,
                    }));
                    arr.push(json!({
                        "plugin_id": TEAM_PLUGIN_ID,
                        "name": CANCEL_SUBAGENT_TOOL,
                        "description": "Cancel an active subagent and all of its descendants.",
                        "input_schema": {
                            "type": "object",
                            "required": ["target"],
                            "properties": { "target": { "type": "string" } }
                        },
                        "read_only": false,
                        "mutating": false,
                        "elevated": false,
                    }));
                    env.payload["tools"] = Value::Array(arr);
                    next(env).await
                })
            }),
        )?;

        let build_principal = |env: &agistack_runtime::EventEnvelope| {
            if env.caller_superadmin {
                let mut p = PrincipalContext::system();
                p.tenant_id = normalize_tenant_id(&env.tenant_id);
                p
            } else {
                PrincipalContext {
                    tenant_id: normalize_tenant_id(&env.tenant_id),
                    user_id: env.user_id.clone(),
                    email: String::new(),
                    role: "member".to_string(),
                    permissions: BTreeSet::from([
                        "agistack.agent-runtime:read".to_string(),
                        "agistack.agent-runtime:write".to_string(),
                    ]),
                    auth_method: "event_bus".to_string(),
                }
            }
        };

        {
            let host_c = host.clone();
            host.events_handle(
                tool_invoke_topic(SPAWN_SUBAGENT_TOOL),
                Arc::new(move |env| {
                    let h = host_c.clone();
                    let caller_principal = build_principal(&env);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let mut req_payload = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let role_label = req_payload
                            .get("role")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("subagent")
                            .to_string();
                        if let Some(obj) = req_payload.as_object_mut() {
                            obj.insert("parent_session_id".into(), json!(sid));
                        }
                        let res = h
                            .events_request(
                                &caller_principal,
                                TOPIC_AGENT_SUBAGENT_SPAWN,
                                req_payload,
                            )
                            .await?;
                        Ok(build_spawn_tool_reply(sid, &role_label, &res))
                    })
                }),
            )?;
        }
        for (tool_name, topic) in [
            (WAIT_SUBAGENT_TOOL, TOPIC_AGENT_SUBAGENT_WAIT),
            (LIST_SUBAGENTS_TOOL, TOPIC_AGENT_SUBAGENT_LIST),
            (CANCEL_SUBAGENT_TOOL, TOPIC_AGENT_SUBAGENT_CANCEL),
        ] {
            let host_c = host.clone();
            host.events_handle(
                tool_invoke_topic(tool_name),
                Arc::new(move |env| {
                    let h = host_c.clone();
                    let caller_principal = build_principal(&env);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let mut req_payload = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        if let Some(obj) = req_payload.as_object_mut() {
                            obj.insert("session_id".into(), json!(sid));
                        }
                        let res = h
                            .events_request(&caller_principal, topic, req_payload)
                            .await?;
                        Ok(json!({ "output": serde_json::to_string_pretty(&res).unwrap_or_default() }))
                    })
                }),
            )?;
        }

        host.routes_register(
            "GET",
            "/status",
            route_handler(|_| async {
                PluginHttpResponse::ok_json(&json!({ "plugin_id": TEAM_PLUGIN_ID, "active": true }))
            }),
        )?;
        Ok(())
    }
}

pub struct SubagentTeamFactory;

impl PluginFactory for SubagentTeamFactory {
    fn manifest(&self) -> PluginManifestV2 {
        SubagentTeamPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(SubagentTeamPlugin)
    }
}

fn build_spawn_tool_reply(sid: &str, role_label: &str, res: &Value) -> Value {
    let mut reply = json!({
        "output": serde_json::to_string_pretty(res).unwrap_or_default()
    });
    let Some(child_id) = res
        .get("child_session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return reply;
    };
    let path = res.get("path").and_then(Value::as_str).unwrap_or("");
    let preset_id = res
        .get("preset_id")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let ev = SessionEventPayload::SubagentCatalogAdded {
        entry: SubagentCatalogEntry {
            child_session_id: child_id.to_string(),
            parent_session_id: sid.to_string(),
            name: if path.is_empty() {
                role_label.to_string()
            } else {
                path.to_string()
            },
            mode: preset_id.to_string(),
            label: format!("{role_label} ({preset_id})"),
        },
    };
    if let Ok(ev_val) = serde_json::to_value(&ev) {
        reply["session_events"] = Value::Array(vec![ev_val]);
    }
    reply
}
