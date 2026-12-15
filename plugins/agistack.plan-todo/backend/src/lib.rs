//! Planning and todo services, read-only policy and native plugin.
mod policies;
mod service;
mod tools;

pub use agistack_plan_todo_contracts::{
    ExecutionMode, PersistedPlanState, PlanDocument, PlanStatus, TodoItem, TodoStatus,
    SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL,
};
pub use policies::PlanModePolicy;
pub use service::{PlanPersistencePort, PlanService, SettlePlanOutcome, TodoService};
pub use tools::PlanTodoTools;

#[cfg(feature = "in-host")]
mod events;
#[cfg(feature = "in-host")]
mod handlers;
#[cfg(feature = "in-host")]
mod native;
#[cfg(feature = "in-host")]
mod routes;
#[cfg(feature = "in-host")]
pub use native::{PlanTodoFactory, PlanTodoPlugin, PLUGIN_ID};
