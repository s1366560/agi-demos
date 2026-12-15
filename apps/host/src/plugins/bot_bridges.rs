//! Independent Bot protocol transports, registered and unloaded separately.
pub use agistack_bot_acp::ACP_ENDPOINT_SOURCE;
use agistack_runtime::PluginFactory;
use std::sync::Arc;

pub fn factories() -> Vec<Arc<dyn PluginFactory>> {
    vec![
        Arc::new(agistack_bot_agent_bridge::AgentBridge),
        Arc::new(agistack_bot_acp::AcpBridge),
    ]
}

#[cfg(test)]
mod tests;
