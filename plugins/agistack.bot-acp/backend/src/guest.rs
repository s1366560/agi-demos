use agistack_plugin_sdk::{
    agistack_plugin, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError, PluginManifestV2,
};
use serde_json::Value;

#[agistack_plugin(AcpBridgeGuestFactory)]
#[derive(Default)]
pub struct AcpBridgeGuest;

#[agistack_plugin_sdk::async_trait(?Send)]
impl AgiStackPlugin for AcpBridgeGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    fn service(&self, operation: &str) -> Option<&'static str> {
        let manifest = Self::build_manifest();
        manifest
            .permissions
            .required
            .iter()
            .chain(&manifest.permissions.optional)
            .any(|cap| cap == operation)
            .then_some("bot-acp")
    }

    async fn handle_event(
        &self,
        env: EventEnvelope,
        _: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        crate::policy::dispatch(&env.topic, env.payload)
            .ok_or_else(|| PluginError::new("INVALID_OPERATION", "invalid ACP operation"))
    }
}

agistack_plugin_sdk::stream_service!(AcpBridgeGuest, "bot-acp");
