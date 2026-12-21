//! Zero-privilege `agistack.workflows` plugin:
//! Manages declarative multi-step workflows, handles `workflows.{mount,unmount}_dir`,
//! enforces platform-superadmin gating for global workflow registration, authorizes
//! session ownership on execution, and executes workflow steps over `HostEventBus`.

use agistack_core::ports::session_document::{SessionDocumentError, SessionDocumentPort};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_dev_workspace_contracts::WorkspaceAccess;
use agistack_plugin_sdk::native::{
    package_dir, package_owner, route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2,
    PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::path::PathBuf;
use std::sync::Arc;

use crate::{WorkflowDefinition, WorkflowExecutorPort, WorkflowService, WorkflowStore};
use agistack_agent_runtime_contracts::{
    authorize_session_via_bus, tool_invoke_topic, TOPIC_AGENT_CMD_SEND,
};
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

fn agent_step_payload(
    session_id: &str,
    prompt: &str,
    preset_id: Option<&str>,
) -> serde_json::Value {
    // The route already creates or authorizes the session. A later step
    // must stop if it disappears during an approval or a preceding step.
    json!({
        "session_id": session_id,
        "require_existing": true,
        "message": prompt,
        "preset_id": preset_id,
    })
}

#[derive(Clone)]
struct CloudDocuments {
    project: String,
    store: Arc<dyn SessionDocumentPort>,
}

struct BoundSession {
    docs: CloudDocuments,
    tenant: String,
    generation: i64,
}

impl CloudDocuments {
    async fn bind(
        self,
        host: &ScopedHostApi,
        caller: &PrincipalContext,
        sid: &str,
    ) -> Result<BoundSession, PluginHttpResponse> {
        // A platform administrator may be acting in another tenant.
        let tenant = authorize_session_via_bus(host, caller, sid).await?;
        let snapshot = self.store.read(&tenant, sid).await.map_err(|error| {
            let status = match error {
                SessionDocumentError::Forbidden => 403,
                SessionDocumentError::NotFound => 404,
                SessionDocumentError::Conflict => 409,
                SessionDocumentError::Unavailable => 503,
            };
            PluginHttpResponse::error(status, error.to_string())
        })?;
        Ok(BoundSession {
            docs: self,
            tenant,
            generation: snapshot.revision.generation,
        })
    }
}

struct EventBusWorkflowExecutor {
    session_identity: Option<String>,
    intervention: Option<agistack_workflows_contracts::WorkflowIntervention>,
    session: Option<BoundSession>,
    host: ScopedHostApi,
    principal: PrincipalContext,
}

impl EventBusWorkflowExecutor {
    async fn scoped_service(
        &self,
        service: WorkflowService,
        journal: RuntimeResult<agistack_plugin_sdk::native::journal::ScopedJournal>,
        durable: bool,
        sid: &str,
        id: Option<&str>,
        call: Option<&str>,
    ) -> Result<WorkflowService, PluginHttpResponse> {
        let journal = match journal {
            Ok(j) if j.shared_scheduling() => j,
            Err(_) if durable => {
                return Err(PluginHttpResponse::error(
                    403,
                    "workflow journal unavailable",
                ))
            }
            _ => return Ok(service),
        };
        let identity = self
            .host
            .events_request(
                &self.principal,
                agistack_agent_runtime_contracts::TOPIC_AGENT_CMD_AUTHORIZE,
                json!({"session_id":sid}),
            )
            .await
            .ok()
            .and_then(|v| v["session_identity"].as_str().map(str::to_owned))
            .ok_or_else(|| PluginHttpResponse::error(409, "workflow session unavailable"))?;
        service
            .for_request(journal, self.identity(), identity, id, call)
            .await
            .map_err(|_| PluginHttpResponse::error(409, "workflow checkpoint unavailable"))
    }

    fn identity(&self) -> crate::service::RunIdentity<'_> {
        crate::service::RunIdentity {
            caller: (&self.principal.tenant_id, &self.principal.user_id),
            instance: self.session.as_ref().map(|session| {
                (
                    session.tenant.as_str(),
                    session.docs.project.as_str(),
                    session.generation,
                )
            }),
        }
    }

    async fn verify_session(&self, sid: &str) -> agistack_core::ports::CoreResult<()> {
        use agistack_core::ports::CoreError;
        if let Some(session) = &self.session {
            let current = session
                .docs
                .store
                .read(&session.tenant, sid)
                .await
                .map_err(|_| CoreError::Tool("workflow session unavailable".into()))?;
            if current.revision.generation != session.generation {
                return Err(CoreError::Tool("workflow session changed".into()));
            }
        }
        Ok(())
    }
}

#[async_trait]
impl WorkflowExecutorPort for EventBusWorkflowExecutor {
    fn tracks_operations(&self) -> bool {
        self.session_identity.is_some()
    }
    fn intervention(&self) -> Option<&agistack_workflows_contracts::WorkflowIntervention> {
        self.intervention.as_ref()
    }
    async fn agent_operation(
        &self,
        mut command: serde_json::Value,
    ) -> CoreResult<serde_json::Value> {
        let invalid = || CoreError::Storage("workflow operation unavailable".into());
        let sid = command["session_id"].as_str().ok_or_else(invalid)?;
        self.verify_session(sid).await?;
        command["expected_session_identity"] =
            json!(self.session_identity.as_ref().ok_or_else(invalid)?);
        self.host
            .events_request_to(
                &self.principal,
                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                TOPIC_AGENT_CMD_SEND,
                command,
            )
            .await
            .map_err(|_| invalid())
    }

    async fn policy(
        &self,
        artifact: &str,
        operation: &str,
        input: serde_json::Value,
    ) -> CoreResult<serde_json::Value> {
        self.host
            .pinned_policy(&self.principal, artifact, operation, input)
            .await
            .map_err(|_| CoreError::Storage("workflow policy unavailable".into()))
    }

    async fn run_agent_prompt(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> agistack_core::ports::CoreResult<String> {
        self.verify_session(session_id).await?;
        let res = self
            .host
            .events_request(
                &self.principal,
                TOPIC_AGENT_CMD_SEND,
                agent_step_payload(session_id, prompt, preset_id),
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
        self.verify_session(session_id).await?;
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
    documents: Option<CloudDocuments>,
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
            documents: None,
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
            let documents = self.documents.clone();
            let durable = host
                .journal("agistack.workflows:read")
                .is_ok_and(|j| j.shared_scheduling());
            host.routes_register_with_journal("GET", "/workflows", move |req, journal| {
                let s = svc.clone();
                let access = access.clone();
                let h = api.clone();
                let documents = documents.clone();
                async move {
                    let id = req.query_param("run_id");
                    if id.is_some() || req.query_param("view") == Some("attention") {
                        let Some(sid) = req.query_param("session_id") else {
                            return PluginHttpResponse::error(400, "session_id required");
                        };
                        let roots = match access
                            .session_roots(&h, s.workspace_roots(), &req.principal, sid, false)
                            .await
                        {
                            Ok(roots) => roots,
                            Err(response) => return response,
                        };
                        let session = match documents {
                            Some(docs) => match docs.bind(&h, &req.principal, sid).await {
                                Ok(bound) => Some(bound),
                                Err(response) => return response,
                            },
                            None => None,
                        };
                        let exec = EventBusWorkflowExecutor {
                            intervention: None,
                            session_identity: None,
                            session,
                            host: h,
                            principal: req.principal.clone(),
                        };
                        let s = match exec
                            .scoped_service(s, journal, durable, sid, id, None)
                            .await
                        {
                            Ok(s) => s,
                            Err(resp) => return resp,
                        };
                        let Some(id) = id else {
                            let issues = s.attention(sid, &roots, exec.identity()).await;
                            if exec.verify_session(sid).await.is_err() {
                                return PluginHttpResponse::error(409, "workflow session changed");
                            }
                            return match issues {
                                Ok(items) => PluginHttpResponse::ok_json(&items)
                                    .with_header("Cache-Control", "no-store"),
                                Err(_) => {
                                    PluginHttpResponse::error(503, "workflow storage unavailable")
                                }
                            };
                        };
                        return match s.inspect(sid, &roots, exec.identity(), id) {
                            Ok(result) => PluginHttpResponse::ok_json(&result)
                                .with_header("Cache-Control", "no-store"),
                            Err(CoreError::Storage(_)) => {
                                PluginHttpResponse::error(503, "workflow storage unavailable")
                            }
                            Err(_) => PluginHttpResponse::error(404, "workflow run unavailable"),
                        };
                    }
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
                                return PluginHttpResponse::error(503, "legacy storage unavailable")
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
            })?;
        }
        {
            let svc = self.service.clone();
            let api = host.clone();
            host.routes_register(
                "POST",
                "/workflows",
                route_handler(move |req| {
                    let s = svc.clone();
                    let h=api.clone();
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
                        if h.has_stream_policy() && !h.is_current() {
                            return PluginHttpResponse::error(409,"workflow version changed");
                        }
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
            let documents = self.documents.clone();
            let durable = host
                .journal("agistack.workflows:write")
                .is_ok_and(|j| j.shared_scheduling());
            host.routes_register_with_journal(
                "POST",
                "/workflows/{id}/run",
                move |req, journal| {
                    let s = svc.clone();
                    let access = access.clone();
                    let h = host_c.clone();
                    let documents = documents.clone();
                    async move {
                        let id = req.param("id").unwrap_or("").to_string();
                        let body: RunWorkflowRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        if body.intervention.is_some()
                            && (body.resume_run_id.is_none() || req.body.len() > 32 * 1024)
                        {
                            return PluginHttpResponse::error(400, "invalid workflow intervention");
                        }
                        let create = body.session_id.is_none();
                        if (create && (body.decision.is_some() || body.resume_run_id.is_some()))
                            || (body.decision.is_some() && body.resume_run_id.is_some())
                        {
                            return PluginHttpResponse::error(
                                400,
                                "provide session_id and one continuation",
                            );
                        }
                        let sid = body.session_id.clone().unwrap_or_else(|| {
                            format!("wf-{}-{}", id, uuid::Uuid::new_v4().simple())
                        });
                        let roots = match access
                            .session_roots(&h, s.workspace_roots(), &req.principal, &sid, create)
                            .await
                        {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        let session = match documents {
                            Some(docs) => match docs.bind(&h, &req.principal, &sid).await {
                                Ok(bound) => Some(bound),
                                Err(response) => return response,
                            },
                            None => None,
                        };
                        let session_identity = if h.journal("agistack.workflows:write").is_ok() {
                            let answer = h
                                .events_request_to(
                                    &req.principal,
                                    agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                                    agistack_agent_runtime_contracts::TOPIC_AGENT_CMD_AUTHORIZE,
                                    json!({"session_id":sid}),
                                )
                                .await;
                            let Some(identity) = answer
                                .ok()
                                .filter(|v| {
                                    v["session_id"] == sid
                                        && v["tenant_id"] == req.principal.tenant_id
                                })
                                .and_then(|v| v["session_identity"].as_str().map(str::to_owned))
                            else {
                                return PluginHttpResponse::error(
                                    409,
                                    "workflow session unavailable",
                                );
                            };
                            Some(identity)
                        } else {
                            None
                        };
                        let exec = EventBusWorkflowExecutor {
                            intervention: body.intervention.clone(),
                            session_identity,
                            session,
                            host: h,
                            principal: req.principal,
                        };
                        let resume_id = body.resume_run_id.as_deref();
                        let run_id =
                            resume_id.or_else(|| body.decision.as_ref().map(|d| d.run_id.as_str()));
                        let call = body.decision.as_ref().map(|d| d.approval_call_id.as_str());
                        let s = match exec
                            .scoped_service(s, journal, durable, &sid, run_id, call)
                            .await
                        {
                            Ok(s) => s,
                            Err(resp) => return resp,
                        };
                        let decision = body.decision.is_some() || resume_id.is_some();
                        let result = if exec.host.has_stream_policy() {
                            let Ok(_admission) = (!decision)
                                .then(|| exec.host.admit_policy_run())
                                .transpose()
                            else {
                                return PluginHttpResponse::error(409, "workflow version changed");
                            };
                            let Some(artifact) = exec.host.policy_artifact() else {
                                return PluginHttpResponse::error(
                                    503,
                                    "workflow policy unavailable",
                                );
                            };
                            s.run_signed(
                                (&id, &sid),
                                &roots,
                                exec.identity(),
                                body,
                                artifact,
                                &exec,
                            )
                            .await
                        } else if body.input.is_some() {
                            return PluginHttpResponse::error(
                                400,
                                "workflow inputs require a signed policy",
                            );
                        } else if let Some(run_id) = resume_id {
                            s.resume_as(&id, &sid, &roots, exec.identity(), run_id, &exec)
                                .await
                        } else {
                            s.run_as(
                                &id,
                                &sid,
                                &roots,
                                exec.identity(),
                                body.decision.as_ref(),
                                &exec,
                            )
                            .await
                        };
                        match result {
                            Ok(run) => PluginHttpResponse::ok_json(&run),
                            Err(agistack_core::ports::CoreError::Storage(_)) => {
                                PluginHttpResponse::error(503, "workflow persistence unavailable")
                            }
                            Err(_) if decision => {
                                PluginHttpResponse::error(409, "approval unavailable or stale")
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
    memory: Option<WorkflowService>,
    documents: Option<CloudDocuments>,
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
            memory: persistence
                .is_none()
                .then(|| WorkflowService::discover(&workspace_root)),
            documents: None,
            workspace_root,
            access,
            persistence,
        }
    }

    pub fn with_session_documents(
        mut self,
        project: String,
        store: Arc<dyn SessionDocumentPort>,
    ) -> Self {
        self.documents = Some(CloudDocuments { project, store });
        self
    }
}

impl PluginFactory for WorkflowsFactory {
    fn retains_policy(&self) -> bool {
        true
    }

    fn journal_retention(&self) -> Option<agistack_plugin_sdk::native::journal::JournalRetention> {
        Some(crate::service::retention(
            self.documents.as_ref().map(|d| d.project.clone()),
        ))
    }

    fn policy_in_use(&self, artifact: &str) -> RuntimeResult<bool> {
        let result = match &self.persistence {
            Some(store) => store.workflow_policy_in_use(artifact),
            None => self
                .memory
                .as_ref()
                .ok_or_else(|| RuntimeError::Other("workflow registry unavailable".into()))?
                .policy_in_use(artifact),
        };
        result.map_err(|_| RuntimeError::Other("workflow registry unavailable".into()))
    }

    fn manifest(&self) -> PluginManifestV2 {
        WorkflowsPlugin::build_manifest()
    }
    fn legacy_guest_contract(
        &self,
        _profile: &str,
        base_version: &str,
    ) -> Option<PluginManifestV2> {
        if !matches!(base_version, "0.2.1" | "0.2.2" | "0.3.0" | "0.3.1") {
            return None;
        }
        let mut old = self.guest_contract();
        old.version = base_version.into();
        if !matches!(base_version, "0.3.0" | "0.3.1") {
            old.runtime.parallel = false;
            old.permissions.required.retain(|c| !c.starts_with("ui:"));
            old.ui = Default::default();
            old.assets.ui_dir = None;
        }
        old.permissions
            .required
            .retain(|cap| cap != "storage:journal:self");
        Some(old)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let mut plugin = WorkflowsPlugin::new(
            self.workspace_root.clone(),
            self.access.clone(),
            self.persistence.clone(),
        );
        if let Some(memory) = &self.memory {
            plugin.service = memory.clone();
        }
        plugin.documents = self.documents.clone();
        Arc::new(plugin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_agent_steps_never_recreate_a_session_deleted_after_authorization() {
        for preset in [None, Some("reviewer")] {
            let command = agent_step_payload("original", "continue", preset);
            assert_eq!(command["session_id"], "original");
            assert_eq!(command["message"], "continue");
            assert_eq!(command["preset_id"], json!(preset));
            assert_eq!(command["require_existing"], true);
        }
    }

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
