mod acp;
use agistack_plugin_sdk::native::sandbox_duplex::{WorkspaceAccess, DUPLEX_CAPABILITY};
use std::collections::BTreeMap;
use tokio::time::Instant;
pub const ACP_ENDPOINT_SOURCE: (&str, &str) = (PLUGIN_ID, "AGISTACK_BOT_ACP_ENDPOINTS");
use agistack_bot_bridge::*;
use agistack_plugin_sdk::native::{
    PluginFactory, PluginManifestV2, PrincipalContext, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub const PLUGIN_ID: &str = "agistack.bot-acp";
pub const TOPIC: &str = "bot.acp.v1";
#[derive(Clone, Copy)]
pub struct AcpBridge;

pub fn shared_factory() -> impl PluginFactory {
    agistack_bot_bridge::shared_factory(AcpBridge)
}

impl PluginFactory for AcpBridge {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = crate::manifest();
        manifest.runtime.parallel = false;
        manifest
    }
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(*self)
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for AcpBridge {
    fn manifest(&self) -> PluginManifestV2 {
        PluginFactory::manifest(self)
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        agistack_bot_bridge::activate(*self, host)
    }
}

#[async_trait]
impl Transport for AcpBridge {
    fn topic(&self) -> &'static str {
        TOPIC
    }
    fn permission(&self) -> &'static str {
        "agistack.bot-acp:use"
    }

    fn journaled(&self) -> bool {
        true
    }
    fn authorize(&self, host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<()> {
        acp::authorize(host, p)
    }
    async fn validate_start(
        &self,
        host: &ScopedHostApi,
        p: &PrincipalContext,
        req: &Request,
    ) -> RuntimeResult<Option<u64>> {
        acp::validate_start(host, p, req).await.map(Some)
    }
    async fn list(&self, host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<Value> {
        acp::list(host, p).await
    }

    async fn drive(
        &self,
        host: ScopedHostApi,
        p: PrincipalContext,
        req: Request,
        worker: Worker,
    ) -> Value {
        acp::drive(host, p, req, worker).await
    }
}
