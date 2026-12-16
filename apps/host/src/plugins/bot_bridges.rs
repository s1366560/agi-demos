//! Independent Bot protocol transports (distributed via Plugin Market).
pub const ACP_ENDPOINT_SOURCE: (&str, &str) = ("agistack.bot-acp", "AGISTACK_BOT_ACP_ENDPOINTS");
use agistack_runtime::PluginFactory;
use std::sync::Arc;

pub fn factories() -> Vec<Arc<dyn PluginFactory>> {
    Vec::new()
}

#[cfg(test)]
mod tests;
