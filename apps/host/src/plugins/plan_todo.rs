//! Restrict the profile's state port to the plan and todo tables before
//! handing it to the native factory.
use std::sync::Arc;

use agistack_core::ports::CoreResult;
use agistack_harness::StatePersistencePort;
use agistack_plan_todo::{PersistedPlanState, PlanPersistencePort, TodoItem};
use agistack_runtime::{PluginFactory, PluginManifestV2, ZeroPrivilegePlugin};

#[cfg(test)]
pub use agistack_plan_todo::{PlanTodoPlugin, PLUGIN_ID};

pub struct PlanTodoFactory(agistack_plan_todo::PlanTodoFactory);

pub(super) fn adapt_plan_store(
    store: Arc<dyn StatePersistencePort>,
) -> Arc<dyn PlanPersistencePort> {
    Arc::new(PlanStore(store))
}

impl PlanTodoFactory {
    pub fn new(store: Option<Arc<dyn StatePersistencePort>>) -> Self {
        Self(agistack_plan_todo::PlanTodoFactory::new(
            store.map(adapt_plan_store),
        ))
    }
}

impl PluginFactory for PlanTodoFactory {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        self.0.build()
    }
}

struct PlanStore(Arc<dyn StatePersistencePort>);

impl PlanPersistencePort for PlanStore {
    fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>> {
        self.0.load_plan_states()
    }
    fn save_plan_state(&self, state: &PersistedPlanState) -> CoreResult<()> {
        self.0.save_plan_state(state)
    }
    fn save_plan_state_for_tenant(
        &self,
        state: &PersistedPlanState,
        tenant: &str,
    ) -> CoreResult<bool> {
        self.0.save_plan_state_for_tenant(state, tenant)
    }
    fn delete_plan_state(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_plan_state(session_id)
    }
    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>> {
        self.0.load_todos()
    }
    fn save_todos(&self, session_id: &str, items: &[TodoItem]) -> CoreResult<()> {
        self.0.save_todos(session_id, items)
    }
    fn save_todos_for_tenant(
        &self,
        session_id: &str,
        tenant: &str,
        items: &[TodoItem],
    ) -> CoreResult<bool> {
        self.0.save_todos_for_tenant(session_id, tenant, items)
    }
    fn delete_todos(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_todos(session_id)
    }
}
