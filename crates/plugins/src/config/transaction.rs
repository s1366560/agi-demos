//! Profile-wide CAS. The async mutex serializes one manager. A separate file
//! lock spans Vault recovery, activation, publication and compensation across
//! managers, including while atomic rename changes the patch's inode.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::ops::Deref;
use std::path::Path;
use std::sync::RwLockWriteGuard;

use crate::config::commit::RECOVERY_PENDING;
use crate::config::patch::ProfilePatchFile;
use crate::fiber_bridge::InstalledPackageState;
use crate::manager::PluginManager;
use crate::market_download::sha256_hex;
use crate::InstalledVersionsLedger;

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

fn open_lock(path: &Path) -> Result<File, String> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
        .map_err(|_| SAVE_ERROR.to_string())
}

fn lock_file(path: &Path) -> Result<ProfileLock, String> {
    let file = open_lock(path)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| REVISION_CONFLICT)?;
    Ok(ProfileLock(file))
}

// A plain undo file still contains the exact previous patch bytes. An
// install must also distinguish a committed ledger from a failed write.
// The NUL prefix cannot be part of a valid legacy YAML document.
const INSTALL_UNDO: &[u8] = b"\0agistack-install-v1\0";

#[derive(serde::Serialize, serde::Deserialize)]
struct InstallUndo {
    previous_patch: Option<String>,
    previous_ledger: Option<String>,
    next_patch: String,
    next_ledger: String,
}

impl InstallUndo {
    fn encode(
        previous: Option<&[u8]>,
        ledger_path: &Path,
        next_patch: &[u8],
        next_ledger: &[u8],
    ) -> Result<Vec<u8>, String> {
        let undo = Self {
            previous_patch: previous
                .map(std::str::from_utf8)
                .transpose()
                .map_err(|_| SAVE_ERROR)?
                .map(str::to_owned),
            previous_ledger: ProfilePatchFile::read_bytes(ledger_path)?
                .as_deref()
                .map(sha256_hex),
            next_patch: sha256_hex(next_patch),
            next_ledger: sha256_hex(next_ledger),
        };
        let mut encoded = INSTALL_UNDO.to_vec();
        serde_json::to_writer(&mut encoded, &undo).map_err(|_| SAVE_ERROR)?;
        Ok(encoded)
    }

    fn recover(&self, path: &Path) -> Result<(), String> {
        let current = ProfilePatchFile::read_bytes(path)?;
        let ledger = ProfilePatchFile::read_bytes(&path.with_file_name("installed-versions.json"))?
            .as_deref()
            .map(sha256_hex);
        let candidate = current.as_deref().map(sha256_hex).as_ref() == Some(&self.next_patch);
        if candidate && ledger.as_ref() == Some(&self.next_ledger) {
            // The ledger rename committed the candidate. Its patch already
            // contains the grant intersection for the new manifest.
            ProfilePatchFile::from_bytes(current.as_deref())?.validate_supported()?;
            return Ok(());
        }
        let previous = self.previous_patch.as_deref().map(str::as_bytes);
        if ledger != self.previous_ledger || (!candidate && current.as_deref() != previous) {
            // Neither side of this transaction is identifiable. Keep the
            // marker so bootstrap cannot mount under unrelated defaults.
            return Err(RECOVERY_PENDING.into());
        }
        if candidate {
            if let Some(previous) = previous {
                ProfilePatchFile::from_bytes(Some(previous))?.validate_supported()?;
                ProfilePatchFile::write_bytes(path, previous)?;
            } else {
                fs::remove_file(path).map_err(|_| RECOVERY_PENDING)?;
            }
        }
        Ok(())
    }
}

fn restore_pending(path: &Path) -> Result<(), String> {
    let rollback = path.with_extension("rollback");
    let Some(bytes) = ProfilePatchFile::read_bytes(&rollback)? else {
        return Ok(());
    };
    if let Some(encoded) = bytes.strip_prefix(INSTALL_UNDO) {
        let undo: InstallUndo = serde_json::from_slice(encoded).map_err(|_| RECOVERY_PENDING)?;
        undo.recover(path)?;
        fs::remove_file(rollback).map_err(|_| RECOVERY_PENDING.into())
    } else if bytes.is_empty() {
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
        let file = self.exclusive_profile(scan).await?;
        Ok((file, local))
    }

    /// Reading the published pair can overlap a document commit. If recovery
    /// can modify the profile, release the shared lock before taking the same
    /// exclusive path as a lifecycle change, keeping the local mutex throughout.
    pub(crate) async fn lock_release_read(
        &self,
    ) -> Result<(ProfileLock, tokio::sync::MutexGuard<'_, ()>), String> {
        let local = self.config_serial.lock().await;
        if let Some(profile) = self.shared_profile()? {
            if !self
                .policy_marker()
                .try_exists()
                .map_err(|_| RECOVERY_PENDING)?
            {
                return Ok((profile, local));
            }
        }
        let file = self.exclusive_profile(false).await?;
        Ok((file, local))
    }

    async fn exclusive_profile(&self, scan: bool) -> Result<ProfileLock, String> {
        let file = lock_file(&self.patch_path)?;
        // Resolve installed templates before validating a profile with extra rows.
        if scan {
            self.scan_installed_disk_packages();
        }
        self.check_profile_snapshot()?;
        self.recover_policy_change().await?;
        self.recover_row_removal().await?;
        Ok(file)
    }

    fn check_profile_snapshot(&self) -> Result<(), String> {
        self.patch_revision()?;
        let patch = self.patch.read().map_err(|_| RECOVERY_PENDING)?;
        if ProfilePatchFile::read_bytes(&self.patch_path)? != patch.original {
            return Err(REVISION_CONFLICT.into());
        }
        Ok(())
    }

    /// A pending row cleanup needs the exclusive recovery path. A dangling
    /// marker must not be mistaken for a recovered profile.
    fn shared_profile(&self) -> Result<Option<ProfileLock>, String> {
        let file = open_lock(&self.patch_path)?;
        fs2::FileExt::try_lock_shared(&file).map_err(|_| REVISION_CONFLICT)?;
        let guard = ProfileLock(file);
        match fs::symlink_metadata(self.patch_path.with_extension("cleanup")) {
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(RECOVERY_PENDING.into()),
        }
        self.check_profile_snapshot()?;
        Ok(Some(guard))
    }

    /// UI lease mutations may overlap document CAS, but not another lease
    /// mutation or a release change. Keep the same lock order across managers.
    pub(crate) async fn lock_lease_profile(
        &self,
    ) -> Result<(ProfileLock, ProfileLock, tokio::sync::MutexGuard<'_, ()>), String> {
        let local = self.config_serial.lock().await;
        let profile = if let Some(guard) = self.shared_profile()? {
            guard
        } else {
            let guard = lock_file(&self.patch_path)?;
            self.check_profile_snapshot()?;
            self.recover_row_removal().await?;
            guard
        };
        let leases = lock_file(&self.profile_dir.join("ui-leases.lock"))?;
        Ok((leases, profile, local))
    }

    /// A local install can hold the profile while preparing its replacement.
    /// Let an already running guest finish against the retained slot. Bound
    /// the wait in case a lifecycle callback itself needs this invocation.
    pub async fn session_write_guard(
        &self,
        plugin: &str,
        artifact: &str,
    ) -> Result<impl Send + 'static, String> {
        if let Ok(guard) = self.try_session_write(plugin, artifact) {
            return Ok(guard);
        }
        let _turn =
            tokio::time::timeout(std::time::Duration::from_secs(2), self.config_serial.lock())
                .await
                .map_err(|_| REVISION_CONFLICT)?;
        self.try_session_write(plugin, artifact)
    }

    /// Keep the release selected through the document transaction.
    /// Independent document writes can proceed concurrently.
    pub(crate) fn try_session_write(
        &self,
        plugin: &str,
        artifact: &str,
    ) -> Result<impl Send + 'static, String> {
        let guard = self.shared_profile()?.ok_or(RECOVERY_PENDING)?;
        let release = self.release_view(plugin).ok_or(REVISION_CONFLICT)?;
        if !self.runtime().plugin_registry().is_active(plugin)
            || !self
                .kernel
                .active_manifest(plugin)
                .as_ref()
                .is_some_and(agistack_runtime::session_module)
            || (release.artifact != artifact
                && release.previous_artifact.as_deref() != Some(artifact))
        {
            return Err(REVISION_CONFLICT.into());
        }
        Ok(guard)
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
        self.publish(tx, None, None)
    }

    pub(crate) fn publish_patch_with(
        &self,
        tx: PatchTransaction,
        mut apply: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        self.publish(tx, Some(&mut apply), None)
    }

    /// Match the read order used by UI assembly, instance validation and
    /// lease recovery. Never wait for a patch reader while holding a table
    /// that the same reader may need to finish.
    pub(crate) fn lock_install_publication(&self) -> Result<InstallPublication<'_>, String> {
        // No new overview may select the old revision once publication starts.
        self.retire_update_view();
        let patch = self.patch.write().map_err(|_| RECOVERY_PENDING)?;
        let ledger = self
            .ledger
            .write()
            .map_err(|_| "package ledger unavailable")?;
        let packages = self
            .packages
            .write()
            .map_err(|_| "package registry unavailable")?;
        Ok(InstallPublication {
            manager: self,
            patch,
            ledger,
            packages,
        })
    }

    fn publish(
        &self,
        tx: PatchTransaction,
        apply: Option<&mut dyn FnMut() -> Result<(), String>>,
        install_ledger: Option<&[u8]>,
    ) -> Result<(), String> {
        let mut patch = self.patch.write().map_err(|_| RECOVERY_PENDING)?;
        self.publish_locked(&mut patch, tx, apply, install_ledger)
    }

    fn publish_locked(
        &self,
        patch: &mut ProfileState,
        tx: PatchTransaction,
        apply: Option<&mut dyn FnMut() -> Result<(), String>>,
        install_ledger: Option<&[u8]>,
    ) -> Result<(), String> {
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
            let undo;
            let backup = if let Some(ledger) = install_ledger {
                undo = InstallUndo::encode(
                    patch.original.as_deref(),
                    &self.ledger_path,
                    &bytes,
                    ledger,
                )?;
                &undo[..]
            } else {
                patch.original.as_deref().unwrap_or_default()
            };
            ProfilePatchFile::write_bytes(&rollback, backup).map_err(|_| SAVE_ERROR)?;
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

/// Keep readers behind the same synchronous commit until the new release,
/// package table and (for parallel installs) execution admission agree.
pub(crate) struct InstallPublication<'a> {
    manager: &'a PluginManager,
    patch: RwLockWriteGuard<'a, ProfileState>,
    pub(crate) ledger: RwLockWriteGuard<'a, InstalledVersionsLedger>,
    pub(crate) packages: RwLockWriteGuard<'a, BTreeMap<String, InstalledPackageState>>,
}

impl InstallPublication<'_> {
    pub(crate) fn publish(
        &mut self,
        tx: PatchTransaction,
        next: InstalledVersionsLedger,
    ) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&next).map_err(|_| SAVE_ERROR)?;
        let manager = self.manager;
        let mut save = || {
            #[cfg(test)]
            parallel_crash::interrupt(&manager.profile_dir, "patch");
            crate::agipkg::write_atomic(&manager.ledger_path, &bytes)?;
            #[cfg(test)]
            parallel_crash::interrupt(&manager.profile_dir, "ledger");
            Ok(())
        };
        manager.publish_locked(&mut self.patch, tx, Some(&mut save), Some(&bytes))?;
        *self.ledger = next;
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

#[cfg(test)]
mod install_tests;

#[cfg(test)]
pub(crate) mod parallel_crash;
