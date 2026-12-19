mod internal;
mod steer;
use agistack_bot_bridge::*;
use agistack_plugin_sdk::native::{
    PluginFactory, PluginManifestV2, PrincipalContext, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
pub use internal::TOPICS;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub const PLUGIN_ID: &str = "agistack.bot-agent-bridge";
pub const TOPIC: &str = "bot.agent.v1";
#[derive(Clone, Copy)]
pub struct AgentBridge;

pub fn shared_factory() -> impl PluginFactory {
    agistack_bot_bridge::shared_factory(AgentBridge)
}

impl PluginFactory for AgentBridge {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(*self)
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for AgentBridge {
    fn manifest(&self) -> PluginManifestV2 {
        PluginFactory::manifest(self)
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        agistack_bot_bridge::activate(*self, host)
    }
}

#[async_trait]
impl Transport for AgentBridge {
    fn topic(&self) -> &'static str {
        TOPIC
    }
    fn permission(&self) -> &'static str {
        "agistack.agent-runtime:write"
    }

    fn check_permission(&self, host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<()> {
        if host.has_stream_policy() || host.has_published_replacement() {
            return host.check_provider_permission(
                p,
                internal::PROVIDER,
                self.permission(),
                "agent.command.send_message",
            );
        }
        host.check_principal_permission(p, self.permission())
    }

    fn authorize(&self, host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<()> {
        // The bridge must remain capable of forwarding an explicit outcome.
        // Losing this grant while a turn is paused invalidates that channel.
        host.require_capability(&p.tenant_id, "event:request:agent.command.resolve_approval")
    }

    fn dependency(&self) -> Option<&'static str> {
        Some(internal::PROVIDER)
    }
    fn journaled(&self) -> bool {
        true
    }
    fn strict_journal(&self) -> bool {
        false
    }
    async fn list(&self, host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<Value> {
        let targets = internal::targets(host, p, None).await;
        Ok(json!({"status":"completed","text":"","targets":targets}))
    }
    async fn steer(
        &self,
        runtime: &Runtime,
        p: &PrincipalContext,
        req: Request,
    ) -> RuntimeResult<Value> {
        steer::steer_request(runtime, p, req).await
    }
    async fn recover(
        &self,
        host: &ScopedHostApi,
        p: &PrincipalContext,
        key: &str,
        run_id: Option<&str>,
    ) -> Value {
        internal::recover(host, p, key, run_id).await
    }

    async fn drive(
        &self,
        host: ScopedHostApi,
        p: PrincipalContext,
        req: Request,
        worker: Worker,
    ) -> Value {
        internal::drive(host, p, req, worker).await
    }
}
