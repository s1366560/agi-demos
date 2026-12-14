//! Zero-privilege `agistack.deliverables` plugin:
//! Git workspace diff/revert inspector and structured agent deliverable cards.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_contracts::RevertFileRequest;
use agistack_core::ports::ToolHost;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_SESSION_DELETED, TOPIC_TOOLS_CATALOG,
    TOPIC_WORKSPACE_SWITCHED,
};
use agistack_harness::{
    DeliverablesService, DeliverablesTools, StatePersistencePort, WorkspaceChangesService,
    PRESENT_DELIVERABLE_TOOL,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventInterceptSpec, EventSubscribeSpec,
    PluginDependencySpec, PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind,
    PluginUiCommandSpec, PluginUiRenderer, PluginUiViewChrome, PluginUiViewSpec, RouteAuthMode,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::agent_runtime::AGENT_RUNTIME_PLUGIN_ID;
use super::agent_runtime_auth::{authorize_session_via_bus, normalize_tenant_id};

pub const DELIVERABLES_PLUGIN_ID: &str = "agistack.deliverables";

pub struct DeliverablesPlugin {
    deliverables: DeliverablesService,
    changes: Arc<RwLock<(WorkspaceChangesService, Option<u32>)>>,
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
            changes: Arc::new(RwLock::new((
                WorkspaceChangesService::new(workspace_root),
                None,
            ))),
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
        m.dependencies = vec![
            PluginDependencySpec {
                target: "capability:agent-runtime".into(),
                version_range: None,
                optional: false,
            },
            PluginDependencySpec {
                target: "capability:dev-workspace".into(),
                version_range: None,
                optional: true,
            },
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
            chrome: PluginUiViewChrome::Standard,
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
        super::workspace_sync::declare(&mut m);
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

        let changes = Arc::clone(&self.changes);
        super::workspace_sync::bind(host, move |roots, revision| {
            if let Ok(mut g) = changes.write() {
                g.0.set_workspace_roots(roots);
                g.1 = Some(revision);
            }
        })
        .await?;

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
                        let Ok(guard) = ch.read() else {
                            return PluginHttpResponse::error(500, "changes lock poisoned");
                        };
                        let (svc, revision) = &*guard;
                        if svc.workspace_roots().is_empty() {
                            return PluginHttpResponse::error(503, "workspace unavailable");
                        }
                        match svc.list_changes() {
                            Ok(mut list) => {
                                for item in &mut list {
                                    item.revision = *revision;
                                }
                                PluginHttpResponse::ok_json(&list)
                            }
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
                        let body: RevertFileRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let path = body.path.as_str();
                        let folder_root = body.folder_root.as_deref();
                        let Ok(guard) = ch.read() else {
                            return PluginHttpResponse::error(500, "changes lock poisoned");
                        };
                        let (svc, revision) = &*guard;
                        if body.revision.is_some() && body.revision != *revision {
                            return PluginHttpResponse::error(409, "workspace revision changed");
                        }
                        if svc.workspace_roots().is_empty() {
                            return PluginHttpResponse::error(503, "workspace unavailable");
                        }
                        match svc.revert_file_in_folder(path, folder_root) {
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
            workspace_root: super::dev_workspace_registry::canonicalize_or_keep(&workspace_root),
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
