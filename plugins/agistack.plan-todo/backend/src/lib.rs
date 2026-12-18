//! Planning and todo services, read-only policy and wasm32/native plugin.
pub use agistack_plan_todo_contracts::{
    ExecutionMode, PersistedPlanState, PlanDocument, PlanStatus, TodoItem, TodoStatus,
    SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL,
};

#[cfg(any(feature = "in-host", test, target_arch = "wasm32"))]
mod catalog;
#[cfg(feature = "in-host")]
mod events;
#[cfg(feature = "in-host")]
mod handlers;
#[cfg(feature = "in-host")]
mod native;
#[cfg(feature = "in-host")]
mod policies;
#[cfg(feature = "in-host")]
mod routes;
#[cfg(feature = "in-host")]
mod service;
#[cfg(feature = "in-host")]
mod tools;

#[cfg(feature = "in-host")]
pub use native::{PlanTodoFactory, PlanTodoPlugin, PLUGIN_ID};
#[cfg(feature = "in-host")]
pub use policies::PlanModePolicy;
#[cfg(feature = "in-host")]
pub use service::{PlanPersistencePort, PlanService, SettlePlanOutcome, TodoService};
#[cfg(feature = "in-host")]
pub use tools::PlanTodoTools;

#[cfg(any(test, all(target_arch = "wasm32", not(feature = "in-host"))))]
mod guest;
