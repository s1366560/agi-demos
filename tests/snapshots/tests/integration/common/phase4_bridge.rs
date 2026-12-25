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
