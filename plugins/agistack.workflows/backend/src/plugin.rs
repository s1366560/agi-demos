//! Zero-privilege `agistack.workflows` plugin:
//! Manages declarative multi-step workflows, handles `workflows.{mount,unmount}_dir`,
//! enforces platform-superadmin gating for global workflow registration, authorizes
//! session ownership on execution, and executes workflow steps over `HostEventBus`.

use agistack_dev_workspace_contracts::WorkspaceAccess;
use agistack_plugin_sdk::native::{
    package_dir, package_owner, route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2,
    PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::path::PathBuf;
use std::sync::Arc;

use crate::{WorkflowDefinition, WorkflowExecutorPort, WorkflowService, WorkflowStore};
use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_AGENT_CMD_SEND};
use agistack_workflows_contracts::{RunWorkflowRequest, WorkflowSummaryDto};
use agistack_workflows_contracts::{TOPIC_WORKFLOWS_MOUNT_DIR, TOPIC_WORKFLOWS_UNMOUNT_DIR};
use async_trait::async_trait;
use serde_json::json;

pub const WORKFLOWS_PLUGIN_ID: &str = "agistack.workflows";

fn summary(def: WorkflowDefinition) -> WorkflowSummaryDto {
    WorkflowSummaryDto {
        id: def.id,
        name: def.name,
        description: def.description,
        step_count: def.steps.len(),
        steps: def.steps.iter().map(|step| json!(step)).collect(),
    }
}

fn ptc_step_output(res: &serde_json::Value) -> agistack_core::ports::CoreResult<String> {
    res.get("output")
        .filter(|_| res["is_error"] != true)
        .map(|value| match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .ok_or_else(|| {
            agistack_core::ports::CoreError::Tool("missing or failed program result".into())
        })
}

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
        use agistack_core::ports::CoreError;
        match res["reason"].as_str() {
            Some("completed") if res["session_id"] == session_id => res["final_text"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| CoreError::Tool("missing agent result".into())),
            Some("error")
                if res["session_id"] == session_id && res["retry_without_effect"] == true =>
            {
                Err(CoreError::ToolRejected(
                    "model timeout before dispatch".into(),
                ))
            }
            Some("aborted") => Err(CoreError::Cancelled("agent turn aborted".into())),
            _ => Err(CoreError::Tool("agent turn did not complete".into())),
        }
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
        ptc_step_output(&res)
    }

    fn request_gate_approval(&self, _session_id: &str, gate_id: &str, _prompt: &str) -> String {
        format!("wf-gate-{gate_id}-{}", uuid::Uuid::new_v4().simple())
    }
}

pub struct WorkflowsPlugin {
    access: Arc<dyn WorkspaceAccess>,
    service: WorkflowService,
    persistence: Option<Arc<dyn WorkflowStore>>,
}

impl WorkflowsPlugin {
    pub fn new(
        workspace_root: PathBuf,
        access: Arc<dyn WorkspaceAccess>,
        persistence: Option<Arc<dyn WorkflowStore>>,
    ) -> Self {
        let service = WorkflowService::discover(&workspace_root);
        Self {
            service,
            access,
            persistence,
        }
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
        if let Some(store) = &self.persistence {
            self.service
                .attach_persistence(Arc::clone(store))
                .map_err(|_| RuntimeError::Other("workflow restore failed".into()))?;
        }
        {
            let svc = self.service.clone();
            host.events_handle(
                TOPIC_WORKFLOWS_MOUNT_DIR,
                Arc::new(move |env| {
                    let s = svc.clone();
                    Box::pin(async move {
                        let pid = package_owner(&env)?;
                        s.register_plugin_dir(pid, package_dir(&env)?);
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
                        s.unregister_plugin_dir(package_owner(&env)?);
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
                        if req.query_param("legacy") == Some("1") {
                            if !req.principal.is_platform_superadmin() {
                                return PluginHttpResponse::error(
                                    403,
                                    "legacy export requires platform administrator",
                                );
                            }
                            let raw = match h
                                .storage_get(&req.principal.tenant_id, "registered_workflows:v1")
                                .await
                            {
                                Ok(Some(raw)) => raw,
                                Ok(None) => return PluginHttpResponse::ok_json(&json!([])),
                                Err(_) => {
                                    return PluginHttpResponse::error(
                                        503,
                                        "legacy storage unavailable",
                                    )
                                }
                            };
                            let Ok(definitions) = serde_json::from_value::<
                                std::collections::BTreeMap<String, WorkflowDefinition>,
                            >(raw) else {
                                return PluginHttpResponse::error(503, "invalid legacy workflows");
                            };
                            return PluginHttpResponse::ok_json(
                                &definitions.into_values().map(summary).collect::<Vec<_>>(),
                            )
                            .with_header("Cache-Control", "no-store");
                        }
                        if let Some(sid) = req.query_param("session_id") {
                            match access
                                .session_roots(&h, s.workspace_roots(), &req.principal, sid, false)
                                .await
                            {
                                Ok(roots) => PluginHttpResponse::ok_json(
                                    &s.scoped_definitions(&roots)
                                        .into_iter()
                                        .map(summary)
                                        .collect::<Vec<_>>(),
                                ),
                                Err(resp) => resp,
                            }
                        } else {
                            let definitions = if req.principal.is_platform_superadmin() {
                                s.list()
                            } else {
                                s.scoped_definitions(&[])
                            };
                            PluginHttpResponse::ok_json(
                                &definitions.into_iter().map(summary).collect::<Vec<_>>(),
                            )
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
                        if s.save_definition(def.clone()).is_err() {
                            return PluginHttpResponse::error(503,"workflow persistence unavailable");
                        }
                        PluginHttpResponse::ok_json(&summary(def))
                    }
                }),
            )?;
        }
        {
            let svc = self.service.clone();
            let host_c = host.clone();
            let access = self.access.clone();
            let durable = host.journal("agistack.workflows:write").is_ok();
            host.routes_register_with_journal(
                "POST",
                "/workflows/{id}/run",
                move |req, journal| {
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
                        if (create && (body.decision.is_some() || body.resume_run_id.is_some()))
                            || (body.decision.is_some() && body.resume_run_id.is_some())
                        {
                            return PluginHttpResponse::error(
                                400,
                                "provide session_id and one continuation",
                            );
                        }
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
                        let owner = (&*exec.principal.tenant_id, &*exec.principal.user_id);
                        let s = match journal {
                            Ok(journal) => {
                                let id = body
                                    .resume_run_id
                                    .as_deref()
                                    .or_else(|| body.decision.as_ref().map(|d| d.run_id.as_str()));
                                let identity = exec
                                    .host
                                    .events_request(
                                        &exec.principal,
                                        agistack_agent_runtime_contracts::TOPIC_AGENT_CMD_AUTHORIZE,
                                        json!({"session_id":sid}),
                                    )
                                    .await
                                    .ok()
                                    .and_then(|reply| {
                                        reply["session_identity"].as_str().map(str::to_owned)
                                    });
                                let Some(identity) = identity else {
                                    return PluginHttpResponse::error(409, "session unavailable");
                                };
                                match s.for_request(journal, owner, identity, id).await {
                                    Ok(scoped) => scoped,
                                    Err(_) => {
                                        return PluginHttpResponse::error(
                                            409,
                                            "workflow checkpoint unavailable",
                                        )
                                    }
                                }
                            }
                            Err(_) if durable => {
                                return PluginHttpResponse::error(
                                    403,
                                    "workflow journal unavailable",
                                )
                            }
                            Err(_) => s,
                        };
                        let result = if let Some(run_id) = &body.resume_run_id {
                            s.resume_as(&id, &sid, &roots, owner, run_id, &exec).await
                        } else {
                            s.run_as(&id, &sid, &roots, owner, body.decision.as_ref(), &exec)
                                .await
                        };
                        match result {
                            Ok(run) => PluginHttpResponse::ok_json(&run),
                            Err(_) if body.decision.is_some() || body.resume_run_id.is_some() => {
                                PluginHttpResponse::error(
                                    409,
                                    "workflow continuation unavailable or stale",
                                )
                            }
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                },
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
    fn legacy_guest_contract(
        &self,
        _profile: &str,
        base_version: &str,
    ) -> Option<PluginManifestV2> {
        if !matches!(base_version, "0.2.1" | "0.2.2") {
            return None;
        }
        let mut old = self.guest_contract();
        old.permissions
            .required
            .retain(|cap| cap != "storage:journal:self");
        Some(old)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(WorkflowsPlugin::new(
            self.workspace_root.clone(),
            self.access.clone(),
            self.persistence.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ptc_results_distinguish_json_null_from_absent_or_failed_output() {
        for value in [
            json!({"ok":true}),
            json!([1, 2]),
            json!(42),
            json!(false),
            json!(null),
        ] {
            let text = ptc_step_output(&json!({"output":value})).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                value
            );
        }
        assert_eq!(ptc_step_output(&json!({"output":"raw"})).unwrap(), "raw");
        assert!(ptc_step_output(&json!({})).is_err());
        assert!(ptc_step_output(&json!({"output":{},"is_error":true})).is_err());
    }
}
