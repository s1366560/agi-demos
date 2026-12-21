//! Host wiring helpers: declarative profile loading, SQLite adapters
//! (schedules, local content-addressed attachments, Vision blob hydrator,
//! full workbench state persistence), live LLM / Ollama / custom endpoint
//! resolution (with encrypted vault persistence), and optional seams (LSP, Neo4j).

use agistack_core::ports::{CoreError, CoreResult};
use agistack_deliverables_contracts::DeliverableDto;
use agistack_harness::{
    session_durable_inbox_prefix, AttachmentMeta, AttachmentStorePort, AuditEntry,
    AuditPersistencePort, DurableInboxEntry, DurableInboxPort, RuntimeProfileConfig,
    StatePersistencePort, DURABLE_INBOX_KEY_PREFIX,
};
use agistack_llm::ImageBlobResolver;
use agistack_orchestration_contracts::{ManagedSchedule, SchedulePersistencePort, SessionGoal};
use agistack_plan_todo_contracts::{
    ExecutionMode, PersistedPlanState, PlanDocument, PlanStatus, TodoItem,
};
use agistack_schedule::ScheduleSpec;
use agistack_storage_sqlite::{
    SqliteAttachmentStore, SqliteScheduleStore, SqliteStateStore, StoredAttachment, StoredAuditRow,
    StoredDeliverableRow, StoredGoalRow, StoredPlanRow, StoredScheduleRow, StoredWorkflowRow,
    StoredWorkflowRunRow,
};
use agistack_workflows_contracts::{WorkflowDefinition, WorkflowRunResult};
use base64::Engine;

use crate::cli::HostProfile;
pub use crate::wiring_llm::*;
pub mod schedule;

const CLOUD_PROFILE_YAML: &str = include_str!("../../../profiles/cloud.yaml");
const DESKTOP_PROFILE_YAML: &str = include_str!("../../../profiles/desktop.yaml");
const HEADLESS_PROFILE_YAML: &str = include_str!("../../../profiles/headless.yaml");

pub fn load_runtime_profile(profile: HostProfile) -> Result<RuntimeProfileConfig, String> {
    let raw = match profile {
        HostProfile::Cloud => CLOUD_PROFILE_YAML,
        HostProfile::Desktop => DESKTOP_PROFILE_YAML,
        HostProfile::Headless | HostProfile::Acp => HEADLESS_PROFILE_YAML,
    };
    RuntimeProfileConfig::from_yaml_str(raw).map_err(|err| {
        format!(
            "invalid embedded runtime profile '{}': {err}",
            profile.as_str()
        )
    })
}

/// Bridges `SqliteScheduleStore` into `agistack_orchestration_contracts::SchedulePersistencePort`.
pub struct SqliteScheduleAdapter(pub SqliteScheduleStore);

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedSchedulePayload {
    prompt: String,
    spec: ScheduleSpec,
}

impl SchedulePersistencePort for SqliteScheduleAdapter {
    fn save_schedule(&self, record: &ManagedSchedule) -> CoreResult<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let payload_json = serde_json::to_string(&PersistedSchedulePayload {
            prompt: record.prompt.clone(),
            spec: record.spec.clone(),
        })
        .map_err(|e| CoreError::Storage(format!("serialize schedule payload: {e}")))?;
        self.0.upsert(&StoredScheduleRow {
            id: record.id.clone(),
            scope_id: record.scope_id.clone(),
            title: record.title.clone(),
            kind: record.spec.kind_name().to_string(),
            payload_json,
            next_fire_at_ms: record.next_fire_at_ms,
            active: record.active,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
    }

    fn load_schedules(&self) -> CoreResult<Vec<ManagedSchedule>> {
        let rows = self.0.list_all()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(decoded) = serde_json::from_str::<PersistedSchedulePayload>(&row.payload_json)
            {
                out.push(ManagedSchedule {
                    id: row.id,
                    scope_id: row.scope_id,
                    title: row.title,
                    prompt: decoded.prompt,
                    spec: decoded.spec,
                    next_fire_at_ms: row.next_fire_at_ms,
                    active: row.active,
                });
            }
        }
        Ok(out)
    }

    fn cancel_schedule(&self, id: &str, now_ms: i64) -> CoreResult<bool> {
        self.0.cancel(id, now_ms)
    }

    fn claim_schedule_fire(
        &self,
        id: &str,
        expected_due_ms: i64,
        next_fire_at_ms: Option<i64>,
        now_ms: i64,
    ) -> CoreResult<bool> {
        self.0
            .claim_fire(id, expected_due_ms, next_fire_at_ms, now_ms)
    }
}

/// Bridges local content-addressed `SqliteAttachmentStore` into `AttachmentStorePort`
/// (strictly local `data_dir/blobs/<sha256>` + SQLite metadata, zero S3/MinIO).
#[derive(Clone)]
pub struct SqliteAttachmentAdapter(pub SqliteAttachmentStore);

fn to_attachment_meta(a: StoredAttachment) -> AttachmentMeta {
    AttachmentMeta {
        id: a.id,
        session_id: a.session_id,
        filename: a.filename,
        mime_type: a.mime_type,
        byte_size: a.byte_size,
        sha256: a.sha256,
        created_at_ms: a.created_at_ms,
    }
}

impl AttachmentStorePort for SqliteAttachmentAdapter {
    fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> CoreResult<AttachmentMeta> {
        self.0
            .save_bytes(
                session_id,
                filename,
                mime_type,
                bytes,
                chrono::Utc::now().timestamp_millis(),
            )
            .map(to_attachment_meta)
    }

    fn get_meta(&self, id: &str) -> CoreResult<Option<AttachmentMeta>> {
        Ok(self.0.get_meta(id)?.map(to_attachment_meta))
    }

    fn read_bytes(&self, id: &str) -> CoreResult<Option<(AttachmentMeta, Vec<u8>)>> {
        Ok(self
            .0
            .read_bytes(id)?
            .map(|(m, b)| (to_attachment_meta(m), b)))
    }

    fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<AttachmentMeta>> {
        Ok(self
            .0
            .list_for_session(session_id)?
            .into_iter()
            .map(to_attachment_meta)
            .collect())
    }

    fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool> {
        self.0.exists_for_session(session_id, media_id)
    }
}

/// Hydrates local `data_dir/blobs/<sha256>` attachments into real Base64 data for
/// multimodal Vision LLM providers (OpenAI, Anthropic, Gemini, Ollama).
impl ImageBlobResolver for SqliteAttachmentAdapter {
    fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
        let Some((meta, bytes)) = self.0.read_bytes(media_id)? else {
            return Ok(None);
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(Some((meta.mime_type, encoded)))
    }
}

/// Bridges `SqliteStateStore` into `agistack_harness::StatePersistencePort`
/// so Plans, Todos, Deliverables, Goals, and Workflows survive restarts cleanly.
pub struct SqliteStateAdapter(pub SqliteStateStore);

impl SqliteStateAdapter {
    fn plan_row(state: &PersistedPlanState) -> StoredPlanRow {
        let (version, title, content_markdown, status) = match &state.plan {
            Some(doc) => (
                doc.version,
                Some(doc.title.clone()),
                Some(doc.content_markdown.clone()),
                Some(doc.status.as_str().to_string()),
            ),
            None => (0, None, None, None),
        };
        StoredPlanRow {
            session_id: state.session_id.clone(),
            mode: state.mode.as_str().to_string(),
            version,
            title,
            content_markdown,
            status,
            updated_at_ms: state.updated_at_ms,
        }
    }

    fn deliverable_row(item: &DeliverableDto) -> StoredDeliverableRow {
        StoredDeliverableRow {
            id: item.id.clone(),
            session_id: item.session_id.clone(),
            title: item.title.clone(),
            kind: item.kind.clone(),
            content: item.content.clone(),
            path: item.path.clone(),
            created_at_ms: item.created_at_ms,
        }
    }
}

impl StatePersistencePort for SqliteStateAdapter {
    fn save_plan_state(&self, state: &PersistedPlanState) -> CoreResult<()> {
        self.0.save_plan(&Self::plan_row(state))
    }

    fn save_plan_state_for_tenant(
        &self,
        state: &PersistedPlanState,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.0
            .save_plan_for_tenant(&Self::plan_row(state), expected_tenant)
    }

    fn delete_plan_state(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_plan(session_id)
    }

    fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>> {
        let rows = self.0.load_plans()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let mode = ExecutionMode::parse(&row.mode).unwrap_or(ExecutionMode::Execute);
            let plan = match (row.title, row.content_markdown, row.status) {
                (Some(title), Some(content_markdown), Some(status_raw)) => {
                    let status = match status_raw.as_str() {
                        "pending_approval" => PlanStatus::PendingApproval,
                        "approved" => PlanStatus::Approved,
                        "rejected" => PlanStatus::Rejected,
                        _ => PlanStatus::Draft,
                    };
                    Some(PlanDocument {
                        session_id: row.session_id.clone(),
                        version: row.version.max(1),
                        title,
                        content_markdown,
                        status,
                        updated_at_ms: row.updated_at_ms,
                    })
                }
                _ => None,
            };
            out.push(PersistedPlanState {
                session_id: row.session_id,
                mode,
                plan,
                updated_at_ms: row.updated_at_ms,
            });
        }
        Ok(out)
    }

    fn save_todos(&self, session_id: &str, items: &[TodoItem]) -> CoreResult<()> {
        let json = serde_json::to_string(items)
            .map_err(|e| CoreError::Storage(format!("serialize todos: {e}")))?;
        self.0
            .save_todos(session_id, &json, chrono::Utc::now().timestamp_millis())
    }

    fn save_todos_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        items: &[TodoItem],
    ) -> CoreResult<bool> {
        let json = serde_json::to_string(items)
            .map_err(|e| CoreError::Storage(format!("serialize todos: {e}")))?;
        self.0.save_todos_for_tenant(
            session_id,
            expected_tenant,
            &json,
            chrono::Utc::now().timestamp_millis(),
        )
    }

    fn delete_todos(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_todos(session_id)
    }

    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>> {
        let rows = self.0.load_todos()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(items) = serde_json::from_str::<Vec<TodoItem>>(&row.items_json) {
                out.push((row.session_id, items));
            }
        }
        Ok(out)
    }

    fn save_deliverable(&self, item: &DeliverableDto) -> CoreResult<()> {
        self.0.insert_deliverable(&Self::deliverable_row(item))
    }

    fn save_deliverable_for_tenant(
        &self,
        item: &DeliverableDto,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.0
            .insert_deliverable_for_tenant(&Self::deliverable_row(item), expected_tenant)
    }

    fn delete_deliverables(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_deliverables(session_id)
    }

    fn load_deliverables(&self) -> CoreResult<Vec<DeliverableDto>> {
        Ok(self
            .0
            .load_deliverables()?
            .into_iter()
            .map(|r| DeliverableDto {
                id: r.id,
                session_id: r.session_id,
                title: r.title,
                kind: r.kind,
                content: r.content,
                path: r.path,
                created_at_ms: r.created_at_ms,
            })
            .collect())
    }

    fn save_goal(&self, session_id: &str, goal: &SessionGoal) -> CoreResult<()> {
        let criteria_json = serde_json::to_string(&goal.acceptance_criteria)
            .map_err(|e| CoreError::Storage(format!("serialize goal criteria: {e}")))?;
        self.0.save_goal(&StoredGoalRow {
            session_id: session_id.to_string(),
            title: goal.title.clone(),
            criteria_json,
            updated_at_ms: goal.updated_at_ms,
        })
    }

    fn save_goal_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        goal: &SessionGoal,
    ) -> CoreResult<bool> {
        let criteria_json = serde_json::to_string(&goal.acceptance_criteria)
            .map_err(|e| CoreError::Storage(format!("serialize goal criteria: {e}")))?;
        self.0.save_goal_for_tenant(
            &StoredGoalRow {
                session_id: session_id.to_string(),
                title: goal.title.clone(),
                criteria_json,
                updated_at_ms: goal.updated_at_ms,
            },
            expected_tenant,
        )
    }

    fn delete_goal(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_goal(session_id)
    }

    fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>> {
        let rows = self.0.load_goals()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let criteria =
                serde_json::from_str::<Vec<String>>(&row.criteria_json).unwrap_or_default();
            out.push((
                row.session_id,
                SessionGoal {
                    title: row.title,
                    acceptance_criteria: criteria,
                    updated_at_ms: row.updated_at_ms,
                },
            ));
        }
        Ok(out)
    }

    fn save_workflow(&self, def: &WorkflowDefinition) -> CoreResult<()> {
        let steps_json = serde_json::to_string(&def.steps)
            .map_err(|e| CoreError::Storage(format!("serialize workflow steps: {e}")))?;
        self.0.save_workflow(&StoredWorkflowRow {
            id: def.id.clone(),
            name: def.name.clone(),
            description: def.description.clone(),
            steps_json,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        })
    }

    fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>> {
        let rows = self.0.load_workflows()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(steps) = serde_json::from_str(&row.steps_json) {
                out.push(WorkflowDefinition {
                    id: row.id,
                    name: row.name,
                    description: row.description,
                    steps,
                });
            }
        }
        Ok(out)
    }

    fn running_workflow_ids(&self) -> CoreResult<Vec<String>> {
        self.0.running_workflow_ids()
    }
    fn claim_workflow_run(&self, id: &str) -> CoreResult<Option<Box<dyn Send + Sync>>> {
        self.0.claim_workflow_run(id)
    }
    fn workflow_policy_in_use(&self, artifact: &str) -> CoreResult<bool> {
        self.0.workflow_policy_in_use(artifact)
    }
    fn advance_workflow_run(
        &self,
        expected: &WorkflowRunResult,
        next: &WorkflowRunResult,
    ) -> CoreResult<bool> {
        self.0
            .advance_workflow_run(&workflow_row(expected, 0)?, &workflow_row(next, 0)?)
    }
    fn save_workflow_run(&self, run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<()> {
        self.0
            .insert_workflow_run(&workflow_row(run, created_at_ms)?)
    }

    fn load_workflow_run(
        &self,
        run_id: &str,
        approval_call_id: Option<&str>,
    ) -> CoreResult<Option<WorkflowRunResult>> {
        self.0
            .load_workflow_run(run_id, approval_call_id)?
            .map(workflow_result)
            .transpose()
    }

    fn compare_and_set_workflow_run(
        &self,
        expected: &WorkflowRunResult,
        next: &WorkflowRunResult,
        approval_call_id: &str,
    ) -> CoreResult<bool> {
        // Updates preserve the original creation time.
        self.0.compare_and_set_workflow_run(
            &workflow_row(expected, 0)?,
            &workflow_row(next, 0)?,
            approval_call_id,
        )
    }

    fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<WorkflowRunResult>> {
        self.0
            .load_workflow_runs(limit)?
            .into_iter()
            .map(workflow_result)
            .collect()
    }

    fn visit_session_workflow_runs(
        &self,
        session_id: &str,
        visit: &mut dyn FnMut(WorkflowRunResult) -> CoreResult<()>,
    ) -> CoreResult<()> {
        self.0
            .visit_session_workflow_runs(session_id, &mut |row| visit(workflow_result(row)?))
    }
}

fn workflow_row(run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<StoredWorkflowRunRow> {
    Ok(StoredWorkflowRunRow {
        run_id: run.run_id.clone(),
        workflow_id: run.workflow_id.clone(),
        session_id: run.session_id.clone(),
        status: run.status.clone(),
        steps_json: run
            .encode_steps()
            .map_err(|e| CoreError::Storage(format!("serialize workflow run: {e}")))?,
        created_at_ms,
    })
}

fn workflow_result(row: StoredWorkflowRunRow) -> CoreResult<WorkflowRunResult> {
    let (steps, checkpoint) = WorkflowRunResult::decode_steps(&row.steps_json)
        .map_err(|e| CoreError::Storage(format!("deserialize workflow run: {e}")))?;
    Ok(WorkflowRunResult {
        run_id: row.run_id,
        workflow_id: row.workflow_id,
        session_id: row.session_id,
        status: row.status,
        steps,
        checkpoint,
    })
}

/// Bridges `SqliteStateStore::insert_audit_event/load_audit_events` into
/// `agistack_harness::AuditPersistencePort`.
pub struct SqliteAuditAdapter(pub SqliteStateStore);

impl AuditPersistencePort for SqliteAuditAdapter {
    fn save_audit_entry(&self, entry: &AuditEntry) -> CoreResult<()> {
        self.0.insert_audit_event(&StoredAuditRow {
            id: entry.id.clone(),
            kind: entry.kind.clone(),
            session_id: entry.session_id.clone(),
            agent_id: entry.agent_id.clone(),
            tool_name: entry.tool_name.clone(),
            verdict: entry.verdict.clone(),
            rationale: entry.rationale.clone(),
            latency_ms: entry.latency_ms,
            payload_json: entry.payload.to_string(),
            created_at_ms: entry.created_at_ms,
        })
    }

    fn load_audit_entries(&self, limit: usize) -> CoreResult<Vec<AuditEntry>> {
        let rows = self.0.load_audit_events(None, None, limit)?;
        Ok(rows
            .into_iter()
            .map(|r| AuditEntry {
                id: r.id,
                kind: r.kind,
                session_id: r.session_id,
                agent_id: r.agent_id,
                tool_name: r.tool_name,
                verdict: r.verdict,
                rationale: r.rationale,
                latency_ms: r.latency_ms,
                payload: serde_json::from_str(&r.payload_json)
                    .unwrap_or_else(|_| serde_json::json!({})),
                created_at_ms: r.created_at_ms,
            })
            .collect())
    }
}

/// Bridges `SqliteStateStore` indexed `runtime_settings` KV into
/// `agistack_harness::DurableInboxPort` (`inbox-wal:` prefix, zero schema migration).
#[derive(Clone)]
pub struct SqliteDurableInboxAdapter(pub SqliteStateStore);

#[async_trait::async_trait]
impl DurableInboxPort for SqliteDurableInboxAdapter {
    async fn put(&self, entry: &DurableInboxEntry) -> CoreResult<()> {
        let json = serde_json::to_string(entry)
            .map_err(|e| CoreError::Storage(format!("serialize durable inbox entry: {e}")))?;
        self.0
            .save_setting_async(entry.key.clone(), json, entry.created_at_ms as i64)
            .await
    }

    async fn delete(&self, key: &str) -> CoreResult<bool> {
        self.0.delete_setting_async(key.to_string()).await
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<()> {
        let prefix = session_durable_inbox_prefix(session_id);
        let rows = self.0.list_settings_prefix_async(prefix).await?;
        for row in rows {
            let _ = self.0.delete_setting_async(row.namespace).await?;
        }
        Ok(())
    }

    async fn list_all(&self) -> CoreResult<Vec<DurableInboxEntry>> {
        let rows = self
            .0
            .list_settings_prefix_async(DURABLE_INBOX_KEY_PREFIX.to_string())
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            match serde_json::from_str::<DurableInboxEntry>(&row.value_json) {
                Ok(entry) => out.push(entry),
                Err(err) => {
                    tracing::warn!(
                        namespace = %row.namespace,
                        error = %err,
                        "skipping corrupt durable inbox WAL row during recovery"
                    );
                }
            }
        }
        Ok(out)
    }
}
