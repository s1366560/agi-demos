//! Storage boundary for goals and scheduled triggers.
use agistack_core::ports::CoreResult;
use agistack_schedule::ScheduleSpec;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGoal {
    pub title: String,
    pub acceptance_criteria: Vec<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedSchedule {
    pub id: String,
    pub scope_id: String,
    pub title: String,
    pub prompt: String,
    pub spec: ScheduleSpec,
    pub next_fire_at_ms: Option<i64>,
    pub active: bool,
}

/// Persistence adapter for surviving schedules across host restarts (SQLite / Postgres).
pub trait SchedulePersistencePort: Send + Sync {
    fn save_schedule(&self, record: &ManagedSchedule) -> CoreResult<()>;
    fn load_schedules(&self) -> CoreResult<Vec<ManagedSchedule>>;
    fn cancel_schedule(&self, id: &str, now_ms: i64) -> CoreResult<bool>;
    fn claim_schedule_fire(
        &self,
        id: &str,
        expected_due_ms: i64,
        next_fire_at_ms: Option<i64>,
        now_ms: i64,
    ) -> CoreResult<bool>;
}

pub trait GoalStore: Send + Sync {
    fn save_goal(&self, session_id: &str, goal: &SessionGoal) -> CoreResult<()>;
    fn save_goal_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        goal: &SessionGoal,
    ) -> CoreResult<bool>;
    fn delete_goal(&self, session_id: &str) -> CoreResult<()>;
    fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>>;
}
