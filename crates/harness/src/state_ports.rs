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
    fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>>;

    fn save_todos(&self, session_id: &str, items: &[TodoItem]) -> CoreResult<()>;
    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>>;

    fn save_deliverable(&self, item: &DeliverableItem) -> CoreResult<()>;
    fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>>;

    fn save_goal(&self, session_id: &str, goal: &SessionGoal) -> CoreResult<()>;
    fn delete_goal(&self, session_id: &str) -> CoreResult<()>;
    fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>>;

    fn save_workflow(&self, def: &WorkflowDefinition) -> CoreResult<()>;
    fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>>;

    fn save_workflow_run(&self, run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<()>;
    fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<WorkflowRunResult>>;
}
