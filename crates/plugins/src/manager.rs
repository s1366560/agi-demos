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
    Context, FiberState, HostKernel, PluginManifestV2, PluginUiRenderer, ZeroPrivilegePlugin,
};
use chrono::Utc;
use serde_json::json;

use crate::fiber_bridge::{
    InstalledPackageState, PackageZeroPrivilegePlugin, PluginFactory,
    PluginPermissionsUpdateResult, UiAssemblyCommand, UiAssemblySettingsSection, UiAssemblySlot,
    UiAssemblySnapshot, UiAssemblyView,
};
use crate::log_store::{InstalledVersionsLedger, PendingRestartItem, PluginLogStore};
use crate::manifest::{
    read_package_asset, CompatibilityReport, CompatibilityState, CompatibilityStore,
    ProfilePatchFile,
};
use crate::market::PluginMarketService;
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
    pub(crate) ptc: Arc<WasmtimePtcRuntime>,
    pub(crate) native_factories: RwLock<BTreeMap<String, Arc<dyn PluginFactory>>>,
    pub(crate) default_enabled: RwLock<BTreeSet<String>>,
    pub(crate) patch: RwLock<ProfilePatchFile>,
    pub(crate) compatibility: RwLock<CompatibilityStore>,
    pub(crate) ledger: RwLock<InstalledVersionsLedger>,
    pub(crate) packages: RwLock<BTreeMap<String, InstalledPackageState>>,
    pub(crate) pending_restarts: RwLock<Vec<PendingRestartItem>>,
    pub(crate) cascade_disabled_dependents: RwLock<BTreeMap<String, Vec<String>>>,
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

        let mgr = Arc::new(Self {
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
            cascade_disabled_dependents: RwLock::new(BTreeMap::new()),
            market,
            tasks,
            logs,
        });
        mgr.register_host_event_handlers();
        mgr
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
        self.activate_native_plugin(plugin_id).await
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

    pub(crate) async fn mount_zero_privilege(
        &self,
        manifest: &PluginManifestV2,
        plugin: Arc<dyn ZeroPrivilegePlugin>,
    ) -> Result<(), String> {
        // Drop RwLock guards strictly before awaiting secret hydration and plugin mount.
        let (mut initial_config, grants) = {
            let patch_guard = self.patch.read();
            let cfg = patch_guard
                .as_ref()
                .map(|p| p.config_for(&manifest.id, &manifest.settings.defaults))
                .unwrap_or_else(|_| manifest.settings.defaults.clone());
            let grants = patch_guard
                .as_ref()
                .map(|p| p.granted_permissions_for(&manifest.id, &manifest.permissions.required))
                .unwrap_or_else(|_| manifest.permissions.required.clone());
            (cfg, grants)
        };

        self.hydrate_config_secrets(&manifest.id, manifest, &mut initial_config)
            .await;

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
            let config = self
                .get_plugin_config(&id)
                .await
                .unwrap_or_else(|_| manifest.settings.defaults.clone());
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
                secret_fields: manifest.settings.effective_secret_fields(),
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
                    secret_fields: manifest.settings.effective_secret_fields(),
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
            let mut enabled_ids = vec![plugin_id.to_string()];
            if cascade {
                let tracked = self
                    .cascade_disabled_dependents
                    .write()
                    .ok()
                    .and_then(|mut m| m.remove(plugin_id))
                    .unwrap_or_default();
                let candidates = if !tracked.is_empty() {
                    tracked
                } else {
                    self.discover_default_enabled_dependents(plugin_id, &manifest)
                };
                self.reactivate_dependents_topologically(&candidates, &mut enabled_ids)
                    .await;
            }
            enabled_ids
        } else if self.kernel.context().plugin_registry().is_active(plugin_id) {
            let unloaded = self
                .kernel
                .unload_plugin(plugin_id, cascade)
                .await
                .map_err(|e| e.to_string())?;
            if cascade {
                let deps: Vec<String> = unloaded
                    .iter()
                    .rev()
                    .filter(|id| id.as_str() != plugin_id)
                    .cloned()
                    .collect();
                if let Ok(mut map) = self.cascade_disabled_dependents.write() {
                    if deps.is_empty() {
                        map.remove(plugin_id);
                    } else {
                        map.insert(plugin_id.to_string(), deps);
                    }
                }
            }
            unloaded
        } else {
            // Even when already inactive/failed, persist the disabled intent in profile.patch.yaml.
            vec![plugin_id.to_string()]
        };

        if let Ok(mut patch) = self.patch.write() {
            for id in &affected {
                let id_def_enabled = self.is_default_enabled(id);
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

    fn is_default_enabled(&self, plugin_id: &str) -> bool {
        let is_disk = self
            .packages
            .read()
            .ok()
            .is_some_and(|g| g.contains_key(plugin_id));
        if is_disk {
            true
        } else {
            self.default_enabled
                .read()
                .ok()
                .is_some_and(|g| g.is_empty() || g.contains(plugin_id))
        }
    }

    fn discover_default_enabled_dependents(
        &self,
        root_id: &str,
        root_manifest: &PluginManifestV2,
    ) -> Vec<String> {
        let mut root_targets: BTreeSet<String> = BTreeSet::new();
        root_targets.insert(root_id.to_string());
        for p in &root_manifest.provides {
            root_targets.insert(p.clone());
        }
        for h in &root_manifest.events.handles {
            root_targets.insert(format!("event:{}", h.topic));
        }
        let all = self.all_known_manifests();
        let registry = self.kernel.context().plugin_registry();
        let mut selected = Vec::new();
        let mut selected_set = BTreeSet::new();
        loop {
            let mut added = false;
            for (id, manifest, _) in &all {
                if id == root_id || selected_set.contains(id) || registry.is_active(id) {
                    continue;
                }
                if !self.is_default_enabled(id) {
                    continue;
                }
                let depends_on_wave = manifest
                    .required_dependency_targets()
                    .iter()
                    .any(|dep| root_targets.contains(dep));
                if depends_on_wave {
                    selected_set.insert(id.clone());
                    selected.push(id.clone());
                    root_targets.insert(id.clone());
                    for p in &manifest.provides {
                        root_targets.insert(p.clone());
                    }
                    for h in &manifest.events.handles {
                        root_targets.insert(format!("event:{}", h.topic));
                    }
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
        selected
    }

    async fn reactivate_dependents_topologically(
        &self,
        candidates: &[String],
        enabled_ids: &mut Vec<String>,
    ) {
        let mut pending: Vec<String> = candidates
            .iter()
            .filter(|id| !self.kernel.context().plugin_registry().is_active(id))
            .cloned()
            .collect();
        while !pending.is_empty() {
            let mut progressed = false;
            let mut next_pending = Vec::new();
            for dep_id in pending {
                let Some(dep_manifest) = self.manifest_for(&dep_id) else {
                    continue;
                };
                let deps_ready = dep_manifest
                    .required_dependency_targets()
                    .iter()
                    .all(|target| self.kernel.is_dependency_satisfied(target));
                if !deps_ready {
                    next_pending.push(dep_id);
                    continue;
                }
                let compat = self.evaluate_manifest_compat(&dep_manifest);
                if compat.state == CompatibilityState::Incompatible {
                    continue;
                }
                match self.activate_known_plugin(&dep_id).await {
                    Ok(()) => {
                        if !enabled_ids.contains(&dep_id) {
                            enabled_ids.push(dep_id);
                        }
                        progressed = true;
                    }
                    Err(err) => {
                        tracing::warn!(
                            plugin = %dep_id,
                            error = %err,
                            "failed to cascade re-enable dependent plugin"
                        );
                    }
                }
            }
            if !progressed {
                break;
            }
            pending = next_pending;
        }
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

        let prev_state = self.kernel.context().fiber_info(plugin_id).map(|f| f.state);
        let was_active = prev_state == Some(FiberState::Active);
        let was_failed = prev_state == Some(FiberState::Failed);
        let is_enabled_in_profile = self
            .patch
            .read()
            .ok()
            .map(|p| p.is_enabled(plugin_id, self.is_default_enabled(plugin_id)))
            .unwrap_or_else(|| self.is_default_enabled(plugin_id));
        let mut reloaded = false;
        if was_active {
            let unloaded = self
                .kernel
                .unload_plugin(plugin_id, true)
                .await
                .unwrap_or_else(|_| vec![plugin_id.to_string()]);
            let cascaded_deps: Vec<String> = unloaded
                .iter()
                .rev()
                .filter(|id| id.as_str() != plugin_id)
                .cloned()
                .collect();
            if let Err(err) = self.activate_known_plugin(plugin_id).await {
                if !cascaded_deps.is_empty() {
                    if let Ok(mut map) = self.cascade_disabled_dependents.write() {
                        map.insert(plugin_id.to_string(), cascaded_deps);
                    }
                }
                return Err(format!(
                    "permissions saved, but plugin '{plugin_id}' failed to re-activate under new grants: {err}"
                ));
            }
            let mut restored = vec![plugin_id.to_string()];
            self.reactivate_dependents_topologically(&cascaded_deps, &mut restored)
                .await;
            reloaded = true;
        } else if was_failed && is_enabled_in_profile {
            let compat = self.evaluate_manifest_compat(&manifest);
            let deps_ready = manifest
                .required_dependency_targets()
                .iter()
                .all(|target| self.kernel.is_dependency_satisfied(target));
            if compat.state != CompatibilityState::Incompatible
                && deps_ready
                && self.activate_known_plugin(plugin_id).await.is_ok()
            {
                let tracked = self
                    .cascade_disabled_dependents
                    .write()
                    .ok()
                    .and_then(|mut m| m.remove(plugin_id))
                    .unwrap_or_default();
                if !tracked.is_empty() {
                    let mut restored = vec![plugin_id.to_string()];
                    self.reactivate_dependents_topologically(&tracked, &mut restored)
                        .await;
                }
                reloaded = true;
            }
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
