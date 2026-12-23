//! Shared plugin surface. Only the in-host adapter links the host kernel.
pub use agistack_plugin_abi::{
    CallContext, EventEnvelope, PluginActivation, PluginError, PluginExecution, PluginHttpRequest,
    PluginHttpResponse, PluginManifestV2, PluginRuntimeSpec,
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

    fn service(&self, _operation: &str) -> Option<&'static str> {
        None
    }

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

/// Opt a module into a versioned continuation. Only operation metadata crosses
/// the guest boundary. The caller, arguments and result stay with the caller's
/// scoped adapter. A plain guest without this opt-in remains self-contained.
#[macro_export]
macro_rules! delegate_service {
    ($plugin:ident, $factory:ident, $name:literal) => {
        $crate::service_adapter!($plugin, $factory, $name);
        #[unsafe(export_name = concat!("__agistack_service_v1_", $name))]
        pub extern "C" fn service_marker() {}
    };
}

/// Declare a service with optional package-owned, import-free operations.
#[macro_export]
macro_rules! service_adapter {
    ($plugin:ident, $factory:ident, $name:literal $(, $dispatch:path)?) => {
        #[$crate::agistack_plugin($factory)]
        #[derive(Default)]
        pub struct $plugin;

        #[$crate::async_trait(?Send)]
        impl $crate::AgiStackPlugin for $plugin {
            fn manifest() -> $crate::PluginManifestV2 {
                Self::build_manifest()
            }
            async fn activate(
                &mut self,
                _: &$crate::GuestHostApi,
            ) -> Result<(), $crate::PluginError> {
                Ok(())
            }
            fn service(&self, operation: &str) -> Option<&'static str> {
                static OPS: std::sync::OnceLock<std::collections::BTreeSet<String>> =
                    std::sync::OnceLock::new();
                let ops = OPS.get_or_init(|| {
                    let manifest = Self::build_manifest();
                    manifest
                        .permissions
                        .required
                        .into_iter()
                        .chain(manifest.permissions.optional)
                        .collect()
                });
                ops.iter()
                    .any(|cap| {
                        cap == operation
                            || cap
                                .strip_suffix('*')
                                .is_some_and(|prefix| operation.starts_with(prefix))
                    })
                    .then_some($name)
            }
            $(
                async fn handle_event(&self, env: $crate::EventEnvelope, _: &$crate::GuestHostApi)
                    -> Result<serde_json::Value, $crate::PluginError> {
                    $dispatch(&env.topic, env.payload)
                        .ok_or_else(|| $crate::PluginError::new("INVALID_OPERATION", "invalid policy input"))
                }
            )?
        }
    };
}

/// Opt in to the pure stream policy transport. Calls are delivered via
/// handle_event with no guest imports. The adapter owns all transport state.
#[macro_export]
macro_rules! stream_service {
    ($plugin:ident, $name:literal) => {
        #[unsafe(export_name = concat!("__agistack_service_v1_", $name))]
        pub extern "C" fn service_marker() {}
        #[unsafe(export_name = concat!("__agistack_stream_v1_", $name))]
        pub extern "C" fn stream_marker() {}
    };
}
