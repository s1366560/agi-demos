//! Revoke before publishing. Keep the inverse only while the caller holds
//! the exclusive profile lock. Crashes, cancellation and ambiguous results
//! leave leases revoked, as do explicit grant changes.
use super::*;
use crate::config::patch::ProfilePatchFile;
use std::{collections::BTreeSet, fs};

pub(crate) struct RevokedLeases {
    removed: Rows,
    remaining: Vec<u8>,
    revision: u64,
}

impl PluginManager {
    pub(crate) fn revoke_ui_leases(&self, id: &str) -> Result<(), String> {
        self.stage_ui_revocation([id]).map(drop)
    }

    pub(crate) fn stage_ui_revocation<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<Option<RevokedLeases>, String> {
        let ids: BTreeSet<_> = ids.into_iter().collect();
        if ids.is_empty() {
            return Ok(None);
        }
        // Revoke the whole batch in one write, including consumers that pin
        // an affected dependency. A failed write cannot leave a partial batch.
        let (removed, keep): (Rows, Rows) = self
            .ui_leases
            .read_synced()?
            .into_iter()
            .partition(|(_, row)| row.pins.keys().any(|name| ids.contains(name.as_str())));
        if removed.is_empty() {
            return Ok(None);
        }
        let revision = self.patch.read().map_err(|_| UNAVAILABLE)?.revision;
        let remaining = self.ui_leases.save(&keep)?;
        Ok(Some(RevokedLeases {
            removed,
            remaining,
            revision,
        }))
    }

    /// Called only after rolling back the draft, restoring staged files and
    /// completing any vault recovery. Never try to repair an uncertain profile.
    pub(crate) fn restore_ui_revocation(
        &self,
        undo: Option<RevokedLeases>,
        error: &str,
    ) -> Result<(), String> {
        let Some(undo) = undo else { return Ok(()) };
        // publish_patch returns CONFIG_SAVE_FAILED on I/O failure. The
        // install variant can also return the atomic ledger writer's error.
        if !(error == "CONFIG_SAVE_FAILED" || error.starts_with("agipkg: "))
            || !self.unpublished(&undo)
        {
            return Ok(());
        }
        self.artifact_cache.bump_trust_store_generation();
        let now = now_ms()?;
        let mut rows: Rows = serde_json::from_slice(&undo.remaining).map_err(|_| UNAVAILABLE)?;
        let before = rows.len();
        rows.extend(undo.removed.into_iter().filter(|(key, lease)| {
            lease.expires_at_ms > now && self.lease_snapshot(key, lease).is_some()
        }));
        if rows.len() != before {
            self.ui_leases.save(&rows)?;
        }
        Ok(())
    }

    fn unpublished(&self, undo: &RevokedLeases) -> bool {
        let absent = |suffix| {
            matches!(
                fs::symlink_metadata(self.patch_path.with_extension(suffix)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            )
        };
        if !absent("rollback") || !absent("cleanup") || self.patch_revision() != Ok(undo.revision) {
            return false;
        }
        let disk_unchanged = {
            let (Ok(patch), Ok(ledger)) = (self.patch.read(), self.ledger.read()) else {
                return false;
            };
            ProfilePatchFile::try_load(&self.patch_path).is_ok_and(|p| p == patch.current)
                && serde_json::to_vec_pretty(&*ledger)
                    .is_ok_and(|v| fs::read(&self.ledger_path).is_ok_and(|disk| disk == v))
        };
        disk_unchanged && self.ui_leases.matches_persisted(&undo.remaining)
    }
}
