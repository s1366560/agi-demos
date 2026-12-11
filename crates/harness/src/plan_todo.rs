//! Plan Mode (`ExecutionMode::Plan` / `Execute`), versioned `PlanDocument`,
//! read-only `PlanModePolicy` guard, and per-session `TodoService` + tools
//! (`submit_plan`, `todo_write`, `todo_read`).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_core::agent::tool_pipeline::{PreExecutePolicy, PreToolDecision, ToolExecutionView};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const SUBMIT_PLAN_TOOL: &str = "submit_plan";
pub const TODO_WRITE_TOOL: &str = "todo_write";
pub const TODO_READ_TOOL: &str = "todo_read";

const PLAN_BLOCKED_TOOLS: &[&str] = &[
    "write",
    "edit",
    "patch",
    "bash",
    "worktree",
    "plugin_manager",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    Execute,
    Plan,
}

impl ExecutionMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "execute" | "exec" => Some(Self::Execute),
            "plan" => Some(Self::Plan),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Execute => "execute",
            Self::Plan => "plan",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Draft,
    PendingApproval,
    Approved,
    Rejected,
}

impl PlanStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::PendingApproval => "pending_approval",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDocument {
    pub session_id: String,
    pub version: u32,
    pub title: String,
    pub content_markdown: String,
    pub status: PlanStatus,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettlePlanOutcome {
    Settled(PlanDocument),
    NoSubmittedPlan,
    SessionOwnershipMismatch,
}

#[derive(Default)]
struct PlanState {
    modes: BTreeMap<String, ExecutionMode>,
    plans: BTreeMap<String, PlanDocument>,
    persistence: Option<Arc<dyn crate::state_ports::StatePersistencePort>>,
}

#[derive(Clone, Default)]
pub struct PlanService {
    inner: Arc<RwLock<PlanState>>,
}

impl PlanService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_persistence(
        &self,
        store: Arc<dyn crate::state_ports::StatePersistencePort>,
    ) -> CoreResult<()> {
        let rows = store.load_plan_states()?;
        if let Ok(mut guard) = self.inner.write() {
            for row in rows {
                guard.modes.insert(row.session_id.clone(), row.mode);
                if let Some(doc) = row.plan {
                    guard.plans.insert(row.session_id, doc);
                }
            }
            guard.persistence = Some(store);
        }
        Ok(())
    }

    pub fn mode(&self, session_id: &str) -> ExecutionMode {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.modes.get(session_id).copied())
            .unwrap_or(ExecutionMode::Execute)
    }

    pub fn set_mode(&self, session_id: &str, mode: ExecutionMode) {
        if let Ok(mut guard) = self.inner.write() {
            guard.modes.insert(session_id.to_string(), mode);
            let plan = guard.plans.get(session_id).cloned();
            if let Some(store) = &guard.persistence {
                let _ = store.save_plan_state(&crate::state_ports::PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode,
                    plan,
                    updated_at_ms: Utc::now().timestamp_millis(),
                });
            }
        }
    }

    pub fn set_mode_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        mode: ExecutionMode,
    ) -> CoreResult<bool> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("plan service lock poisoned".into()))?;
        let plan = guard.plans.get(session_id).cloned();
        if let Some(store) = &guard.persistence {
            let written = store.save_plan_state_for_tenant(
                &crate::state_ports::PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode,
                    plan,
                    updated_at_ms: Utc::now().timestamp_millis(),
                },
                expected_tenant,
            )?;
            if !written {
                return Ok(false);
            }
        }
        guard.modes.insert(session_id.to_string(), mode);
        Ok(true)
    }

    pub fn submit_plan(
        &self,
        session_id: &str,
        title: String,
        content_markdown: String,
    ) -> PlanDocument {
        let now_ms = Utc::now().timestamp_millis();
        if let Ok(mut guard) = self.inner.write() {
            let next_ver = guard
                .plans
                .get(session_id)
                .map_or(1, |prev| prev.version + 1);
            let doc = PlanDocument {
                session_id: session_id.to_string(),
                version: next_ver,
                title,
                content_markdown,
                status: PlanStatus::PendingApproval,
                updated_at_ms: now_ms,
            };
            let mode = guard
                .modes
                .get(session_id)
                .copied()
                .unwrap_or(ExecutionMode::Execute);
            guard.plans.insert(session_id.to_string(), doc.clone());
            if let Some(store) = &guard.persistence {
                let _ = store.save_plan_state(&crate::state_ports::PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode,
                    plan: Some(doc.clone()),
                    updated_at_ms: now_ms,
                });
            }
            doc
        } else {
            PlanDocument {
                session_id: session_id.to_string(),
                version: 1,
                title,
                content_markdown,
                status: PlanStatus::PendingApproval,
                updated_at_ms: now_ms,
            }
        }
    }

    pub fn submit_plan_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        title: String,
        content_markdown: String,
    ) -> CoreResult<Option<PlanDocument>> {
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("plan service lock poisoned".into()))?;
        let next_ver = guard
            .plans
            .get(session_id)
            .map_or(1, |prev| prev.version + 1);
        let doc = PlanDocument {
            session_id: session_id.to_string(),
            version: next_ver,
            title,
            content_markdown,
            status: PlanStatus::PendingApproval,
            updated_at_ms: now_ms,
        };
        let mode = guard
            .modes
            .get(session_id)
            .copied()
            .unwrap_or(ExecutionMode::Execute);
        if let Some(store) = &guard.persistence {
            let written = store.save_plan_state_for_tenant(
                &crate::state_ports::PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode,
                    plan: Some(doc.clone()),
                    updated_at_ms: now_ms,
                },
                expected_tenant,
            )?;
            if !written {
                return Ok(None);
            }
        }
        guard.plans.insert(session_id.to_string(), doc.clone());
        Ok(Some(doc))
    }

    pub fn get_plan(&self, session_id: &str) -> Option<PlanDocument> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.plans.get(session_id).cloned())
    }

    pub fn settle_plan(&self, session_id: &str, approve: bool) -> Option<PlanDocument> {
        let mut guard = self.inner.write().ok()?;
        let doc = guard.plans.get_mut(session_id)?;
        doc.status = if approve {
            PlanStatus::Approved
        } else {
            PlanStatus::Rejected
        };
        doc.updated_at_ms = Utc::now().timestamp_millis();
        let out = doc.clone();
        if approve {
            guard
                .modes
                .insert(session_id.to_string(), ExecutionMode::Execute);
        }
        let mode = guard
            .modes
            .get(session_id)
            .copied()
            .unwrap_or(ExecutionMode::Execute);
        if let Some(store) = &guard.persistence {
            let _ = store.save_plan_state(&crate::state_ports::PersistedPlanState {
                session_id: session_id.to_string(),
                mode,
                plan: Some(out.clone()),
                updated_at_ms: out.updated_at_ms,
            });
        }
        Some(out)
    }

    pub fn settle_plan_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        approve: bool,
    ) -> CoreResult<SettlePlanOutcome> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("plan service lock poisoned".into()))?;
        let Some(existing) = guard.plans.get(session_id).cloned() else {
            return Ok(SettlePlanOutcome::NoSubmittedPlan);
        };
        let mut updated = existing;
        updated.status = if approve {
            PlanStatus::Approved
        } else {
            PlanStatus::Rejected
        };
        updated.updated_at_ms = Utc::now().timestamp_millis();
        let next_mode = if approve {
            ExecutionMode::Execute
        } else {
            guard
                .modes
                .get(session_id)
                .copied()
                .unwrap_or(ExecutionMode::Execute)
        };
        if let Some(store) = &guard.persistence {
            let written = store.save_plan_state_for_tenant(
                &crate::state_ports::PersistedPlanState {
                    session_id: session_id.to_string(),
                    mode: next_mode,
                    plan: Some(updated.clone()),
                    updated_at_ms: updated.updated_at_ms,
                },
                expected_tenant,
            )?;
            if !written {
                return Ok(SettlePlanOutcome::SessionOwnershipMismatch);
            }
        }
        guard.plans.insert(session_id.to_string(), updated.clone());
        if approve {
            guard
                .modes
                .insert(session_id.to_string(), ExecutionMode::Execute);
        }
        Ok(SettlePlanOutcome::Settled(updated))
    }

    pub fn remove_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.modes.remove(session_id);
            guard.plans.remove(session_id);
            if let Some(store) = &guard.persistence {
                let _ = store.delete_plan_state(session_id);
            }
        }
    }
}

/// Pre-execution policy enforcing read-only workspace boundaries while a session
/// is in `ExecutionMode::Plan`.
pub struct PlanModePolicy {
    plans: PlanService,
}

impl PlanModePolicy {
    pub fn new(plans: PlanService) -> Self {
        Self { plans }
    }
}

#[async_trait]
impl PreExecutePolicy for PlanModePolicy {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
        if self.plans.mode(&exec.session_id) == ExecutionMode::Plan
            && PLAN_BLOCKED_TOOLS.contains(&exec.name.as_str())
        {
            return PreToolDecision::Deny {
                code: "PLAN_MODE_READ_ONLY".into(),
                reason: format!(
                    "tool '{}' is blocked while session is in Plan Mode; call '{}' to propose changes for user approval",
                    exec.name, SUBMIT_PLAN_TOOL
                ),
            };
        }
        PreToolDecision::Allow
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Default)]
struct TodoState {
    items: BTreeMap<String, Vec<TodoItem>>,
    persistence: Option<Arc<dyn crate::state_ports::StatePersistencePort>>,
}

#[derive(Clone, Default)]
pub struct TodoService {
    inner: Arc<RwLock<TodoState>>,
}

impl TodoService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_persistence(
        &self,
        store: Arc<dyn crate::state_ports::StatePersistencePort>,
    ) -> CoreResult<()> {
        let rows = store.load_todos()?;
        if let Ok(mut guard) = self.inner.write() {
            for (sid, list) in rows {
                guard.items.insert(sid, list);
            }
            guard.persistence = Some(store);
        }
        Ok(())
    }

    pub fn replace(&self, session_id: &str, todos: Vec<TodoItem>) {
        if let Ok(mut guard) = self.inner.write() {
            if let Some(store) = &guard.persistence {
                let _ = store.save_todos(session_id, &todos);
            }
            guard.items.insert(session_id.to_string(), todos);
        }
    }

    pub fn replace_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        todos: Vec<TodoItem>,
    ) -> CoreResult<bool> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("todo service lock poisoned".into()))?;
        if let Some(store) = &guard.persistence {
            let written = store.save_todos_for_tenant(session_id, expected_tenant, &todos)?;
            if !written {
                return Ok(false);
            }
        }
        guard.items.insert(session_id.to_string(), todos);
        Ok(true)
    }

    pub fn list(&self, session_id: &str) -> Vec<TodoItem> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.items.get(session_id).cloned())
            .unwrap_or_default()
    }

    pub fn remove_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.items.remove(session_id);
            if let Some(store) = &guard.persistence {
                let _ = store.delete_todos(session_id);
            }
        }
    }
}

/// Session-scoped tool host exposing `submit_plan`, `todo_write`, and `todo_read`.
pub struct PlanTodoTools {
    session_id: String,
    plans: PlanService,
    todos: TodoService,
}

impl PlanTodoTools {
    pub fn new(session_id: impl Into<String>, plans: PlanService, todos: TodoService) -> Self {
        Self {
            session_id: session_id.into(),
            plans,
            todos,
        }
    }
}

#[async_trait]
impl ToolHost for PlanTodoTools {
    fn list_tools(&self) -> Vec<String> {
        vec![
            SUBMIT_PLAN_TOOL.into(),
            TODO_WRITE_TOOL.into(),
            TODO_READ_TOOL.into(),
        ]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            SUBMIT_PLAN_TOOL => Some(ToolDefinition::new(
                SUBMIT_PLAN_TOOL,
                "Submit a structured implementation plan in Markdown for human review and approval before editing files.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title", "content_markdown"],
                    "properties": {
                        "title": { "type": "string", "minLength": 1 },
                        "content_markdown": { "type": "string", "minLength": 1 }
                    }
                }),
            )),
            TODO_WRITE_TOOL => Some(ToolDefinition::new(
                TODO_WRITE_TOOL,
                "Replace the session's live todo checklist with up-to-date items and statuses.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["items"],
                    "properties": {
                        "items": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["id", "content", "status"],
                                "properties": {
                                    "id": { "type": "string", "minLength": 1 },
                                    "content": { "type": "string", "minLength": 1 },
                                    "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                                }
                            }
                        }
                    }
                }),
            )),
            TODO_READ_TOOL => Some(ToolDefinition::new(
                TODO_READ_TOOL,
                "Read the current session's todo checklist.",
                json!({ "type": "object", "additionalProperties": false, "properties": {} }),
            )),
            _ => None,
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            SUBMIT_PLAN_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    title: String,
                    content_markdown: String,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid submit_plan args: {e}")))?;
                let doc =
                    self.plans
                        .submit_plan(&self.session_id, args.title, args.content_markdown);
                Ok(serde_json::to_string(&doc).unwrap_or_default())
            }
            TODO_WRITE_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    items: Vec<TodoItem>,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid todo_write args: {e}")))?;
                self.todos.replace(&self.session_id, args.items.clone());
                let completed = args
                    .items
                    .iter()
                    .filter(|i| i.status == TodoStatus::Completed)
                    .count();
                Ok(json!({
                    "total": args.items.len(),
                    "completed": completed,
                    "items": args.items,
                })
                .to_string())
            }
            TODO_READ_TOOL => {
                let items = self.todos.list(&self.session_id);
                Ok(json!({ "items": items }).to_string())
            }
            other => Err(CoreError::Tool(format!("unknown plan/todo tool: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::session::ToolCallSpec;
    use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline, ToolStep};

    struct DummyWriteHost;
    #[async_trait]
    impl ToolHost for DummyWriteHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["write".into(), "read".into()]
        }
        async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
            Ok(format!("ran:{tool}"))
        }
    }

    #[tokio::test]
    async fn plan_mode_blocks_mutating_tools_until_plan_approved() {
        let plans = PlanService::new();
        plans.set_mode("s1", ExecutionMode::Plan);

        let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        pipe.add_pre_policy(Arc::new(PlanModePolicy::new(plans.clone())));

        let step = ToolStep::from_definitions(
            vec![
                ToolDefinition::new("write", "write file", json!({})),
                ToolDefinition::new("read", "read file", json!({})),
            ],
            &["read"],
        );

        let write_call = ToolCallSpec {
            call_id: "c1".into(),
            name: "write".into(),
            raw_arguments: "{}".into(),
        };
        let denied = pipe
            .execute_call("s1", &write_call, &step, &DummyWriteHost, None, None)
            .await;
        assert!(denied.is_error);
        assert_eq!(
            denied.error.as_ref().map(|e| e.code.as_str()),
            Some("PLAN_MODE_READ_ONLY")
        );

        let doc = plans.submit_plan("s1", "Refactor API".into(), "1. Step A".into());
        assert_eq!(doc.version, 1);
        assert_eq!(doc.status, PlanStatus::PendingApproval);

        let approved = plans.settle_plan("s1", true).unwrap();
        assert_eq!(approved.status, PlanStatus::Approved);
        assert_eq!(plans.mode("s1"), ExecutionMode::Execute);

        let allowed = pipe
            .execute_call("s1", &write_call, &step, &DummyWriteHost, None, None)
            .await;
        assert!(!allowed.is_error);
    }

    #[test]
    fn plan_service_tenant_fenced_mutations_and_remove_session_persistence() {
        use crate::deliverables::DeliverableItem;
        use crate::orchestration::SessionGoal;
        use crate::state_ports::{PersistedPlanState, StatePersistencePort};
        use crate::workflows::{WorkflowDefinition, WorkflowRunResult};
        use std::sync::Mutex;

        struct MockStatePort {
            owner: Mutex<Option<String>>,
            deleted_plans: Mutex<Vec<String>>,
        }
        impl StatePersistencePort for MockStatePort {
            fn save_plan_state(&self, _state: &PersistedPlanState) -> CoreResult<()> {
                Ok(())
            }
            fn save_plan_state_for_tenant(
                &self,
                _state: &PersistedPlanState,
                expected_tenant: &str,
            ) -> CoreResult<bool> {
                Ok(self.owner.lock().unwrap().as_deref() == Some(expected_tenant))
            }
            fn delete_plan_state(&self, session_id: &str) -> CoreResult<()> {
                self.deleted_plans.lock().unwrap().push(session_id.into());
                Ok(())
            }
            fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>> {
                Ok(vec![])
            }
            fn save_todos(&self, _: &str, _: &[TodoItem]) -> CoreResult<()> {
                Ok(())
            }
            fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>> {
                Ok(vec![])
            }
            fn save_deliverable(&self, _: &DeliverableItem) -> CoreResult<()> {
                Ok(())
            }
            fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>> {
                Ok(vec![])
            }
            fn save_goal(&self, _: &str, _: &SessionGoal) -> CoreResult<()> {
                Ok(())
            }
            fn delete_goal(&self, _: &str) -> CoreResult<()> {
                Ok(())
            }
            fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>> {
                Ok(vec![])
            }
            fn save_workflow(&self, _: &WorkflowDefinition) -> CoreResult<()> {
                Ok(())
            }
            fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>> {
                Ok(vec![])
            }
            fn save_workflow_run(&self, _: &WorkflowRunResult, _: i64) -> CoreResult<()> {
                Ok(())
            }
            fn load_workflow_runs(&self, _: usize) -> CoreResult<Vec<WorkflowRunResult>> {
                Ok(vec![])
            }
        }

        let port = Arc::new(MockStatePort {
            owner: Mutex::new(Some("tenant-a".into())),
            deleted_plans: Mutex::new(vec![]),
        });
        let plans = PlanService::new();
        plans.attach_persistence(Arc::clone(&port) as _).unwrap();

        assert!(plans
            .set_mode_for_tenant("s1", "tenant-a", ExecutionMode::Plan)
            .unwrap());
        assert_eq!(plans.mode("s1"), ExecutionMode::Plan);
        assert_eq!(
            plans
                .settle_plan_for_tenant("s1", "tenant-a", true)
                .unwrap(),
            SettlePlanOutcome::NoSubmittedPlan
        );

        let doc = plans
            .submit_plan_for_tenant("s1", "tenant-a", "T".into(), "B".into())
            .unwrap()
            .unwrap();
        assert_eq!(doc.status, PlanStatus::PendingApproval);

        // Simulate concurrent delete / cross-tenant reclaim before settle or mode change.
        *port.owner.lock().unwrap() = Some("tenant-b".into());
        assert!(!plans
            .set_mode_for_tenant("s1", "tenant-a", ExecutionMode::Execute)
            .unwrap());
        assert_eq!(plans.mode("s1"), ExecutionMode::Plan);
        assert_eq!(
            plans
                .settle_plan_for_tenant("s1", "tenant-a", true)
                .unwrap(),
            SettlePlanOutcome::SessionOwnershipMismatch
        );

        // remove_session wipes memory AND invokes delete_plan_state.
        plans.remove_session("s1");
        assert_eq!(plans.mode("s1"), ExecutionMode::Execute);
        assert!(plans.get_plan("s1").is_none());
        assert_eq!(*port.deleted_plans.lock().unwrap(), vec!["s1".to_string()]);
    }
}
