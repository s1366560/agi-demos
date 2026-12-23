//! Bootstrap, disk package discovery, and Safe Mode (`--disable-external-plugins`)
//! activation logic for [`PluginManager`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use agistack_runtime::PluginManifestV2;
use serde_json::json;

use crate::fiber_bridge::InstalledPackageState;
use crate::manager::PluginManager;
use crate::manifest::{verify_package_entries, CompatibilityState};
use crate::market::read_package_readme;

/// Startup options controlling how [`PluginManager`] activates discovered plugins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PluginBootstrapOptions {
    /// Safe Mode: skip activating external disk-installed plugins while keeping
    /// statically packaged `native_module` plugins active. Never mutates
    /// `profile.patch.yaml` on disk so subsequent normal boots restore external plugins.
    pub disable_external_plugins: bool,
}

impl PluginManager {
    /// Scan disk packages, record profile default enabled set, and activate all enabled
    /// plugins (both `native_module` and disk packages) in dependency-topological order.
    pub async fn bootstrap_all(self: &Arc<Self>, enabled_by_default: &[String]) {
        self.bootstrap_with_options(enabled_by_default, PluginBootstrapOptions::default())
            .await;
    }

    /// Scan disk packages and activate enabled plugins according to [`PluginBootstrapOptions`].
    ///
    /// In Safe Mode (`options.disable_external_plugins == true`), installed disk packages are
    /// still scanned so operators can inspect or uninstall them via `GET/DELETE /api/v1/plugins`,
    /// `profile.patch.yaml` is never mutated, and only statically packaged `native_module`
    /// factories are activated (preventing disk-override hijacking of packaged plugin IDs).
    pub async fn bootstrap_with_options(
        self: &Arc<Self>,
        enabled_by_default: &[String],
        options: PluginBootstrapOptions,
    ) {
        self.external_disabled.store(
            options.disable_external_plugins,
            std::sync::atomic::Ordering::Release,
        );
        let _serial = match self.lock_profile_inner(true).await {
            Ok(guard) => guard,
            Err(error) => {
                self.logs
                    .record("error", "lifecycle", None, None, error, json!({}));
                return;
            }
        };
        if let Ok(mut guard) = self.default_enabled.write() {
            guard.clear();
            for id in enabled_by_default {
                guard.insert(id.clone());
            }
        }
        if let Err(error) = self.patch_revision() {
            self.logs
                .record("error", "lifecycle", None, None, error, json!({}));
            return;
        }

        // Collect all candidate manifests that should be enabled.
        // Tuple: (plugin_id, manifest, use_native_only).
        let mut to_mount: Vec<(String, PluginManifestV2, bool)> = Vec::new();
        if options.disable_external_plugins {
            if let Ok(pkgs) = self.packages.read() {
                for id in pkgs.keys() {
                    self.logs.record(
                        "info",
                        "lifecycle",
                        Some(id),
                        None,
                        format!(
                            "Safe Mode (--disable-external-plugins): skipped external plugin '{id}' on boot"
                        ),
                        json!({ "safe_mode": true }),
                    );
                }
            }
            for (id, manifest) in self.native_manifests() {
                let def_enabled =
                    enabled_by_default.is_empty() || enabled_by_default.iter().any(|e| e == &id);
                let enabled = self
                    .patch
                    .read()
                    .map(|p| p.is_enabled(&id, def_enabled))
                    .unwrap_or(def_enabled);
                if !enabled {
                    continue;
                }
                let compat = self.evaluate_manifest_compat(&manifest);
                if compat.state == CompatibilityState::Incompatible {
                    self.logs.record(
                        "warn",
                        "compatibility",
                        Some(&id),
                        None,
                        format!(
                            "Refused to mount incompatible plugin on boot: {}",
                            compat.reason.as_deref().unwrap_or("incompatible")
                        ),
                        json!({ "version": manifest.version }),
                    );
                    continue;
                }
                to_mount.push((id, manifest, true));
            }
        } else {
            let all_manifests = self.all_known_manifests();
            for (id, manifest, is_disk) in all_manifests {
                let def_enabled = if is_disk {
                    true
                } else {
                    enabled_by_default.is_empty() || enabled_by_default.iter().any(|e| e == &id)
                };
                let enabled = self
                    .patch
                    .read()
                    .map(|p| p.is_enabled(&id, def_enabled))
                    .unwrap_or(def_enabled);
                if !enabled {
                    continue;
                }
                let compat = self.evaluate_manifest_compat(&manifest);
                if compat.state == CompatibilityState::Incompatible {
                    self.logs.record(
                        "warn",
                        "compatibility",
                        Some(&id),
                        None,
                        format!(
                            "Refused to mount incompatible plugin on boot: {}",
                            compat.reason.as_deref().unwrap_or("incompatible")
                        ),
                        json!({ "version": manifest.version }),
                    );
                    continue;
                }
                to_mount.push((id, manifest, false));
            }
        }

        // Iterative topological activation (resolves plugin ID, capability, and event dependencies).
        let mut remaining = to_mount;
        loop {
            let mut progress = false;
            let mut next_round = Vec::new();
            for (id, manifest, use_native_only) in remaining {
                let deps_ready = manifest
                    .required_dependency_targets()
                    .iter()
                    .all(|dep| self.kernel.is_dependency_satisfied(dep));
                if deps_ready {
                    let res = if use_native_only {
                        self.activate_native_plugin(&id, None).await
                    } else {
                        self.activate_registered(&id, None, true).await
                    };
                    match res {
                        Ok(()) => progress = true,
                        Err(err) => {
                            self.logs.record(
                                "error",
                                "lifecycle",
                                Some(&id),
                                None,
                                format!("Boot activation failed: {err}"),
                                json!({}),
                            );
                        }
                    }
                } else {
                    next_round.push((id, manifest, use_native_only));
                }
            }
            remaining = next_round;
            if remaining.is_empty() || !progress {
                break;
            }
        }

        for (id, manifest, _) in remaining {
            let missing: Vec<String> = manifest
                .required_dependency_targets()
                .into_iter()
                .filter(|d| !self.kernel.is_dependency_satisfied(d))
                .collect();
            self.logs.record(
                "warn",
                "lifecycle",
                Some(&id),
                None,
                format!(
                    "Skipped plugin with unsatisfied dependencies: {}",
                    missing.join(", ")
                ),
                json!({ "missing": missing }),
            );
        }
        super::restart::recover(self);
    }

    /// Convenience alias for disk-only bootstrap in tests.
    pub async fn bootstrap_installed_plugins(self: &Arc<Self>) {
        self.bootstrap_all(&[]).await;
    }

    pub(crate) fn scan_installed_disk_packages(&self) {
        self.artifact_cache.bump_trust_store_generation();
        let Ok(entries) = std::fs::read_dir(&self.installed_dir) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();

        // An out-of-band package must not replace a native row or its factory,
        // nor prevent the rest of the profile from starting in Safe Mode.
        let reserved: BTreeSet<String> = {
            let Ok(patch) = self.patch.read() else {
                return;
            };
            patch
                .instances()
                .flat_map(|(row, package)| {
                    let native = patch.plugins[row].source.is_none();
                    std::iter::once(row.to_owned()).chain(native.then(|| package.to_owned()))
                })
                .collect()
        };
        let managed = self.scan_parallel_packages(&reserved);
        for dir in dirs {
            if dir
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|id| managed.contains(id))
            {
                continue;
            }
            let (manifest, package_binding) = match self.read_installed(&dir) {
                Ok(m) => m,
                Err(err) => {
                    self.logs.record(
                        "warn",
                        "lifecycle",
                        None,
                        None,
                        format!(
                            "Skipped invalid installed package '{}': {err}",
                            dir.display()
                        ),
                        json!({}),
                    );
                    continue;
                }
            };
            if reserved.contains(&manifest.id) || managed.contains(&manifest.id) {
                self.logs.record(
                    "warn",
                    "lifecycle",
                    Some(&manifest.id),
                    None,
                    "Skipped disk package conflicting with a native instance",
                    json!({ "code": "plugin_manager/row_conflict" }),
                );
                continue;
            }
            if let Err(err) = verify_package_entries(&dir, &manifest) {
                self.logs.record(
                    "warn",
                    "lifecycle",
                    Some(&manifest.id),
                    None,
                    format!("Package entry verification failed on boot: {err}"),
                    json!({}),
                );
                continue;
            }
            let readme = read_package_readme(&dir);
            let source = self
                .ledger
                .read()
                .ok()
                .and_then(|l| l.packages.get(&manifest.id).map(|r| r.source.clone()))
                .unwrap_or_else(|| "local".to_string());
            let client_assets = match crate::ui::ClientAssetIndex::build(&dir, &manifest) {
                Ok(index) => index,
                Err(_) => {
                    self.logs.record(
                        "warn",
                        "lifecycle",
                        Some(&manifest.id),
                        None,
                        "Invalid client module package",
                        json!({}),
                    );
                    continue;
                }
            };
            let pkg_state = InstalledPackageState {
                package_binding,
                client_assets,
                dir,
                manifest: manifest.clone(),
                source,
                readme,
            };
            if let Ok(mut guard) = self.packages.write() {
                guard.insert(manifest.id.clone(), pkg_state);
            }
        }
    }

    pub(crate) fn all_known_manifests(&self) -> Vec<(String, PluginManifestV2, bool)> {
        let mut map: BTreeMap<String, (PluginManifestV2, bool)> = BTreeMap::new();
        for (id, manifest) in self.native_manifests() {
            map.insert(id, (manifest, false));
        }
        // Disk-installed packages can override packaged native plugins of the same ID!
        if let Ok(guard) = self.packages.read() {
            for (id, pkg) in guard.iter() {
                map.insert(id.clone(), (pkg.manifest.clone(), true));
            }
        }
        if let Ok(patch) = self.patch.read() {
            for (id, package) in patch.instances() {
                if patch.plugins[id].source.as_deref() != Some("installed") {
                    continue;
                }
                if let Some((mut manifest, true)) = map.get(package).cloned() {
                    manifest.id = id.into();
                    map.insert(id.into(), (manifest, true));
                }
            }
        }
        map.into_iter().map(|(id, (m, d))| (id, m, d)).collect()
    }

    pub(crate) async fn activate_native_plugin(
        &self,
        plugin_id: &str,
        grants: Option<Vec<String>>,
    ) -> Result<(), String> {
        let package = self.instance_package(plugin_id);
        let factory = self
            .native_factories
            .read()
            .ok()
            .and_then(|g| g.get(package.as_deref().unwrap_or(plugin_id)).cloned())
            .ok_or_else(|| format!("packaged plugin '{plugin_id}' not found"))?;
        let mut manifest = factory.manifest();
        manifest.id = plugin_id.into();
        let plugin = factory.build();
        self.mount_zero_privilege(&manifest, plugin, grants).await
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use agistack_ptc_wasm::WasmtimePtcRuntime;
    use agistack_runtime::{
        FiberState, HostKernel, PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedHostApi,
        ZeroPrivilegePlugin,
    };
    use async_trait::async_trait;

    use super::*;
    use agistack_runtime::PluginFactory;

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "agistack-safe-mode-{label}-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct DummyNativePlugin {
        manifest: PluginManifestV2,
        activated: Arc<AtomicBool>,
    }

    #[async_trait]
    impl ZeroPrivilegePlugin for DummyNativePlugin {
        fn manifest(&self) -> PluginManifestV2 {
            self.manifest.clone()
        }
        async fn activate(&self, _host: &ScopedHostApi) -> RuntimeResult<()> {
            self.activated.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    struct DummyNativeFactory {
        manifest: PluginManifestV2,
        activated: Arc<AtomicBool>,
    }

    impl PluginFactory for DummyNativeFactory {
        fn manifest(&self) -> PluginManifestV2 {
            self.manifest.clone()
        }
        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            Arc::new(DummyNativePlugin {
                manifest: self.manifest.clone(),
                activated: Arc::clone(&self.activated),
            })
        }
    }

    fn write_external_wasm_pkg(data_dir: &Path, profile: &str, id: &str, name: &str) {
        let pkg_dir = data_dir
            .join("profiles")
            .join(profile)
            .join("installed")
            .join(id);
        std::fs::create_dir_all(&pkg_dir).unwrap();
        let mut manifest = PluginManifestV2::new(id, name, "1.0.0", PluginRuntimeKind::WasmJs);
        manifest.runtime.entry = Some("index.js".to_string());
        std::fs::write(
            pkg_dir.join("agistack-plugin.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(
            pkg_dir.join("index.js"),
            "function handleTool() { return { ok: true }; }\n",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn bootstrap_never_activates_a_disk_entry_with_invalid_quickjs_syntax() {
        let tmp = TempDirGuard::new("bad-entry");
        write_external_wasm_pkg(tmp.path(), "desktop", "ext.invalid", "Invalid entry");
        std::fs::write(
            tmp.path()
                .join("profiles/desktop/installed/ext.invalid/index.js"),
            "function handleTool( {",
        )
        .unwrap();
        let kernel = HostKernel::new("desktop");
        let manager = PluginManager::new(
            "desktop",
            tmp.path(),
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        manager.bootstrap_all(&[]).await;
        assert!(!kernel.context().plugin_registry().is_active("ext.invalid"));
        assert!(kernel.active_manifest("ext.invalid").is_none());
        assert_eq!(manager.patch_revision().unwrap(), 0);
        kernel.dispose().await;
    }

    #[tokio::test]
    async fn safe_mode_skips_external_plugins_without_mutating_patch_and_blocks_disk_override() {
        let tmp = TempDirGuard::new("lifecycle");
        let native_manifest = PluginManifestV2::new(
            "pkg.native",
            "Native Plugin",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );

        write_external_wasm_pkg(tmp.path(), "desktop", "ext.demo", "External Demo");

        // 1. Normal boot activates both native and external plugins.
        let native_ran_1 = Arc::new(AtomicBool::new(false));
        let kernel_1 = HostKernel::new("desktop");
        let pm_1 = PluginManager::new(
            "desktop",
            tmp.path(),
            kernel_1.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm_1.register_native_plugin(Arc::new(DummyNativeFactory {
            manifest: native_manifest.clone(),
            activated: Arc::clone(&native_ran_1),
        }));
        pm_1.bootstrap_all(&["pkg.native".to_string()]).await;
        assert!(native_ran_1.load(Ordering::SeqCst));
        assert!(kernel_1.context().plugin_registry().is_active("pkg.native"));
        assert!(kernel_1.context().plugin_registry().is_active("ext.demo"));
        kernel_1.dispose().await;

        // 2. Safe Mode boot skips ext.demo, keeps pkg.native active, keeps ext.demo
        // discoverable/uninstallable in list_plugins, and NEVER mutates profile.patch.yaml.
        let patch_path = tmp
            .path()
            .join("profiles")
            .join("desktop")
            .join("profile.patch.yaml");
        assert!(!patch_path.exists());

        let native_ran_2 = Arc::new(AtomicBool::new(false));
        let kernel_2 = HostKernel::new("desktop");
        let pm_2 = PluginManager::new(
            "desktop",
            tmp.path(),
            kernel_2.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm_2.register_native_plugin(Arc::new(DummyNativeFactory {
            manifest: native_manifest.clone(),
            activated: Arc::clone(&native_ran_2),
        }));
        pm_2.bootstrap_with_options(
            &["pkg.native".to_string()],
            PluginBootstrapOptions {
                disable_external_plugins: true,
            },
        )
        .await;
        assert!(native_ran_2.load(Ordering::SeqCst));
        assert!(kernel_2.context().plugin_registry().is_active("pkg.native"));
        assert!(!kernel_2.context().plugin_registry().is_active("ext.demo"));
        let ext_view = pm_2
            .list_plugins()
            .await
            .into_iter()
            .find(|p| p.id == "ext.demo")
            .expect("ext.demo should remain visible in Safe Mode");
        assert_eq!(ext_view.state, FiberState::Disposed);
        assert!(ext_view.can_uninstall);
        assert!(
            !patch_path.exists(),
            "Safe Mode must never create or mutate profile.patch.yaml"
        );
        kernel_2.dispose().await;

        // 3. Normal restart after Safe Mode restores ext.demo automatically.
        let native_ran_3 = Arc::new(AtomicBool::new(false));
        let kernel_3 = HostKernel::new("desktop");
        let pm_3 = PluginManager::new(
            "desktop",
            tmp.path(),
            kernel_3.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm_3.register_native_plugin(Arc::new(DummyNativeFactory {
            manifest: native_manifest.clone(),
            activated: Arc::clone(&native_ran_3),
        }));
        pm_3.bootstrap_with_options(
            &["pkg.native".to_string()],
            PluginBootstrapOptions {
                disable_external_plugins: false,
            },
        )
        .await;
        assert!(kernel_3.context().plugin_registry().is_active("pkg.native"));
        assert!(kernel_3.context().plugin_registry().is_active("ext.demo"));
        kernel_3.dispose().await;

        // 4. Disk override colliding with packaged ID "pkg.native" is bypassed in Safe Mode.
        write_external_wasm_pkg(
            tmp.path(),
            "desktop",
            "pkg.native",
            "Hijacked Disk Override",
        );
        let native_ran_4 = Arc::new(AtomicBool::new(false));
        let kernel_4 = HostKernel::new("desktop");
        let pm_4 = PluginManager::new(
            "desktop",
            tmp.path(),
            kernel_4.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm_4.register_native_plugin(Arc::new(DummyNativeFactory {
            manifest: native_manifest,
            activated: Arc::clone(&native_ran_4),
        }));
        pm_4.bootstrap_with_options(
            &["pkg.native".to_string()],
            PluginBootstrapOptions {
                disable_external_plugins: true,
            },
        )
        .await;
        assert!(
            native_ran_4.load(Ordering::SeqCst),
            "Safe Mode must mount the clean native factory, never the disk override"
        );
        let active_native = kernel_4.active_manifest("pkg.native").unwrap();
        assert_eq!(active_native.name, "Native Plugin");
        assert!(!kernel_4.context().plugin_registry().is_active("ext.demo"));
        kernel_4.dispose().await;
    }
}
