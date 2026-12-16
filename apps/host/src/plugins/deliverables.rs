//! Expose only the card table and a fixed mount for non-desktop profiles.
use agistack_core::ports::CoreResult;
use agistack_deliverables::{DeliverableItem, DeliverableStore, FixedWorkspaceReview};
use agistack_dev_workspace::WorkspaceChangesService;
use agistack_dev_workspace_contracts::{RevertFileRequest, ReviewResponse};
use agistack_harness::StatePersistencePort;
use agistack_runtime::{
    PluginFactory, PluginManifestV2, PrincipalContext, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(test)]
pub use agistack_deliverables_contracts::DELIVERABLES_PLUGIN_ID;

pub struct DeliverablesFactory(agistack_deliverables::DeliverablesFactory);

impl DeliverablesFactory {
    pub fn new(
        workspace_root: PathBuf,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        let root = super::dev_workspace_registry::canonicalize_or_keep(&workspace_root);
        Self(agistack_deliverables::DeliverablesFactory::new(
            persistence.map(|p| Arc::new(CardStore(p)) as Arc<dyn DeliverableStore>),
            Arc::new(FixedReview {
                service: WorkspaceChangesService::new(&root),
                root,
                serial: Arc::default(),
            }),
        ))
    }
}

impl PluginFactory for DeliverablesFactory {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        self.0.build()
    }
}

struct CardStore(Arc<dyn StatePersistencePort>);

impl DeliverableStore for CardStore {
    fn save_deliverable(&self, item: &DeliverableItem) -> CoreResult<()> {
        self.0.save_deliverable(item)
    }
    fn save_deliverable_for_tenant(
        &self,
        item: &DeliverableItem,
        tenant: &str,
    ) -> CoreResult<bool> {
        self.0.save_deliverable_for_tenant(item, tenant)
    }
    fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>> {
        self.0.load_deliverables()
    }
    fn delete_deliverables(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_deliverables(session_id)
    }
}

struct FixedReview {
    service: WorkspaceChangesService,
    root: PathBuf,
    serial: Arc<tokio::sync::Mutex<()>>,
}

#[async_trait]
impl FixedWorkspaceReview for FixedReview {
    async fn review(
        &self,
        host: &ScopedHostApi,
        principal: &PrincipalContext,
        file: Option<RevertFileRequest>,
    ) -> ReviewResponse {
        if !matches!(host.runtime_profile(), "cloud" | "acp" | "headless")
            || !principal.is_platform_superadmin()
        {
            return ReviewResponse::Forbidden;
        }
        let service = self.service.clone();
        let root = self.root.clone();
        let serial = self.serial.clone().lock_owned().await;
        let host = host.clone();
        let principal = principal.clone();
        tokio::task::spawn_blocking(move || {
            let _serial = serial;
            let (permission, capability) = if file.is_some() {
                ("agistack.deliverables:write", "route:register:/revert")
            } else {
                ("agistack.deliverables:read", "route:register:/changes")
            };
            service.review(file.as_ref(), || {
                agistack_workspace_policy::dev_workspace_fs::validate_mounted_root(&root).is_ok()
                    && host
                        .check_principal_permission(&principal, permission)
                        .is_ok()
                    && host
                        .require_capability(&principal.tenant_id, capability)
                        .is_ok()
            })
        })
        .await
        .unwrap_or(ReviewResponse::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::DELIVERABLES_PLUGIN_ID;
    use crate::cli::HostProfile;
    use crate::plugins::{
        cloud_hardening_tests::call_plugin_json, test_support::boot_packaged_profile_with_agent,
    };
    use serde_json::json;
    use std::{fs, process::Command};

    #[tokio::test]
    async fn cloud_fixed_review_rejects_unmounted_folders_and_stale_content() {
        let dir = tempfile::tempdir().unwrap();
        let pm = boot_packaged_profile_with_agent(HostProfile::Cloud, dir.path()).await;
        let root = dir.path().join("workspace");
        pm.register_native_plugin(std::sync::Arc::new(super::DeliverablesFactory::new(
            root.clone(),
            None,
        )));
        pm.toggle_plugin(DELIVERABLES_PLUGIN_ID, true, false)
            .await
            .unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
        let path = root.join("note");
        let outside = dir.path().join("note");
        fs::write(&path, "shown").unwrap();
        fs::write(&outside, "private").unwrap();
        let (status, items) =
            call_plugin_json(pm.kernel(), DELIVERABLES_PLUGIN_ID, "GET", "/changes", None).await;
        assert_eq!(status, 200);
        let item = items
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == "note")
            .unwrap();
        let revert = |body| {
            call_plugin_json(
                pm.kernel(),
                DELIVERABLES_PLUGIN_ID,
                "POST",
                "/revert",
                Some(body),
            )
        };
        let mut forged = item.clone();
        forged["folder_root"] = json!(dir.path());
        assert_eq!(revert(forged).await.0, 409);
        assert_eq!(fs::read_to_string(&outside).unwrap(), "private");
        fs::write(&path, "changed").unwrap();
        assert_eq!(revert(item.clone()).await.0, 409);
        assert_eq!(fs::read_to_string(&path).unwrap(), "changed");
        pm.kernel().dispose().await;
    }
}
