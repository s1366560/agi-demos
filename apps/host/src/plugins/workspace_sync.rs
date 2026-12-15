use super::dev_workspace_registry::DesktopFolders;
use agistack_dev_workspace::workspace_sync::{self, ReloadPolicy};
use agistack_runtime::{PluginHttpResponse, PrincipalContext, RuntimeResult, ScopedHostApi};
use std::path::PathBuf;
/// Shared, restricted native workspace authority. All authorization requests
/// run with the subscribing plugin's scoped host handle.
pub(super) struct WorkspaceAdapter;

#[async_trait::async_trait]
impl agistack_dev_workspace_contracts::WorkspaceAccess for WorkspaceAdapter {
    async fn subscribe(
        &self,
        host: &ScopedHostApi,
        on_change: agistack_dev_workspace_contracts::WorkspaceUpdate,
    ) -> RuntimeResult<()> {
        workspace_sync::subscribe::<DesktopFolders>(host, on_change, ReloadPolicy::Required).await
    }

    async fn subscribe_with_optional_reload(
        &self,
        host: &ScopedHostApi,
        on_change: agistack_dev_workspace_contracts::WorkspaceUpdate,
    ) -> RuntimeResult<()> {
        workspace_sync::subscribe::<DesktopFolders>(host, on_change, ReloadPolicy::IfGranted).await
    }

    async fn session_roots(
        &self,
        host: &ScopedHostApi,
        roots: Vec<PathBuf>,
        principal: &PrincipalContext,
        sid: &str,
        create: bool,
    ) -> Result<Vec<PathBuf>, PluginHttpResponse> {
        workspace_sync::session_roots::<DesktopFolders>(host, roots, principal, sid, create).await
    }

    fn validated_folders(&self, raw: &[String]) -> Result<Vec<PathBuf>, (u16, String)> {
        agistack_dev_workspace::validated_folders::<DesktopFolders>(raw)
    }
}
