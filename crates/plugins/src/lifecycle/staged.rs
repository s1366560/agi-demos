//! A private view of an in-flight set of runtime row changes. The snapshot
//! belongs only to this profile transaction and is never logged or serialized.
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use agistack_runtime::{
    host_api::{LifecycleBatch, LifecycleView},
    volatile::LiveSettings,
};

use crate::config::commit::RECOVERY_PENDING;
use crate::manager::PluginManager;

struct PreviousRow {
    grants: Vec<String>,
    live: Option<LiveSettings>,
}

pub(super) struct StagedLifecycle<'a> {
    manager: &'a PluginManager,
    notifications: LifecycleBatch,
    before: BTreeMap<String, PreviousRow>,
}

impl PluginManager {
    /// The caller holds the profile lock through commit or rollback.
    pub(super) fn stage_lifecycle<'a>(
        &self,
        rows: impl Iterator<Item = &'a str>,
    ) -> Result<StagedLifecycle<'_>, String> {
        // Freeze affected live cells before reading any snapshot. The
        // lifecycle guard releases them on success, rollback or cancellation.
        let rows: BTreeSet<_> = rows.collect();
        let notifications = self
            .kernel
            .defer_lifecycle(rows.iter().copied())
            .map_err(|e| e.to_string())?;
        let mut before = BTreeMap::new();
        for id in rows {
            let live = self
                .runtime()
                .settings()
                .snapshot_live(&format!("plugin:{id}"))?;
            let grants = self.kernel.permissions().plugin_grants(id);
            before.insert(id.to_owned(), PreviousRow { grants, live });
        }
        Ok(StagedLifecycle {
            manager: self,
            notifications,
            before,
        })
    }
}

impl StagedLifecycle<'_> {
    pub(super) fn preserve_executions(&self, row: &str) -> Result<(), String> {
        self.notifications
            .preserve_executions(row)
            .map_err(|e| e.to_string())
    }

    pub(super) fn retire_provider(
        &self,
        next: &agistack_runtime::PluginManifestV2,
    ) -> Result<(), String> {
        self.notifications
            .retire_provider(next)
            .map_err(|e| e.to_string())
    }

    pub(super) fn view(&self) -> LifecycleView {
        self.notifications.view()
    }

    /// Apply only to unchanged implementations that were reactivated in the draft.
    pub(super) fn restore_live(&mut self, unloaded: &[String]) -> Result<(), String> {
        for id in unloaded.iter().rev() {
            let row = self.before.get_mut(id).ok_or(RECOVERY_PENDING)?;
            if let Some(snapshot) = &row.live {
                let settings = self.manager.runtime().settings();
                settings
                    .restore_live(snapshot)
                    .map_err(|_| RECOVERY_PENDING)?;
            }
        }
        Ok(())
    }

    pub(super) async fn remount(&mut self, unloaded: &[String]) -> Result<(), String> {
        for id in unloaded.iter().rev() {
            let grants = self.before.get(id).ok_or(RECOVERY_PENDING)?.grants.clone();
            self.manager.activate_with_grants(id, Some(grants)).await?;
            self.restore_live(std::slice::from_ref(id))?;
        }
        Ok(())
    }

    pub(super) async fn rollback(self) {
        self.notifications.rollback().await;
    }

    /// Detach under the lock. Deliver after unlocking so subscribers can
    /// safely read the committed profile or initiate another transaction.
    pub(super) fn commit(self) -> impl Future<Output = ()> + Send + 'static {
        self.notifications.commit()
    }
}
