//! Authorized workspace grants for in-process plugins. Neither filesystem
//! credentials nor the session authority are transferred to a consumer.
use agistack_plugin_sdk::native::{
    PluginHttpResponse, PrincipalContext, RuntimeResult, ScopedHostApi,
};
use std::{path::PathBuf, sync::Arc};

pub type WorkspaceUpdate = Arc<dyn Fn(Vec<PathBuf>, u32) + Send + Sync>;

#[async_trait::async_trait]
pub trait WorkspaceAccess: Send + Sync + 'static {
    async fn subscribe(
        &self,
        host: &ScopedHostApi,
        on_change: WorkspaceUpdate,
    ) -> RuntimeResult<()>;
    /// Consumers that previously followed only workspace switches can run
    /// with pinned legacy grants. Never register reload without its own grant.
    async fn subscribe_with_optional_reload(
        &self,
        host: &ScopedHostApi,
        on_change: WorkspaceUpdate,
    ) -> RuntimeResult<()> {
        self.subscribe(host, on_change).await
    }
    async fn session_roots(
        &self,
        host: &ScopedHostApi,
        roots: Vec<PathBuf>,
        principal: &PrincipalContext,
        sid: &str,
        create: bool,
    ) -> Result<Vec<PathBuf>, PluginHttpResponse>;
    fn validated_folders(&self, raw: &[String]) -> Result<Vec<PathBuf>, (u16, String)>;
}
