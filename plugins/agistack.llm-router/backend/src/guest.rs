//! The native adapter enforces grants and owns network credentials. Model
//! policy sees neither caller secrets nor a host transport handle.
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginManifestV2,
};
use serde_json::Value;

#[agistack_plugin(LlmRouterGuestFactory)]
#[derive(Default)]
pub struct LlmRouterGuest;

agistack_plugin_sdk::stream_service!(LlmRouterGuest, "llm-router");

#[async_trait(?Send)]
impl AgiStackPlugin for LlmRouterGuest {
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
            .then_some("llm-router")
    }

    async fn handle_event(
        &self,
        envelope: EventEnvelope,
        _: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        super::protocol::process(&envelope.topic, envelope.payload)
            .map_err(|reason| PluginError::new("invalid_protocol", reason))
    }
}
