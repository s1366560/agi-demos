//! Shared plugin surface. Only the in-host adapter links the host kernel.
pub use agistack_plugin_abi::{
    CallContext, EventEnvelope, PluginError, PluginHttpRequest, PluginHttpResponse,
    PluginManifestV2,
};
pub use agistack_plugin_sdk_macros::{agistack_plugin, plugin_manifest};
pub use async_trait::async_trait;
use serde_json::Value;

#[cfg(feature = "in-host")]
pub mod native;
#[cfg(feature = "in-host")]
pub use native::GuestHostApi;

#[cfg(not(feature = "in-host"))]
pub mod guest;
#[cfg(not(feature = "in-host"))]
pub use guest::GuestHostApi;

#[doc(hidden)]
pub fn decode_manifest(source: &str) -> PluginManifestV2 {
    serde_json::from_str(source).expect("validated plugin manifest generated at compile time")
}

#[cfg_attr(feature = "in-host", async_trait)]
#[cfg_attr(not(feature = "in-host"), async_trait(?Send))]
pub trait AgiStackPlugin: Default + 'static {
    fn manifest() -> PluginManifestV2;

    async fn activate(&mut self, host: &GuestHostApi) -> Result<(), PluginError>;

    async fn handle_route(
        &self,
        _req: PluginHttpRequest,
        _host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        Ok(PluginHttpResponse::not_found())
    }

    async fn handle_event(
        &self,
        _env: EventEnvelope,
        _host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }

    async fn handle_tool(
        &self,
        tool: &str,
        _args: Value,
        _ctx: CallContext,
        _host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        Err(PluginError::not_implemented(tool))
    }

    fn fold_projection(
        &self,
        _projection_id: &str,
        state: Value,
        _event: &Value,
    ) -> Result<Value, PluginError> {
        Ok(state)
    }
}

#[cfg(not(feature = "in-host"))]
#[doc(hidden)]
#[macro_export]
macro_rules! export_native {
    ($plugin:ty, $factory:ident) => {};
}

#[cfg(feature = "in-host")]
#[doc(hidden)]
#[macro_export]
macro_rules! export_guest {
    ($plugin:ty) => {};
}
