use agistack_plugin_sdk::{
    agistack_plugin, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError, PluginManifestV2,
};
use serde_json::Value;

#[agistack_plugin(WorkspaceToolsGuestFactory)]
#[derive(Default)]
pub struct WorkspaceToolsGuest;

#[agistack_plugin_sdk::async_trait(?Send)]
impl AgiStackPlugin for WorkspaceToolsGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    fn service(&self, operation: &str) -> Option<&'static str> {
        static OPS: std::sync::OnceLock<std::collections::BTreeSet<String>> =
            std::sync::OnceLock::new();
        let permitted = OPS.get_or_init(|| {
            let manifest = Self::build_manifest();
            manifest
                .permissions
                .required
                .into_iter()
                .chain(manifest.permissions.optional)
                .collect()
        });
        permitted.contains(operation).then_some("tools-workspace")
    }

    async fn handle_event(
        &self,
        env: EventEnvelope,
        _: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        crate::policy::dispatch(&env.topic, env.payload)
            .ok_or_else(|| PluginError::new("INVALID_OPERATION", "invalid workspace policy input"))
    }
}

agistack_plugin_sdk::stream_service!(WorkspaceToolsGuest, "tools-workspace");
