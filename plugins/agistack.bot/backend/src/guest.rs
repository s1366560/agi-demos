//! Versioned Bot intake and execution policy. The host adapter owns authorization and effects.
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginManifestV2,
};
use serde_json::Value;

#[agistack_plugin(BotGuestFactory)]
#[derive(Default)]
pub struct BotGuest;

agistack_plugin_sdk::stream_service!(BotGuest, "bot");

#[async_trait(?Send)]
impl AgiStackPlugin for BotGuest {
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
            .then_some("bot")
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
