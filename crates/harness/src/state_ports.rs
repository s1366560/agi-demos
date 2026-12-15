//! Persistence operations supplied by the active profile. Plugin adapters
//! expose only their own subset of this host-side port.

use agistack_core::ports::CoreResult;
use serde::{Deserialize, Serialize};

use agistack_deliverables_contracts::DeliverableDto;
use agistack_orchestration_contracts::SessionGoal;
use agistack_plan_todo_contracts::{PersistedPlanState, TodoItem};
use agistack_workflows_contracts::{WorkflowDefinition, WorkflowRunResult};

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

    fn save_deliverable(&self, item: &DeliverableDto) -> CoreResult<()>;
    fn save_deliverable_for_tenant(
        &self,
        item: &DeliverableDto,
        _expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.save_deliverable(item)?;
        Ok(true)
    }
    fn delete_deliverables(&self, _session_id: &str) -> CoreResult<()> {
        Ok(())
    }
    fn load_deliverables(&self) -> CoreResult<Vec<DeliverableDto>>;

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

/// Only the goal and workflow persistence methods are shared with the
/// corresponding plugin. The underlying profile port stays private.
struct GoalStorage(std::sync::Arc<dyn StatePersistencePort>);
struct WorkflowStorage(std::sync::Arc<dyn StatePersistencePort>);

pub fn goal_storage(
    store: std::sync::Arc<dyn StatePersistencePort>,
) -> std::sync::Arc<dyn agistack_orchestration_contracts::GoalStore> {
    std::sync::Arc::new(GoalStorage(store))
}

pub fn workflow_storage(
    store: std::sync::Arc<dyn StatePersistencePort>,
) -> std::sync::Arc<dyn agistack_workflows_contracts::WorkflowStore> {
    std::sync::Arc::new(WorkflowStorage(store))
}

impl agistack_orchestration_contracts::GoalStore for GoalStorage {
    fn save_goal(&self, session_id: &str, goal: &SessionGoal) -> CoreResult<()> {
        self.0.save_goal(session_id, goal)
    }
    fn save_goal_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        goal: &SessionGoal,
    ) -> CoreResult<bool> {
        self.0
            .save_goal_for_tenant(session_id, expected_tenant, goal)
    }
    fn delete_goal(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_goal(session_id)
    }
    fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>> {
        self.0.load_goals()
    }
}

impl agistack_workflows_contracts::WorkflowStore for WorkflowStorage {
    fn save_workflow(&self, def: &WorkflowDefinition) -> CoreResult<()> {
        self.0.save_workflow(def)
    }
    fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>> {
        self.0.load_workflows()
    }
    fn save_workflow_run(&self, run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<()> {
        self.0.save_workflow_run(run, created_at_ms)
    }
    fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<WorkflowRunResult>> {
        self.0.load_workflow_runs(limit)
    }
}
