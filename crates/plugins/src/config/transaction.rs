//! Profile-wide CAS. The async mutex serializes one manager. A separate file
//! lock spans Vault recovery, activation, publication and compensation across
//! managers, including while atomic rename changes the patch's inode.

use std::fs::{self, File};
use std::ops::Deref;
use std::path::Path;

use crate::config::commit::RECOVERY_PENDING;
use crate::config::patch::ProfilePatchFile;
use crate::manager::PluginManager;

const REVISION_CONFLICT: &str = "plugin_manager/revision_conflict";
const SAVE_ERROR: &str = "CONFIG_SAVE_FAILED";

// Explicitly unlock before releasing the local mutex. During process creation
// a second descriptor can briefly outlive the writer, even with close-on-exec.
pub(crate) struct ProfileLock(File);

impl Drop for ProfileLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

fn lock_file(path: &Path) -> Result<ProfileLock, String> {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
        .map_err(|_| SAVE_ERROR)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| REVISION_CONFLICT)?;
    Ok(ProfileLock(file))
}

/// A pending rollback contains only the previous secret-free patch bytes.
/// An empty backup indicates that there was no patch before the transaction.
fn restore_pending(path: &Path) -> Result<(), String> {
    let rollback = path.with_extension("rollback");
    let Some(bytes) = ProfilePatchFile::read_bytes(&rollback)? else {
        return Ok(());
    };
    if bytes.is_empty() {
        match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(RECOVERY_PENDING.into())
            }
            _ => {}
        }
        fs::remove_file(rollback).map_err(|_| RECOVERY_PENDING.into())
    } else {
        ProfilePatchFile::from_bytes(Some(&bytes))?.validate_supported()?;
        fs::rename(rollback, path).map_err(|_| RECOVERY_PENDING.into())
    }
}

/// Keep the unmodified byte snapshot separate from in-memory migrations,
/// such as renaming a legacy capability before the next successful commit.
pub(crate) struct ProfileState {
    pub(crate) current: ProfilePatchFile,
    original: Option<Vec<u8>>,
}

impl Deref for ProfileState {
    type Target = ProfilePatchFile;

    fn deref(&self) -> &Self::Target {
        &self.current
    }
}

impl ProfileState {
    pub(crate) fn load(path: &Path) -> Self {
        Self::try_load(path).unwrap_or_else(|_| Self {
            current: ProfilePatchFile {
                version: 0,
                ..ProfilePatchFile::default()
            },
            original: None,
        })
    }

    fn try_load(path: &Path) -> Result<Self, String> {
        if path
            .with_extension("rollback")
            .try_exists()
            .map_err(|_| RECOVERY_PENDING)?
        {
            let _file = lock_file(path)?;
            restore_pending(path)?;
        }
        let original = ProfilePatchFile::read_bytes(path)?;
        let current = ProfilePatchFile::from_bytes(original.as_deref())?;
        Ok(Self { current, original })
    }
}

pub(crate) struct PatchTransaction {
    pub(crate) next: ProfilePatchFile,
}

impl PluginManager {
    pub(crate) async fn lock_profile(
        &self,
    ) -> Result<(ProfileLock, tokio::sync::MutexGuard<'_, ()>), String> {
        self.lock_profile_inner(false).await
    }

    pub(crate) async fn lock_profile_inner(
        &self,
        scan: bool,
    ) -> Result<(ProfileLock, tokio::sync::MutexGuard<'_, ()>), String> {
        let local = self.config_serial.lock().await;
        let file = lock_file(&self.patch_path)?;
        // Resolve installed templates before validating a profile with extra rows.
        if scan {
            self.scan_installed_disk_packages();
        }
        self.patch_revision()?;
        {
            let patch = self.patch.read().map_err(|_| RECOVERY_PENDING)?;
            if ProfilePatchFile::read_bytes(&self.patch_path)? != patch.original {
                return Err(REVISION_CONFLICT.into());
            }
        }
        self.recover_row_removal().await?;
        Ok((file, local))
    }

    pub fn patch_revision(&self) -> Result<u64, String> {
        let patch = self.patch.read().map_err(|_| RECOVERY_PENDING)?;
        if self
            .patch_path
            .with_extension("rollback")
            .try_exists()
            .map_err(|_| RECOVERY_PENDING)?
        {
            return Err(RECOVERY_PENDING.into());
        }
        patch.validate_supported()?;
        self.validate_instances(&patch)?;
        Ok(patch.revision)
    }

    pub(crate) fn begin_patch(
        &self,
        expected_patch_revision: Option<u64>,
    ) -> Result<PatchTransaction, String> {
        let mut next = self
            .patch
            .read()
            .map_err(|_| RECOVERY_PENDING)?
            .current
            .clone();
        if expected_patch_revision.is_some_and(|revision| revision != next.revision) {
            return Err(REVISION_CONFLICT.into());
        }
        next.revision = next.revision.checked_add(1).ok_or(REVISION_CONFLICT)?;
        Ok(PatchTransaction { next })
    }

    pub(crate) fn publish_patch(&self, tx: PatchTransaction) -> Result<(), String> {
        self.publish(tx, None)
    }

    pub(crate) fn publish_patch_with(
        &self,
        tx: PatchTransaction,
        mut apply: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        self.publish(tx, Some(&mut apply))
    }

    fn publish(
        &self,
        tx: PatchTransaction,
        apply: Option<&mut dyn FnMut() -> Result<(), String>>,
    ) -> Result<(), String> {
        let mut patch = self.patch.write().map_err(|_| RECOVERY_PENDING)?;
        if patch.revision.checked_add(1) != Some(tx.next.revision)
            || ProfilePatchFile::read_bytes(&self.patch_path)? != patch.original
        {
            return Err(REVISION_CONFLICT.into());
        }
        tx.next.validate_supported()?;
        let bytes = serde_yaml::to_string(&tx.next)
            .map_err(|_| SAVE_ERROR)?
            .into_bytes();
        let rollback = self.patch_path.with_extension("rollback");
        // The first migration also needs the exact v1 bytes until commit,
        // even when triggered by a pure lifecycle change.
        let needs_undo = apply.is_some() || (patch.revision == 0 && patch.original.is_some());
        if needs_undo {
            ProfilePatchFile::write_bytes(&rollback, patch.original.as_deref().unwrap_or_default())
                .map_err(|_| SAVE_ERROR)?;
        }
        if ProfilePatchFile::write_bytes(&self.patch_path, &bytes).is_err() {
            if needs_undo {
                fs::remove_file(rollback).map_err(|_| RECOVERY_PENDING)?;
            }
            return Err(SAVE_ERROR.into());
        }
        if let Some(apply) = apply {
            if let Err(error) = apply() {
                restore_pending(&self.patch_path).map_err(|_| RECOVERY_PENDING)?;
                return Err(error);
            }
        }
        if needs_undo {
            // A failed removal leaves the marker and the Vault undo record
            // intact. No further mutation can proceed until startup recovery.
            fs::remove_file(rollback).map_err(|_| RECOVERY_PENDING)?;
        }
        patch.current = tx.next;
        patch.original = Some(bytes);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn inherited_descriptor_cannot_extend_completed_transaction() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("profile.patch.yaml");
        let guard = lock_file(&path).unwrap();
        let _held_by_subprocess = guard.0.try_clone().unwrap();
        assert!(lock_file(&path).is_err());
        drop(guard);
        assert!(lock_file(&path).is_ok());
    }
}
