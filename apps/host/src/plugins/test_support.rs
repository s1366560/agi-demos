//! Shared `#[cfg(test)]` helpers for `apps/host/src/plugins/*_tests.rs`.

use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;

use super::llm_and_tools::LLM_PLUGIN_ID;
use super::model_handle::BoundModelHandle;

/// Lightweight test factory providing optional `capability:llm` in unit tests
/// without clobbering custom mock models wired into `HarnessRuntime`.
pub(crate) struct TestLlmCapabilityFactory {
    bound_model: Option<Arc<dyn SurfaceModelPort>>,
}

impl TestLlmCapabilityFactory {
    /// Satisfy `capability:llm` without overwriting the `HarnessRuntime` mock model.
    pub(crate) fn passthrough() -> Arc<dyn PluginFactory> {
        Arc::new(Self { bound_model: None })
    }
}

struct TestLlmCapabilityPlugin {
    bound_model: Option<Arc<dyn SurfaceModelPort>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for TestLlmCapabilityPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            LLM_PLUGIN_ID,
            "Test LLM Capability",
            "0.2.0",
            PluginRuntimeKind::NativeModule,
        );
        m.provides = vec!["capability:llm".into()];
        m.permissions.required = vec!["llm:bind".into()];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        if let Some(port) = &self.bound_model {
            host.model_bind(
                "local",
                "test-model",
                false,
                None,
                Arc::new(BoundModelHandle(Arc::clone(port))),
            )?;
        }
        Ok(())
    }
}

impl PluginFactory for TestLlmCapabilityFactory {
    fn manifest(&self) -> PluginManifestV2 {
        TestLlmCapabilityPlugin { bound_model: None }.manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(TestLlmCapabilityPlugin {
            bound_model: self.bound_model.clone(),
        })
    }
}
