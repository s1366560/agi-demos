//! Persistence callback port allowing harness services (`PlanService`,
//! `TodoService`, `DeliverablesService`, `GoalService`, `WorkflowService`) to
//! stay fast in-memory while writing through durably to SQLite (zero restart loss).

use agistack_core::ports::CoreResult;
use serde::{Deserialize, Serialize};

use crate::deliverables::DeliverableItem;
use crate::orchestration::SessionGoal;
use crate::plan_todo::{ExecutionMode, PlanDocument, TodoItem};
use crate::workflows::{WorkflowDefinition, WorkflowRunResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedPlanState {
    pub session_id: String,
    pub mode: ExecutionMode,
    pub plan: Option<PlanDocument>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedWorkflowRun {
    pub run: WorkflowRunResult,
    pub created_at_ms: i64,
}

pub trait StatePersistencePort: Send + Sync {
    fn save_plan_state(&self, state: &PersistedPlanState) -> CoreResult<()>;
    fn save_plan_state_for_tenant(
        &self,
        state: &PersistedPlanState,
        _expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.save_plan_state(state)?;
        Ok(true)
    }
    fn delete_plan_state(&self, _session_id: &str) -> CoreResult<()> {
        Ok(())
    }
    fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>>;

    fn save_todos(&self, session_id: &str, items: &[TodoItem]) -> CoreResult<()>;
    fn save_todos_for_tenant(
        &self,
        session_id: &str,
        _expected_tenant: &str,
        items: &[TodoItem],
    ) -> CoreResult<bool> {
        self.save_todos(session_id, items)?;
        Ok(true)
    }
    fn delete_todos(&self, _session_id: &str) -> CoreResult<()> {
        Ok(())
    }
    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>>;

    fn save_deliverable(&self, item: &DeliverableItem) -> CoreResult<()>;
    fn save_deliverable_for_tenant(
        &self,
        item: &DeliverableItem,
        _expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.save_deliverable(item)?;
        Ok(true)
    }
    fn delete_deliverables(&self, _session_id: &str) -> CoreResult<()> {
        Ok(())
    }
    fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>>;

    fn save_goal(&self, session_id: &str, goal: &SessionGoal) -> CoreResult<()>;
    fn save_goal_for_tenant(
        &self,
        session_id: &str,
        _expected_tenant: &str,
        goal: &SessionGoal,
    ) -> CoreResult<bool> {
        self.save_goal(session_id, goal)?;
        Ok(true)
    }
    fn delete_goal(&self, session_id: &str) -> CoreResult<()>;
    fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>>;

    fn save_workflow(&self, def: &WorkflowDefinition) -> CoreResult<()>;
    fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>>;

    fn save_workflow_run(&self, run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<()>;
    fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<WorkflowRunResult>>;
}
