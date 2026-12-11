//! Zero-privilege `agistack.workflows` plugin:
//! Manages declarative multi-step workflows, handles `workflows.{mount,unmount}_dir`,
//! enforces platform-superadmin gating for global workflow registration, authorizes
//! session ownership on execution, and executes workflow steps over `HostEventBus`.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_contracts::RunWorkflowRequest;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_SEND, TOPIC_WORKFLOWS_MOUNT_DIR,
    TOPIC_WORKFLOWS_UNMOUNT_DIR, TOPIC_WORKSPACE_RELOAD, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_harness::{
    StatePersistencePort, WorkflowDefinition, WorkflowExecutorPort, WorkflowService,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventSubscribeSpec, PluginDependencySpec,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PrincipalContext,
    RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::agent_runtime_auth::authorize_session_via_bus;

pub const WORKFLOWS_PLUGIN_ID: &str = "agistack.workflows";

struct EventBusWorkflowExecutor {
    host: ScopedHostApi,
    principal: PrincipalContext,
}

#[async_trait]
impl WorkflowExecutorPort for EventBusWorkflowExecutor {
    async fn run_agent_prompt(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> agistack_core::ports::CoreResult<String> {
        let res = self
            .host
            .events_request(
                &self.principal,
                TOPIC_AGENT_CMD_SEND,
                json!({
                    "session_id": session_id,
                    "message": prompt,
                    "preset_id": preset_id,
                }),
            )
            .await
            .map_err(|e| agistack_core::ports::CoreError::Tool(e.to_string()))?;
        Ok(res
            .get("final_text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }

    async fn run_ptc_script(
        &self,
        session_id: &str,
        program_id: &str,
        source: &str,
        allowed_tools: &[String],
    ) -> agistack_core::ports::CoreResult<String> {
        let res = self
            .host
            .events_request(
                &self.principal,
                tool_invoke_topic("run_code"),
                json!({
                    "session_id": session_id,
                    "arguments": {
                        "program_id": program_id,
                        "source": source,
                        "allowed_tools": allowed_tools,
                    }
                }),
            )
            .await
            .map_err(|e| agistack_core::ports::CoreError::Tool(e.to_string()))?;
        Ok(res
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }

    fn request_gate_approval(&self, _session_id: &str, gate_id: &str, _prompt: &str) -> String {
        format!(
            "wf-gate-{gate_id}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        )
    }
}

pub struct WorkflowsPlugin {
    service: WorkflowService,
}

impl WorkflowsPlugin {
    pub fn new(
        workspace_root: PathBuf,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        let service = WorkflowService::discover(&workspace_root);
        if let Some(store) = persistence {
            let _ = service.attach_persistence(store);
        }
        Self { service }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            WORKFLOWS_PLUGIN_ID,
            "Declarative Workflows",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Discover, register, and run multi-step YAML workflows over the Host Event Bus.".into();
        m.category = "automation".into();
        m.provides = vec!["capability:workflows".into()];
        m.dependencies = vec![
            PluginDependencySpec {
                target: "capability:agent-runtime".into(),
                version_range: None,
                optional: false,
            },
            PluginDependencySpec {
                target: "capability:ptc-wasm".into(),
                version_range: None,
                optional: true,
            },
            PluginDependencySpec {
                target: "capability:dev-workspace".into(),
                version_range: None,
                optional: true,
            },
        ];
        m.permissions.required = vec![
            format!("event:handle:{TOPIC_WORKFLOWS_MOUNT_DIR}"),
            format!("event:handle:{TOPIC_WORKFLOWS_UNMOUNT_DIR}"),
            format!("event:subscribe:{TOPIC_WORKSPACE_SWITCHED}"),
            format!("event:subscribe:{TOPIC_WORKSPACE_RELOAD}"),
            format!("event:request:{TOPIC_AGENT_CMD_AUTHORIZE}"),
            format!("event:request:{TOPIC_AGENT_CMD_SEND}"),
            format!("event:request:{}", tool_invoke_topic("run_code")),
            "route:register:/workflows*".into(),
        ];
        m.permissions.declares = vec![
            DeclaredPermission {
                id: format!("{WORKFLOWS_PLUGIN_ID}:read"),
                description: "List available declarative workflows".into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            DeclaredPermission {
                id: format!("{WORKFLOWS_PLUGIN_ID}:write"),
                description: "Register or execute declarative workflows".into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            },
        ];
        m.events.subscribes = vec![
            EventSubscribeSpec {
                topic: TOPIC_WORKSPACE_SWITCHED.into(),
                description: "Re-discover workspace workflows".into(),
            },
            EventSubscribeSpec {
                topic: TOPIC_WORKSPACE_RELOAD.into(),
                description: "Reload workflows".into(),
            },
        ];
        m.events.handles = vec![
            EventHandleSpec {
                topic: TOPIC_WORKFLOWS_MOUNT_DIR.into(),
                description: "Mount plugin workflow directory".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: TOPIC_WORKFLOWS_UNMOUNT_DIR.into(),
                description: "Unmount plugin workflow directory".into(),
                input_schema: None,
                output_schema: None,
            },
        ];
        m.routes = vec![
            PluginRouteSpec {
                method: "GET".into(),
                path: "/workflows".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{WORKFLOWS_PLUGIN_ID}:read")),
                description: "List available workflows".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/workflows".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{WORKFLOWS_PLUGIN_ID}:write")),
                description: "Register a workflow definition".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/workflows/{id}/run".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{WORKFLOWS_PLUGIN_ID}:write")),
                description: "Execute a workflow via Host Event Bus".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for WorkflowsPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let svc = self.service.clone();
            host.events_handle(
                TOPIC_WORKFLOWS_MOUNT_DIR,
                Arc::new(move |env| {
                    let s = svc.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        let dir = env
                            .payload
                            .get("dir")
                            .and_then(Value::as_str)
                            .ok_or_else(|| RuntimeError::Other("missing dir".into()))?;
                        s.register_plugin_dir(pid, PathBuf::from(dir));
                        Ok(json!({ "mounted": true, "workflows_count": s.list().len() }))
                    })
                }),
            )?;
        }
        {
            let svc = self.service.clone();
            host.events_handle(
                TOPIC_WORKFLOWS_UNMOUNT_DIR,
                Arc::new(move |env| {
                    let s = svc.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        s.unregister_plugin_dir(pid);
                        Ok(json!({ "unmounted": true }))
                    })
                }),
            )?;
        }
        for topic in [TOPIC_WORKSPACE_SWITCHED, TOPIC_WORKSPACE_RELOAD] {
            let svc = self.service.clone();
            host.events_subscribe(
                topic,
                "*",
                Arc::new(move |env| {
                    let s = svc.clone();
                    Box::pin(async move {
                        let roots = super::dev_workspace_registry::event_roots(&env);
                        if !roots.is_empty() {
                            s.set_workspace_roots(&roots);
                        }
                    })
                }),
            )?;
        }

        {
            let svc = self.service.clone();
            host.routes_register(
                "GET",
                "/workflows",
                route_handler(move |_req| {
                    let s = svc.clone();
                    async move { PluginHttpResponse::ok_json(&s.list()) }
                }),
            )?;
        }
        {
            let svc = self.service.clone();
            host.routes_register(
                "POST",
                "/workflows",
                route_handler(move |req| {
                    let s = svc.clone();
                    async move {
                        if !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: platform superadmin required to register global workflows",
                            );
                        }
                        let def: WorkflowDefinition = match req.json_body() {
                            Ok(d) => d,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        s.register(def.clone());
                        PluginHttpResponse::ok_json(&def)
                    }
                }),
            )?;
        }
        {
            let svc = self.service.clone();
            let host_c = host.clone();
            host.routes_register(
                "POST",
                "/workflows/{id}/run",
                route_handler(move |req| {
                    let s = svc.clone();
                    let h = host_c.clone();
                    async move {
                        let id = req.param("id").unwrap_or("").to_string();
                        let body: RunWorkflowRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let sid = match body.session_id {
                            Some(raw) => {
                                if let Err(resp) =
                                    authorize_session_via_bus(&h, &req.principal, &raw).await
                                {
                                    return resp;
                                }
                                raw
                            }
                            None => {
                                let generated =
                                    format!("wf-{}-{}", id, uuid::Uuid::new_v4().simple());
                                if let Err(err) = h
                                    .events_request(
                                        &req.principal,
                                        TOPIC_AGENT_CMD_AUTHORIZE,
                                        json!({
                                            "session_id": generated,
                                            "create_if_missing": true
                                        }),
                                    )
                                    .await
                                {
                                    return match err {
                                        RuntimeError::PermissionDenied { reason, .. } => {
                                            PluginHttpResponse::error(403, reason)
                                        }
                                        other => PluginHttpResponse::error(503, other.to_string()),
                                    };
                                }
                                generated
                            }
                        };
                        let exec = EventBusWorkflowExecutor {
                            host: h,
                            principal: req.principal,
                        };
                        match s.run(&id, &sid, &exec).await {
                            Ok(run) => PluginHttpResponse::ok_json(&run),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub struct WorkflowsFactory {
    workspace_roots: Vec<PathBuf>,
    persistence: Option<Arc<dyn StatePersistencePort>>,
}

impl WorkflowsFactory {
    #[cfg(test)]
    pub fn new(
        workspace_root: PathBuf,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        Self::new_multi(vec![workspace_root], persistence)
    }

    pub fn new_multi(
        workspace_roots: Vec<PathBuf>,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        Self {
            workspace_roots,
            persistence,
        }
    }
}

impl PluginFactory for WorkflowsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        WorkflowsPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let primary = self
            .workspace_roots
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let plugin = WorkflowsPlugin::new(primary, self.persistence.clone());
        if self.workspace_roots.len() > 1 {
            plugin.service.set_workspace_roots(&self.workspace_roots);
        }
        Arc::new(plugin)
    }
}
