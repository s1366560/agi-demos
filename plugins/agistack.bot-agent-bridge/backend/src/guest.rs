//! Run policy for a private Agent command. No direct session or credential access.
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginManifestV2,
};
use serde_json::Value;

#[agistack_plugin(AgentBridgeGuestFactory)]
#[derive(Default)]
pub struct AgentBridgeGuest;

agistack_plugin_sdk::stream_service!(AgentBridgeGuest, "bot-agent-bridge");

#[async_trait(?Send)]
impl AgiStackPlugin for AgentBridgeGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }
    async fn activate(&mut self, _: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    fn service(&self, operation: &str) -> Option<&'static str> {
        Self::build_manifest()
            .permissions
            .required
            .iter()
            .any(|grant| grant == operation)
            .then_some("bot-agent-bridge")
    }

    async fn handle_event(
        &self,
        envelope: EventEnvelope,
        _: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        super::policy::process(&envelope.topic, envelope.payload)
            .map_err(|reason| PluginError::new("invalid_protocol", reason))
    }
}
