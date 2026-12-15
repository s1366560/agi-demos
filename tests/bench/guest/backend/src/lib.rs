//! Same increment function as the QuickJS guest, compiled for both Rust targets.
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, CallContext, EventEnvelope, GuestHostApi,
    PluginError, PluginManifestV2,
};
use serde_json::{json, Value};

#[agistack_plugin(IncrementFactory)]
#[derive(Default)]
pub struct Increment;

fn increment(input: Value) -> Value {
    json!({"n":input["n"].as_u64().unwrap() + 1})
}

#[cfg_attr(feature = "in-host", async_trait)]
#[cfg_attr(not(feature = "in-host"), async_trait(?Send))]
impl AgiStackPlugin for Increment {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }
    async fn activate(&mut self, _: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }
    async fn handle_tool(
        &self,
        _: &str,
        args: Value,
        _: CallContext,
        _: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        Ok(increment(args))
    }
    async fn handle_event(
        &self,
        event: EventEnvelope,
        _: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        Ok(increment(event.payload))
    }
}
