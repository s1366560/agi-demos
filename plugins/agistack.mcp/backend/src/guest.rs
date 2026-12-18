//! Transport authority and credentials stay inside the host adapter.
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginManifestV2,
};
use serde_json::Value;

#[agistack_plugin(McpGuestFactory)]
#[derive(Default)]
pub struct McpGuest;

agistack_plugin_sdk::stream_service!(McpGuest, "mcp");

#[async_trait(?Send)]
impl AgiStackPlugin for McpGuest {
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
            .then_some("mcp")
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
