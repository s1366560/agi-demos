//! An on-disk witness links exactly one checkpoint to a known installed
//! package or its staged replacement. No session data or authority is stored.
use crate::diagnostics::compute_dir_sha256;
use crate::manager::PluginManager;
use agistack_runtime::upgrade::{RestartFactory, RestartTicket};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::PathBuf, sync::Arc};
use uuid::Uuid;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_store::InstalledVersionRecord;
    use agistack_runtime::{HostKernel, PluginManifestV2, PluginRuntimeKind};
    const TARGET: &str = "ext.upgrade";

    #[tokio::test]
    async fn restart_requires_exact_disk_ledger_graph_and_grants() {
        let temp = tempfile::tempdir().unwrap();
        let new_host = || {
            PluginManager::new(
                "desktop",
                temp.path(),
                HostKernel::new("desktop"),
                Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new()),
            )
        };
        let pm = new_host();
        let pkg = pm.installed_dir.join(TARGET);
        fs::create_dir_all(&pkg).unwrap();
        let mut m = PluginManifestV2::new(TARGET, "Upgrade", "1.0.0", PluginRuntimeKind::WasmJs);
        m.runtime.entry = Some("index.js".to_string());
        let install = |manifest: &PluginManifestV2| {
            fs::write(
                pkg.join("agistack-plugin.json"),
                serde_json::to_vec(manifest).unwrap(),
            )
            .unwrap();
            fs::write(pkg.join("index.js"), "function handleTool() { return {}; }").unwrap();
            let sha256 = compute_dir_sha256(&pkg).unwrap();
            let mut ledger = pm.ledger.write().unwrap();
            ledger.packages.insert(
                TARGET.into(),
                InstalledVersionRecord {
                    plugin_id: TARGET.into(),
                    version: manifest.version.clone(),
                    source: "test".into(),
                    installed_at_ms: 0,
                    updated_at_ms: 0,
                    sha256: sha256.clone(),
                    package_trust: None,
                    previous_version: None,
                },
            );
            ledger.save(&pm.ledger_path).unwrap();
            sha256
        };
        let mut b = m.clone();
        b.version = "1.1.0".into();
        let next = install(&b);
        install(&m);
        pm.bootstrap_all(&[]).await;
        let issue = issuer(&pm, TARGET, &next).unwrap();
        let ticket = issue(TARGET).unwrap();
        let path = directory(&pm).join(&ticket.id);
        let witness: Witness = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(witness.verified(&pm));
        ticket.invalidate();
        assert!(!path.exists());
        install(&b);
        let second = new_host();
        second.bootstrap_all(&[]).await;
        assert!(witness.verified(&second));
        let grants = second.kernel.permissions().plugin_grants(TARGET);
        second
            .kernel
            .permissions()
            .set_plugin_grants(TARGET, vec!["test".into()]);
        assert!(!witness.verified(&second));
        second
            .kernel
            .permissions()
            .set_plugin_grants(TARGET, grants);
        fs::write(
            pkg.join("index.js"),
            "function handleTool() { return false; }",
        )
        .unwrap();
        assert!(!witness.verified(&second));
        second.kernel.dispose().await;
        pm.kernel.dispose().await;
    }
}

#[derive(Serialize, Deserialize)]
struct Witness {
    target: String,
    owner: String,
    previous: String,
    next: String,
    contract: String,
}

fn directory(pm: &PluginManager) -> PathBuf {
    pm.profile_dir.join("upgrade-witnesses")
}

fn installed(pm: &PluginManager, target: &str) -> Option<String> {
    let manifest = pm.kernel.active_manifest(target)?;
    let entry = pm.ledger.read().ok()?.packages.get(target)?.clone();
    if entry.version != manifest.version || entry.plugin_id != target {
        return None;
    }
    let dir = pm.packages.read().ok()?.get(target)?.dir.clone();
    let digest = compute_dir_sha256(&dir).ok()?;
    (digest == entry.sha256).then_some(digest)
}

// Keep this normalization aligned with Quiescence::matches. All affected
// providers must be active, including required dependencies outside the swap.
fn contract(pm: &PluginManager, target: &str) -> Option<String> {
    let registry = pm.kernel.context().plugin_registry();
    let mut rows = BTreeMap::new();
    for id in registry.teardown_order(target) {
        let mut manifest = pm.kernel.active_manifest(&id)?;
        if !registry.is_active(&id)
            || manifest
                .dependencies
                .iter()
                .any(|d| !d.optional && !pm.kernel.is_dependency_satisfied(&d.target))
        {
            return None;
        }
        if id == target {
            manifest.version.clear();
            manifest.description.clear();
            manifest.ui = Default::default();
        }
        let grants = pm.kernel.permissions().plugin_grants(&id);
        rows.insert(id, (manifest, grants));
    }
    let bytes = serde_jcs::to_vec(&rows).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

impl Witness {
    fn verified(&self, pm: &PluginManager) -> bool {
        !pm.external_plugins_disabled()
            && pm
                .kernel
                .context()
                .plugin_registry()
                .teardown_order(&self.target)
                .contains(&self.owner)
            && installed(pm, &self.target).is_some_and(|s| s == self.previous || s == self.next)
            && contract(pm, &self.target).as_ref() == Some(&self.contract)
    }
}

pub(super) fn issuer(pm: &PluginManager, target: &str, next: &str) -> Option<RestartFactory> {
    let old = installed(pm, target)?;
    let graph = contract(pm, target)?;
    let dir = directory(pm);
    let target = target.to_owned();
    let next = next.to_owned();
    Some(Arc::new(move |owner| {
        let id = Uuid::new_v4().to_string();
        let file = dir.join(&id);
        let data = serde_json::to_vec(&Witness {
            owner: owner.into(),
            target: target.clone(),
            previous: old.clone(),
            next: next.clone(),
            contract: graph.clone(),
        })
        .ok()?;
        fs::create_dir_all(&dir).ok()?;
        crate::agipkg::write_atomic(&file, &data).ok()?;
        Some(RestartTicket::new(id, move || {
            let _ = fs::remove_file(&file);
        }))
    }))
}

pub(super) fn recover(pm: &PluginManager) {
    let Ok(files) = fs::read_dir(directory(pm)) else {
        return;
    };
    let mut ready: BTreeMap<String, Vec<(String, PathBuf)>> = BTreeMap::new();
    for entry in files.flatten() {
        let file = entry.path();
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        if !entry.file_type().is_ok_and(|ty| ty.is_file()) {
            continue;
        }
        let witness = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Witness>(&bytes).ok());
        if let Some(w) = witness.filter(|w| w.verified(pm)) {
            ready
                .entry(w.owner)
                .or_default()
                .push((id.to_string(), file));
        } else {
            let _ = fs::remove_file(file);
        }
    }
    for (owner, tickets) in ready {
        let events = pm.kernel.events().clone();
        tokio::spawn(async move {
            let (ids, files): (Vec<_>, Vec<_>) = tickets.into_iter().unzip();
            events.restore_replacements(&owner, ids).await;
            for file in files {
                let _ = fs::remove_file(file);
            }
        });
    }
}
