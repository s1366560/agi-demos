//! Zero-privilege `agistack.workflows` plugin:
//! Manages declarative multi-step workflows, handles `workflows.{mount,unmount}_dir`,
//! enforces platform-superadmin gating for global workflow registration, authorizes
//! session ownership on execution, and executes workflow steps over `HostEventBus`.

use agistack_dev_workspace_contracts::WorkspaceAccess;
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::path::PathBuf;
use std::sync::Arc;

use crate::{WorkflowDefinition, WorkflowExecutorPort, WorkflowService, WorkflowStore};
use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_AGENT_CMD_SEND};
use agistack_workflows_contracts::RunWorkflowRequest;
use agistack_workflows_contracts::{TOPIC_WORKFLOWS_MOUNT_DIR, TOPIC_WORKFLOWS_UNMOUNT_DIR};
use async_trait::async_trait;
use serde_json::{json, Value};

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
    access: Arc<dyn WorkspaceAccess>,
    service: WorkflowService,
}

impl WorkflowsPlugin {
    pub fn new(
        workspace_root: PathBuf,
        access: Arc<dyn WorkspaceAccess>,
        persistence: Option<Arc<dyn WorkflowStore>>,
    ) -> Self {
        let service = WorkflowService::discover(&workspace_root);
        if let Some(store) = persistence {
            let _ = service.attach_persistence(store);
        }
        Self { service, access }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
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
        let service = self.service.clone();
        self.access
            .subscribe(
                host,
                Arc::new(move |roots, _| {
                    service.set_workspace_roots(&roots);
                }),
            )
            .await?;

        {
            let svc = self.service.clone();
            let api = host.clone();
            let access = self.access.clone();
            host.routes_register(
                "GET",
                "/workflows",
                route_handler(move |req| {
                    let s = svc.clone();
                    let access = access.clone();
                    let h = api.clone();
                    async move {
                        if let Some(sid) = req.query_param("session_id") {
                            match access
                                .session_roots(&h, s.workspace_roots(), &req.principal, sid, false)
                                .await
                            {
                                Ok(roots) => {
                                    PluginHttpResponse::ok_json(&s.scoped_definitions(&roots))
                                }
                                Err(resp) => resp,
                            }
                        } else {
                            PluginHttpResponse::ok_json(&s.list())
                        }
                    }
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
            let access = self.access.clone();
            host.routes_register(
                "POST",
                "/workflows/{id}/run",
                route_handler(move |req| {
                    let s = svc.clone();
                    let access = access.clone();
                    let h = host_c.clone();
                    async move {
                        let id = req.param("id").unwrap_or("").to_string();
                        let body: RunWorkflowRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let create = body.session_id.is_none();
                        let sid = body.session_id.unwrap_or_else(|| {
                            format!("wf-{}-{}", id, uuid::Uuid::new_v4().simple())
                        });
                        let roots = match access
                            .session_roots(&h, s.workspace_roots(), &req.principal, &sid, create)
                            .await
                        {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        let exec = EventBusWorkflowExecutor {
                            host: h,
                            principal: req.principal,
                        };
                        match s.run_scoped(&id, &sid, &roots, &exec).await {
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
    access: Arc<dyn WorkspaceAccess>,
    workspace_root: PathBuf,
    persistence: Option<Arc<dyn WorkflowStore>>,
}

impl WorkflowsFactory {
    pub fn new(
        workspace_root: PathBuf,
        access: Arc<dyn WorkspaceAccess>,
        persistence: Option<Arc<dyn WorkflowStore>>,
    ) -> Self {
        Self {
            workspace_root,
            access,
            persistence,
        }
    }
}

impl PluginFactory for WorkflowsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        WorkflowsPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(WorkflowsPlugin::new(
            self.workspace_root.clone(),
            self.access.clone(),
            self.persistence.clone(),
        ))
    }
}
