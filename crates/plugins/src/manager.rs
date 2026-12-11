//! Authoritative Zero-Privilege `PluginManager` owning strictly the Host plugin
//! lifecycle: native_module + disk package registry, topological activation,
//! Fail-Closed permission grant management, layered `profile.patch.yaml`, SemVer
//! `compatibility.json` exemptions, serialized FIFO install/update/uninstall queue,
//! UI assembly aggregation, static UI asset serving, JSONL logs, and diagnostics.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    validate_json_schema, Context, FiberState, HostKernel, PluginManifestV2, PluginUiRenderer,
    ZeroPrivilegePlugin,
};
use chrono::Utc;
use serde_json::{json, Value};

use crate::fiber_bridge::{
    InstalledPackageState, PackageZeroPrivilegePlugin, PluginFactory,
    PluginPermissionsUpdateResult, UiAssemblyCommand, UiAssemblySettingsSection, UiAssemblySlot,
    UiAssemblySnapshot, UiAssemblyView,
};
use crate::log_store::{InstalledVersionsLedger, PendingRestartItem, PluginLogStore};
use crate::manifest::{
    load_package_manifest, read_package_asset, verify_package_entries, CompatibilityReport,
    CompatibilityState, CompatibilityStore, ProfilePatchFile,
};
use crate::market::{read_package_readme, PluginMarketService};
use crate::task_queue::PluginTaskQueue;

pub use crate::fiber_bridge::{
    InstalledPluginView, PluginConfigUpdateResult, PluginInspectResult, PluginInstallRequest,
    PluginToggleResult,
};

/// Unified zero-privilege runtime plugin manager.
///
/// Treats statically packaged `native_module` plugins and disk-installed
/// external packages identically through `HostKernel::mount_plugin`.
pub struct PluginManager {
    pub(crate) profile_name: String,
    pub(crate) profile_dir: PathBuf,
    pub(crate) installed_dir: PathBuf,
    pub(crate) patch_path: PathBuf,
    pub(crate) compat_path: PathBuf,
    pub(crate) ledger_path: PathBuf,
    pub(crate) kernel: HostKernel,
    ptc: Arc<WasmtimePtcRuntime>,
    pub(crate) native_factories: RwLock<BTreeMap<String, Arc<dyn PluginFactory>>>,
    pub(crate) default_enabled: RwLock<BTreeSet<String>>,
    pub(crate) patch: RwLock<ProfilePatchFile>,
    pub(crate) compatibility: RwLock<CompatibilityStore>,
    pub(crate) ledger: RwLock<InstalledVersionsLedger>,
    pub(crate) packages: RwLock<BTreeMap<String, InstalledPackageState>>,
    pub(crate) pending_restarts: RwLock<Vec<PendingRestartItem>>,
    pub(crate) market: Arc<PluginMarketService>,
    pub(crate) tasks: Arc<PluginTaskQueue>,
    pub(crate) logs: Arc<PluginLogStore>,
}

impl PluginManager {
    pub fn new(
        profile_name: impl Into<String>,
        data_dir: &Path,
        kernel: HostKernel,
        ptc: Arc<WasmtimePtcRuntime>,
    ) -> Arc<Self> {
        let profile_name = profile_name.into();
        let profile_dir = data_dir.join("profiles").join(&profile_name);
        let installed_dir = profile_dir.join("installed");
        let patch_path = profile_dir.join("profile.patch.yaml");
        let compat_path = profile_dir.join("compatibility.json");
        let ledger_path = profile_dir.join("installed-versions.json");
        let log_path = profile_dir.join("plugin-hub.log");

        let _ = std::fs::create_dir_all(&installed_dir);
        let patch = ProfilePatchFile::load(&patch_path);
        let compatibility = CompatibilityStore::load(&compat_path);
        let ledger = InstalledVersionsLedger::load(&ledger_path);
        let market = Arc::new(PluginMarketService::open(&profile_dir));
        let tasks = Arc::new(PluginTaskQueue::new());
        let logs = Arc::new(PluginLogStore::open(log_path));

        Arc::new(Self {
            profile_name,
            profile_dir,
            installed_dir,
            patch_path,
            compat_path,
            ledger_path,
            kernel,
            ptc,
            native_factories: RwLock::new(BTreeMap::new()),
            default_enabled: RwLock::new(BTreeSet::new()),
            patch: RwLock::new(patch),
            compatibility: RwLock::new(compatibility),
            ledger: RwLock::new(ledger),
            packages: RwLock::new(BTreeMap::new()),
            pending_restarts: RwLock::new(Vec::new()),
            market,
            tasks,
            logs,
        })
    }

    pub fn kernel(&self) -> &HostKernel {
        &self.kernel
    }

    pub fn runtime(&self) -> &Context {
        self.kernel.context()
    }

    pub fn market(&self) -> &Arc<PluginMarketService> {
        &self.market
    }

    pub fn tasks(&self) -> &Arc<PluginTaskQueue> {
        &self.tasks
    }

    pub fn logs(&self) -> &Arc<PluginLogStore> {
        &self.logs
    }

    pub fn profile_name(&self) -> &str {
        &self.profile_name
    }

    /// Register a statically packaged `native_module` plugin factory.
    /// Zero privileges: activates through the exact same Schema v2 & ScopedHostApi gate.
    pub fn register_native_plugin(&self, factory: Arc<dyn PluginFactory>) {
        let id = factory.manifest().id;
        if let Ok(mut guard) = self.native_factories.write() {
            guard.insert(id, factory);
        }
    }

    /// Scan disk packages, record profile default enabled set, and activate all enabled
    /// plugins (both `native_module` and disk packages) in dependency-topological order.
    pub async fn bootstrap_all(self: &Arc<Self>, enabled_by_default: &[String]) {
        if let Ok(mut guard) = self.default_enabled.write() {
            guard.clear();
            for id in enabled_by_default {
                guard.insert(id.clone());
            }
        }
        self.scan_installed_disk_packages();

        // Collect all candidate manifests that should be enabled.
        let mut to_mount: Vec<(String, PluginManifestV2)> = Vec::new();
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
            to_mount.push((id, manifest));
        }

        // Iterative topological activation (resolves plugin ID, capability, and event dependencies).
        let mut remaining = to_mount;
        loop {
            let mut progress = false;
            let mut next_round = Vec::new();
            for (id, manifest) in remaining {
                let deps_ready = manifest
                    .required_dependency_targets()
                    .iter()
                    .all(|dep| self.kernel.is_dependency_satisfied(dep));
                if deps_ready {
                    match self.activate_known_plugin(&id).await {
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
                    next_round.push((id, manifest));
                }
            }
            remaining = next_round;
            if remaining.is_empty() || !progress {
                break;
            }
        }

        for (id, manifest) in remaining {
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
    }

    /// Convenience alias for disk-only bootstrap in tests.
    pub async fn bootstrap_installed_plugins(self: &Arc<Self>) {
        self.bootstrap_all(&[]).await;
    }

    fn scan_installed_disk_packages(&self) {
        let Ok(entries) = std::fs::read_dir(&self.installed_dir) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();

        for dir in dirs {
            let manifest = match load_package_manifest(&dir) {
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
            let pkg_state = InstalledPackageState {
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

    fn all_known_manifests(&self) -> Vec<(String, PluginManifestV2, bool)> {
        let mut map: BTreeMap<String, (PluginManifestV2, bool)> = BTreeMap::new();
        if let Ok(guard) = self.native_factories.read() {
            for (id, factory) in guard.iter() {
                map.insert(id.clone(), (factory.manifest(), false));
            }
        }
        // Disk-installed packages can override packaged native plugins of the same ID!
        if let Ok(guard) = self.packages.read() {
            for (id, pkg) in guard.iter() {
                map.insert(id.clone(), (pkg.manifest.clone(), true));
            }
        }
        map.into_iter().map(|(id, (m, d))| (id, m, d)).collect()
    }

    pub(crate) fn manifest_for(&self, plugin_id: &str) -> Option<PluginManifestV2> {
        if let Some(pkg) = self
            .packages
            .read()
            .ok()
            .and_then(|g| g.get(plugin_id).cloned())
        {
            return Some(pkg.manifest);
        }
        if let Some(factory) = self
            .native_factories
            .read()
            .ok()
            .and_then(|g| g.get(plugin_id).cloned())
        {
            return Some(factory.manifest());
        }
        self.kernel.active_manifest(plugin_id)
    }

    pub(crate) async fn activate_known_plugin(&self, plugin_id: &str) -> Result<(), String> {
        // Disk package takes precedence over statically packaged factory (zero privilege!).
        if let Some(pkg) = self
            .packages
            .read()
            .ok()
            .and_then(|g| g.get(plugin_id).cloned())
        {
            return self.mount_installed_package(&pkg).await;
        }
        let factory = self
            .native_factories
            .read()
            .ok()
            .and_then(|g| g.get(plugin_id).cloned())
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;
        let manifest = factory.manifest();
        let plugin = factory.build();
        self.mount_zero_privilege(&manifest, plugin).await
    }

    pub(crate) async fn mount_installed_package(
        &self,
        pkg: &InstalledPackageState,
    ) -> Result<(), String> {
        let plugin: Arc<dyn ZeroPrivilegePlugin> = Arc::new(PackageZeroPrivilegePlugin {
            package_dir: pkg.dir.clone(),
            manifest: pkg.manifest.clone(),
            ptc: Arc::clone(&self.ptc),
        });
        self.mount_zero_privilege(&pkg.manifest, plugin).await
    }

    async fn mount_zero_privilege(
        &self,
        manifest: &PluginManifestV2,
        plugin: Arc<dyn ZeroPrivilegePlugin>,
    ) -> Result<(), String> {
        let initial_config = self
            .patch
            .read()
            .map(|p| p.config_for(&manifest.id, &manifest.settings.defaults))
            .unwrap_or_else(|_| manifest.settings.defaults.clone());
        let grants = self
            .patch
            .read()
            .map(|p| p.granted_permissions_for(&manifest.id, &manifest.permissions.required))
            .unwrap_or_else(|_| manifest.permissions.required.clone());

        self.kernel
            .mount_plugin(plugin, Some(initial_config), Some(grants))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub(crate) fn evaluate_manifest_compat(
        &self,
        manifest: &PluginManifestV2,
    ) -> CompatibilityReport {
        self.compatibility
            .read()
            .map(|store| {
                store.evaluate(
                    &manifest.id,
                    &manifest.version,
                    manifest.compatibility.host_api.as_deref(),
                    &manifest.compatibility.platforms,
                )
            })
            .unwrap_or_else(|_| {
                CompatibilityStore::default().evaluate(
                    &manifest.id,
                    &manifest.version,
                    manifest.compatibility.host_api.as_deref(),
                    &manifest.compatibility.platforms,
                )
            })
    }

    /// List every known plugin (packaged `native_module` + disk-installed external packages)
    /// uniformly with live fiber state, permissions, routes, UI declarations, and config.
    pub async fn list_plugins(&self) -> Vec<InstalledPluginView> {
        let mut views = Vec::new();
        let all = self.all_known_manifests();
        let registry = self.kernel.context().plugin_registry();

        for (id, manifest, is_disk) in all {
            let fiber = registry.get(&id);
            let state = fiber
                .as_ref()
                .map(|f| f.state)
                .unwrap_or(FiberState::Disposed);
            let last_error = fiber.and_then(|f| f.last_error);
            let enabled = state == FiberState::Active;
            let ns = format!("plugin:{id}");
            let config = self
                .kernel
                .context()
                .settings()
                .get_redacted(&ns)
                .unwrap_or_else(|| {
                    self.patch
                        .read()
                        .map(|p| p.config_for(&id, &manifest.settings.defaults))
                        .unwrap_or_else(|_| manifest.settings.defaults.clone())
                });
            let grants = if enabled {
                self.kernel.permissions().plugin_grants(&id)
            } else {
                self.patch
                    .read()
                    .map(|p| p.granted_permissions_for(&id, &manifest.permissions.required))
                    .unwrap_or_else(|_| manifest.permissions.required.clone())
            };
            let source = if is_disk {
                self.packages
                    .read()
                    .ok()
                    .and_then(|g| g.get(&id).map(|p| p.source.clone()))
                    .unwrap_or_else(|| "local".to_string())
            } else {
                "packaged".to_string()
            };
            let tools = manifest
                .runtime
                .tools
                .iter()
                .map(|t| t.name.clone())
                .chain(
                    manifest
                        .provides
                        .iter()
                        .filter_map(|p| p.strip_prefix("tool:").map(str::to_string)),
                )
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();

            views.push(InstalledPluginView {
                id: id.clone(),
                name: manifest.name.clone(),
                version: manifest.version.clone(),
                description: manifest.description.clone(),
                kind: manifest.runtime.kind,
                source,
                state,
                enabled,
                listed_by_default: manifest.listed_by_default,
                provides: manifest.provides.clone(),
                dependencies: manifest.required_dependency_targets(),
                dependents: registry.direct_dependents(&id),
                tools,
                permissions_required: manifest.permissions.required.clone(),
                permissions_granted: grants,
                declared_permissions: manifest.permissions.declares.clone(),
                routes: manifest.routes.clone(),
                ui_views: manifest.ui.views.clone(),
                ui_slots: manifest.ui.slots.clone(),
                ui_commands: manifest.ui.commands.clone(),
                settings_scope: manifest.settings.scope,
                config_schema: manifest.settings.schema.clone(),
                ui_schema: manifest.settings.ui_schema.clone(),
                secret_fields: manifest.settings.secret_fields.clone(),
                config,
                compatibility: self.evaluate_manifest_compat(&manifest),
                can_uninstall: is_disk,
                last_error,
            });
        }
        views
    }

    /// Aggregate live UI assembly metadata (views, slots, commands, settings sections)
    /// strictly from active plugins.
    pub async fn ui_assembly(&self) -> UiAssemblySnapshot {
        let mut active_plugins = Vec::new();
        let mut views = Vec::new();
        let mut slots = Vec::new();
        let mut commands = Vec::new();
        let mut settings_sections = Vec::new();

        for manifest in self.kernel.active_manifests() {
            let pid = manifest.id.clone();
            active_plugins.push(pid.clone());

            for view in &manifest.ui.views {
                let asset_url = if view.renderer == PluginUiRenderer::SandboxIframe {
                    view.entry.as_ref().map(|entry| {
                        format!(
                            "/api/v1/plugins/{pid}/assets/{}",
                            entry.trim_start_matches('/')
                        )
                    })
                } else {
                    None
                };
                views.push(UiAssemblyView {
                    plugin_id: pid.clone(),
                    plugin_name: manifest.name.clone(),
                    full_view_id: format!("{pid}:{}", view.id),
                    view: view.clone(),
                    asset_url,
                });
            }

            for slot in &manifest.ui.slots {
                slots.push(UiAssemblySlot {
                    plugin_id: pid.clone(),
                    slot: slot.clone(),
                });
            }

            for cmd in &manifest.ui.commands {
                commands.push(UiAssemblyCommand {
                    plugin_id: pid.clone(),
                    command: cmd.clone(),
                });
            }

            let has_settings =
                manifest.settings.schema.is_some() || manifest.ui.settings_view.is_some();
            if has_settings {
                let ns = format!("plugin:{pid}");
                let value = self
                    .kernel
                    .context()
                    .settings()
                    .get_redacted(&ns)
                    .unwrap_or_else(|| manifest.settings.defaults.clone());
                let settings_asset_url = manifest.ui.settings_view.as_ref().and_then(|sv| {
                    if sv.renderer == PluginUiRenderer::SandboxIframe {
                        sv.entry.as_ref().map(|e| {
                            format!("/api/v1/plugins/{pid}/assets/{}", e.trim_start_matches('/'))
                        })
                    } else {
                        None
                    }
                });
                settings_sections.push(UiAssemblySettingsSection {
                    plugin_id: pid.clone(),
                    plugin_name: manifest.name.clone(),
                    description: manifest.description.clone(),
                    scope: manifest.settings.scope,
                    schema: manifest.settings.schema.clone(),
                    ui_schema: manifest.settings.ui_schema.clone(),
                    secret_fields: manifest.settings.secret_fields.clone(),
                    value,
                    settings_view: manifest.ui.settings_view.clone(),
                    settings_asset_url,
                });
            }
        }

        views.sort_by_key(|v| (v.view.order, v.full_view_id.clone()));
        slots.sort_by_key(|s| (s.slot.order, s.slot.id.clone()));

        UiAssemblySnapshot {
            active_plugins,
            views,
            slots,
            commands,
            settings_sections,
        }
    }

    /// Safely read a static UI asset file owned by an installed plugin.
    pub fn read_plugin_asset(
        &self,
        plugin_id: &str,
        rel_path: &str,
    ) -> Result<(String, Vec<u8>), String> {
        let pkg = self
            .packages
            .read()
            .ok()
            .and_then(|g| g.get(plugin_id).cloned())
            .ok_or_else(|| format!("plugin '{plugin_id}' has no disk UI assets"))?;
        read_package_asset(&pkg.dir, rel_path)
    }

    /// Enable or disable any plugin uniformly with zero-privilege dependency-graph safety.
    pub async fn toggle_plugin(
        &self,
        plugin_id: &str,
        enabled: bool,
        cascade: bool,
    ) -> Result<PluginToggleResult, String> {
        let manifest = self
            .manifest_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;

        let affected = if enabled {
            let compat = self.evaluate_manifest_compat(&manifest);
            if compat.state == CompatibilityState::Incompatible {
                return Err(format!(
                    "plugin '{plugin_id}' is incompatible: {}",
                    compat
                        .reason
                        .as_deref()
                        .unwrap_or("engine constraint mismatch")
                ));
            }
            if !self.kernel.context().plugin_registry().is_active(plugin_id) {
                self.activate_known_plugin(plugin_id).await?;
            }
            vec![plugin_id.to_string()]
        } else if self.kernel.context().plugin_registry().is_active(plugin_id) {
            self.kernel
                .unload_plugin(plugin_id, cascade)
                .await
                .map_err(|e| e.to_string())?
        } else {
            Vec::new()
        };

        if let Ok(mut patch) = self.patch.write() {
            for id in &affected {
                let id_is_disk = self
                    .packages
                    .read()
                    .ok()
                    .is_some_and(|g| g.contains_key(id));
                let id_def_enabled = if id_is_disk {
                    true
                } else {
                    self.default_enabled
                        .read()
                        .ok()
                        .is_some_and(|g| g.is_empty() || g.contains(id))
                };
                patch.set_enabled(id, enabled, id_def_enabled);
            }
            let _ = patch.save(&self.patch_path);
        }

        let state = self
            .kernel
            .context()
            .fiber_info(plugin_id)
            .map(|f| f.state)
            .unwrap_or(if enabled {
                FiberState::Active
            } else {
                FiberState::Disposed
            });

        self.logs.record(
            "info",
            "lifecycle",
            Some(plugin_id),
            None,
            format!(
                "{} plugin '{plugin_id}' (cascade={cascade})",
                if enabled { "Enabled" } else { "Disabled" }
            ),
            json!({ "enabled": enabled, "affected": affected }),
        );

        Ok(PluginToggleResult {
            plugin_id: plugin_id.to_string(),
            enabled,
            state,
            needs_restart: false,
            needs_reload: false,
            affected_plugins: affected,
        })
    }

    /// Update a plugin's isolated configuration live with JSON Schema validation and patch persistence.
    pub fn update_plugin_config(
        &self,
        plugin_id: &str,
        mut next_config: Value,
    ) -> Result<PluginConfigUpdateResult, String> {
        let manifest = self
            .manifest_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;
        if let Some(schema) = &manifest.settings.schema {
            validate_json_schema(schema, &next_config, "$")?;
        }

        let ns = format!("plugin:{plugin_id}");
        // Preserve live secret values when caller echoes back "[REDACTED]" placeholder.
        if let (Some(next_obj), Some(curr_val)) = (
            next_config.as_object_mut(),
            self.kernel.context().settings().get_raw(&ns),
        ) {
            if let Some(curr_obj) = curr_val.as_object() {
                for key in &manifest.settings.secret_fields {
                    if next_obj.get(key).and_then(Value::as_str) == Some("[REDACTED]") {
                        if let Some(existing) = curr_obj.get(key) {
                            next_obj.insert(key.clone(), existing.clone());
                        }
                    }
                }
            }
        }

        let revision = if self.kernel.context().settings().get_redacted(&ns).is_some() {
            self.kernel
                .context()
                .settings()
                .update_checked(&ns, next_config.clone(), None)?
        } else {
            1
        };

        let redacted = self
            .kernel
            .context()
            .settings()
            .get_redacted(&ns)
            .unwrap_or_else(|| {
                redact_secret_fields(&next_config, &manifest.settings.secret_fields)
            });

        // Strip secret fields before persisting to profile.patch.yaml so plaintext secrets
        // are never written to YAML and literal "[REDACTED]" never corrupts saved config.
        let mut persist_cfg = next_config.clone();
        if let Some(obj) = persist_cfg.as_object_mut() {
            for key in &manifest.settings.secret_fields {
                obj.remove(key);
            }
        }
        let mut persist_defaults = manifest.settings.defaults.clone();
        if let Some(obj) = persist_defaults.as_object_mut() {
            for key in &manifest.settings.secret_fields {
                obj.remove(key);
            }
        }

        if let Ok(mut patch) = self.patch.write() {
            patch.set_config(plugin_id, persist_cfg, &persist_defaults);
            patch.save(&self.patch_path)?;
        }

        self.logs.record(
            "info",
            "config",
            Some(plugin_id),
            None,
            format!("Updated config for '{plugin_id}' (rev {revision})"),
            json!({ "revision": revision }),
        );

        Ok(PluginConfigUpdateResult {
            plugin_id: plugin_id.to_string(),
            config: redacted,
            revision,
        })
    }

    /// Update a plugin's granted Host capabilities (enforced Fail-Closed) and hot-reload if active.
    pub async fn update_plugin_permissions(
        &self,
        plugin_id: &str,
        grants: Vec<String>,
    ) -> Result<PluginPermissionsUpdateResult, String> {
        let manifest = self
            .manifest_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;
        if let Ok(mut patch) = self.patch.write() {
            patch.set_granted_permissions(
                plugin_id,
                grants.clone(),
                &manifest.permissions.required,
            );
            patch.save(&self.patch_path)?;
        }
        self.kernel
            .permissions()
            .set_plugin_grants(plugin_id.to_string(), grants.clone());

        let was_active = self.kernel.context().plugin_registry().is_active(plugin_id);
        let mut reloaded = false;
        if was_active {
            let unloaded = self
                .kernel
                .unload_plugin(plugin_id, true)
                .await
                .unwrap_or_else(|_| vec![plugin_id.to_string()]);
            if let Err(err) = self.activate_known_plugin(plugin_id).await {
                return Err(format!(
                    "permissions saved, but plugin '{plugin_id}' failed to re-activate under new grants: {err}"
                ));
            }
            for dep_id in unloaded.into_iter().rev() {
                if dep_id == plugin_id {
                    continue;
                }
                if let Err(err) = self.activate_known_plugin(&dep_id).await {
                    tracing::warn!(
                        plugin = %dep_id,
                        parent = %plugin_id,
                        error = %err,
                        "failed to re-activate cascaded dependent after permission update"
                    );
                }
            }
            reloaded = true;
        }

        self.logs.record(
            "info",
            "security",
            Some(plugin_id),
            None,
            format!("Updated capability grants for '{plugin_id}'"),
            json!({ "grants": grants, "reloaded": reloaded }),
        );

        Ok(PluginPermissionsUpdateResult {
            plugin_id: plugin_id.to_string(),
            granted_permissions: grants,
            reloaded,
        })
    }

    pub fn pending_restarts(&self) -> Vec<PendingRestartItem> {
        self.pending_restarts
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub(crate) fn record_pending_restart(&self, plugin_id: &str, reason: &str) {
        if let Ok(mut guard) = self.pending_restarts.write() {
            guard.retain(|i| i.plugin_id != plugin_id);
            guard.push(PendingRestartItem {
                plugin_id: plugin_id.to_string(),
                reason: reason.to_string(),
                needs_restart: true,
                needs_reload: true,
                recorded_at_ms: Utc::now().timestamp_millis(),
            });
        }
    }
}

fn redact_secret_fields(value: &Value, secret_fields: &[String]) -> Value {
    if secret_fields.is_empty() {
        return value.clone();
    }
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if secret_fields.iter().any(|s| s == k) {
                    let is_empty_str = v.as_str().is_some_and(|s| s.trim().is_empty());
                    if is_empty_str || v.is_null() {
                        out.insert(k.clone(), v.clone());
                    } else {
                        out.insert(k.clone(), Value::String("[REDACTED]".to_string()));
                    }
                } else {
                    out.insert(k.clone(), redact_secret_fields(v, secret_fields));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|i| redact_secret_fields(i, secret_fields))
                .collect(),
        ),
        other => other.clone(),
    }
}
