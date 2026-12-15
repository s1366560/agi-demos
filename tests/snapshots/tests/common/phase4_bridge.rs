//! Shared SQLite state persistence bridge for Stage 4 end-to-end snapshot tests.

use agistack_core::ports::{CoreError, CoreResult};
use agistack_deliverables_contracts::DeliverableDto;
use agistack_harness::StatePersistencePort;
use agistack_orchestration_contracts::SessionGoal;
use agistack_plan_todo_contracts::{
    ExecutionMode, PersistedPlanState, PlanDocument, PlanStatus, TodoItem,
};
use agistack_storage_sqlite::{
    SqliteStateStore, StoredDeliverableRow, StoredGoalRow, StoredPlanRow, StoredWorkflowRow,
    StoredWorkflowRunRow,
};
use agistack_workflows_contracts::{WorkflowDefinition, WorkflowRunResult};

pub struct SqliteStateBridge(pub SqliteStateStore);

impl StatePersistencePort for SqliteStateBridge {
    fn save_plan_state(&self, state: &PersistedPlanState) -> CoreResult<()> {
        let (version, title, content_markdown, status) = match &state.plan {
            Some(doc) => (
                doc.version,
                Some(doc.title.clone()),
                Some(doc.content_markdown.clone()),
                Some(doc.status.as_str().to_string()),
            ),
            None => (0, None, None, None),
        };
        self.0.save_plan(&StoredPlanRow {
            session_id: state.session_id.clone(),
            mode: state.mode.as_str().to_string(),
            version,
            title,
            content_markdown,
            status,
            updated_at_ms: state.updated_at_ms,
        })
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

    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>> {
        let mut out = Vec::new();
        for row in self.0.load_todos()? {
            if let Ok(items) = serde_json::from_str::<Vec<TodoItem>>(&row.items_json) {
                out.push((row.session_id, items));
            }
        }
        Ok(out)
    }

    fn save_deliverable(&self, item: &DeliverableDto) -> CoreResult<()> {
        self.0.insert_deliverable(&StoredDeliverableRow {
            id: item.id.clone(),
            session_id: item.session_id.clone(),
            title: item.title.clone(),
            kind: item.kind.clone(),
            content: item.content.clone(),
            path: item.path.clone(),
            created_at_ms: item.created_at_ms,
        })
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
            .map_err(|e| CoreError::Storage(format!("serialize goal: {e}")))?;
        self.0.save_goal(&StoredGoalRow {
            session_id: session_id.to_string(),
            title: goal.title.clone(),
            criteria_json,
            updated_at_ms: goal.updated_at_ms,
        })
    }

    fn delete_goal(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_goal(session_id)
    }

    fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>> {
        let mut out = Vec::new();
        for row in self.0.load_goals()? {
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
            .map_err(|e| CoreError::Storage(format!("serialize workflow: {e}")))?;
        self.0.save_workflow(&StoredWorkflowRow {
            id: def.id.clone(),
            name: def.name.clone(),
            description: def.description.clone(),
            steps_json,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        })
    }

    fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>> {
        let mut out = Vec::new();
        for row in self.0.load_workflows()? {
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

    fn save_workflow_run(&self, run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<()> {
        let steps_json = serde_json::to_string(&run.steps)
            .map_err(|e| CoreError::Storage(format!("serialize run: {e}")))?;
        self.0.insert_workflow_run(&StoredWorkflowRunRow {
            run_id: run.run_id.clone(),
            workflow_id: run.workflow_id.clone(),
            session_id: run.session_id.clone(),
            status: run.status.clone(),
            steps_json,
            created_at_ms,
        })
    }

    fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<WorkflowRunResult>> {
        let mut out = Vec::new();
        for row in self.0.load_workflow_runs(limit)? {
            if let Ok(steps) = serde_json::from_str(&row.steps_json) {
                out.push(WorkflowRunResult {
                    run_id: row.run_id,
                    workflow_id: row.workflow_id,
                    session_id: row.session_id,
                    status: row.status,
                    steps,
                });
            }
        }
        Ok(out)
    }
}
