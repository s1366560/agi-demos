//! Scoped implementations for signed task packages. Registering a factory
//! grants no permissions and does not start a plugin or a scheduler.

use super::{
    orchestration::OrchestrationFactory, plan_todo::PlanTodoFactory, workflows::WorkflowsFactory,
    PackagedPluginsInput,
};
use agistack_plugins::PluginManager;
use std::sync::Arc;

pub(super) fn register(manager: &Arc<PluginManager>, input: &PackagedPluginsInput) {
    let kernel = manager.kernel();
    kernel.register_guest_service("bot", Arc::new(agistack_bot::BotFactory));
    kernel.register_guest_service(
        "bot-agent-bridge",
        Arc::new(agistack_bot_agent_bridge::AgentBridge),
    );
    kernel.register_guest_service("bot-acp", Arc::new(agistack_bot_acp::AcpBridge));
    kernel.register_guest_service(
        "plan-todo",
        Arc::new(PlanTodoFactory::new(Some(input.state_persistence.clone()))),
    );
    kernel.register_guest_service(
        "orchestration",
        Arc::new(OrchestrationFactory::new(
            Some(input.state_persistence.clone()),
            Some(input.schedule_persistence.clone()),
        )),
    );
    kernel.register_guest_service(
        "workflows",
        Arc::new(WorkflowsFactory::new(
            input.workspace_root.clone(),
            Some(input.state_persistence.clone()),
        )),
    );
}
