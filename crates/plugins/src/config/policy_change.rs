//! The profile lock covers the intent, both commits and reconciliation.
//! The ordinary installation undo resolves torn local writes first. Never
//! infer the outcome from the presence of a directory or a loaded guest.
use super::{commit::RECOVERY_PENDING, patch::ProfilePatchFile, transaction::PatchTransaction};
use crate::{manager::PluginManager, market_download::sha256_hex, InstalledVersionsLedger};
use agistack_runtime::PluginManifestV2;
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Serialize, Deserialize, PartialEq)]
struct Snapshot {
    patch: Option<String>,
    ledger: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    nonce: String,
    plugin: String,
    project: Option<String>,
    before: Snapshot,
    after: Snapshot,
}

fn pending<T>(_: T) -> String {
    RECOVERY_PENDING.to_owned()
}

impl PluginManager {
    pub(super) fn policy_marker(&self) -> std::path::PathBuf {
        self.patch_path.with_extension("policy-change")
    }

    fn policy_snapshot(&self) -> Result<Snapshot, String> {
        let hash = |path: &std::path::Path| {
            ProfilePatchFile::read_bytes(path).map(|v| v.as_deref().map(sha256_hex))
        };
        Ok(Snapshot {
            patch: hash(&self.patch_path)?,
            ledger: hash(&self.ledger_path)?,
        })
    }

    pub(crate) async fn prepare_policy_change(
        &self,
        manifest: &PluginManifestV2,
        retire: &[String],
        install: Option<&str>,
        tx: &PatchTransaction,
        next: &InstalledVersionsLedger,
    ) -> Result<bool, String> {
        let Some(journal) = self.kernel.policy_journal(manifest).map_err(pending)? else {
            return Ok(true);
        };
        let path = self.policy_marker();
        if path.try_exists().map_err(pending)? {
            return Err(RECOVERY_PENDING.into());
        }
        let intent = Intent {
            nonce: uuid::Uuid::new_v4().to_string(),
            plugin: manifest.id.clone(),
            project: journal.project().map(str::to_owned),
            before: self.policy_snapshot()?,
            after: Snapshot {
                patch: Some(sha256_hex(
                    serde_yaml::to_string(&tx.next).map_err(pending)?.as_bytes(),
                )),
                ledger: Some(sha256_hex(
                    &serde_json::to_vec_pretty(next).map_err(pending)?,
                )),
            },
        };
        let body = serde_json::to_vec(&intent).map_err(pending)?;
        let ticket = sha256_hex(&body);
        let mut marker = ticket.as_bytes().to_vec();
        marker.extend(body);
        ProfilePatchFile::write_bytes(&path, &marker).map_err(pending)?;
        #[cfg(unix)]
        fs::File::open(&self.profile_dir)
            .and_then(|d| d.sync_all())
            .map_err(pending)?;
        let prepared = journal
            .prepare(retire, install, &ticket)
            .await
            .map_err(pending)?;
        #[cfg(test)]
        if prepared {
            super::transaction::parallel_crash::interrupt(&self.profile_dir, "policy_prepared");
        }
        Ok(prepared)
    }

    pub(crate) async fn recover_policy_change(&self) -> Result<(), String> {
        let path = self.policy_marker();
        let Some(marker) = ProfilePatchFile::read_bytes(&path)? else {
            return Ok(());
        };
        if marker.len() <= 64
            || self
                .patch_path
                .with_extension("rollback")
                .try_exists()
                .map_err(pending)?
        {
            return Err(RECOVERY_PENDING.into());
        }
        let (hash, body) = marker.split_at(64);
        let ticket = sha256_hex(body);
        if hash != ticket.as_bytes() {
            return Err(RECOVERY_PENDING.into());
        }
        let intent: Intent = serde_json::from_slice(body).map_err(pending)?;
        let actual = self.policy_snapshot()?;
        let committed = actual == intent.after;
        if committed == (actual == intent.before) {
            return Err(RECOVERY_PENDING.into());
        }

        // An absent installation is expected on uninstall or first-install
        // rollback. Never interpret a corrupt ledger as an empty profile.
        if let Some(bytes) = ProfilePatchFile::read_bytes(&self.ledger_path)? {
            let ledger: InstalledVersionsLedger =
                serde_json::from_slice(&bytes).map_err(pending)?;
            if let Some(pair) = ledger.parallel.get(&intent.plugin) {
                let current = ledger
                    .packages
                    .get(&intent.plugin)
                    .ok_or(RECOVERY_PENDING)?;
                for record in std::iter::once(current).chain(pair.previous.as_ref()) {
                    self.open_artifact(&intent.plugin, record)
                        .map_err(pending)?;
                }
            }
        }
        let manifest = self
            .kernel
            .guest_service_contracts()
            .into_iter()
            .find(|m| m.id == intent.plugin)
            .ok_or(RECOVERY_PENDING)?;
        let journal = self
            .kernel
            .policy_journal(&manifest)
            .map_err(pending)?
            .ok_or(RECOVERY_PENDING)?;
        if journal.project() != intent.project.as_deref() {
            return Err(RECOVERY_PENDING.into());
        }
        journal.settle(&ticket, committed).await.map_err(pending)?;
        #[cfg(test)]
        super::transaction::parallel_crash::interrupt(&self.profile_dir, "policy_settled");
        fs::remove_file(path).map_err(pending)
    }
}
