#![cfg(feature = "in-host")]

use agistack_runtime::{
    PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;

pub struct MockReboundPublisher;

#[async_trait]
impl ZeroPrivilegePlugin for MockReboundPublisher {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.llm.publisher",
            "Test Rebound Publisher",
            "0.1.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec![
            "event:publish:llm.model.rebound".into(),
            "event:publish:llm.realtime.rebound".into(),
            "event:publish:agent.session.deleted".into(),
        ];
        m
    }

    async fn activate(&self, _host: &ScopedHostApi) -> RuntimeResult<()> {
        Ok(())
    }
}
