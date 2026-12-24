//! Authoritative Zero-Privilege `PluginManager` owning strictly the Host plugin
//! lifecycle: native_module + disk package registry, topological activation,
//! Fail-Closed permission grant management, layered `profile.patch.yaml`, SemVer
//! `compatibility.json` exemptions, serialized FIFO install/update/uninstall queue,
//! UI assembly aggregation, static UI asset serving, JSONL logs, and diagnostics.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_runtime::{
    Context, FiberState, HostKernel, PluginManifestV2, WasmJsExecutorPort, ZeroPrivilegePlugin,
};
use chrono::Utc;

use crate::config::transaction::ProfileState;
use crate::fiber_bridge::InstalledPackageState;
use crate::log_store::{InstalledVersionsLedger, PendingRestartItem, PluginLogStore};
use crate::manifest::{CompatibilityReport, CompatibilityStore};
use crate::market::PluginMarketService;
use crate::task_queue::PluginTaskQueue;
use agistack_runtime::PluginFactory;

pub use crate::fiber_bridge::{
    InstalledPluginView, PluginConfigUpdateResult, PluginInspectResult, PluginInstallRequest,
    PluginToggleResult,
};

/// One row of a conditional profile edit. Config may include secret values
/// and must never be written to logs or serialized directly to the patch.
#[derive(Clone, Default)]
pub struct PluginRowChange {
    pub row_id: String,
    pub op: PluginRowOp,
    pub plugin_id: Option<String>,
    pub enabled: Option<bool>,
    pub config: Option<serde_json::Value>,
    pub expected_revision: Option<u64>,
    pub granted_permissions: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PluginRowOp {
    #[default]
    Patch,
    Insert,
    Remove,
}

type PluginOverview = (Vec<InstalledPluginView>, u64);
type UpdateFeed = tokio::sync::watch::Sender<Option<Arc<PluginOverview>>>;

// Always retire the read view before unlocking the profile, including on
// early return, cancellation and rollback.
struct UpdateView<'a>(&'a UpdateFeed);

impl Drop for UpdateView<'_> {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}

/// Unified zero-privilege runtime plugin manager.
///
/// Treats statically packaged `native_module` plugins and disk-installed
/// external packages identically through `HostKernel::mount_plugin`.
pub struct PluginManager {
    pub(crate) external_disabled: std::sync::atomic::AtomicBool,
    pub(crate) strict_packages: std::sync::atomic::AtomicBool,
    pub(crate) profile_name: String,
    host_version: String,
    pub(crate) profile_dir: PathBuf,
    pub(crate) installed_dir: PathBuf,
    pub(crate) patch_path: PathBuf,
    pub(crate) compat_path: PathBuf,
    pub(crate) ledger_path: PathBuf,
    pub(crate) kernel: HostKernel,
    pub(crate) reviewed_archives: crate::market_download::ReviewedArchives,
    pub(crate) sidecars: crate::execution::PublishedSidecars,
    pub(crate) process_diagnostics: crate::process_diagnostics::ProcessDiagnostics,
    pub(crate) ptc: Arc<dyn WasmJsExecutorPort>,
    pub(crate) native_factories: RwLock<BTreeMap<String, Arc<dyn PluginFactory>>>,
    pub(crate) default_enabled: RwLock<BTreeSet<String>>,
    pub(crate) patch: RwLock<ProfileState>,
    update_view: UpdateFeed,
    pub(crate) config_serial: tokio::sync::Mutex<()>,
    pub(crate) compatibility: RwLock<CompatibilityStore>,
    pub(crate) ledger: RwLock<InstalledVersionsLedger>,
    pub(crate) packages: RwLock<BTreeMap<String, InstalledPackageState>>,
    pub(crate) pending_restarts: RwLock<Vec<PendingRestartItem>>,
    pub(crate) cascade_disabled_dependents: RwLock<BTreeMap<String, Vec<String>>>,
    pub(crate) market: Arc<PluginMarketService>,
    pub(crate) tasks: Arc<PluginTaskQueue>,
    pub(crate) logs: Arc<PluginLogStore>,
    pub(crate) ui_leases: crate::ui::UiLeases,
    pub(crate) artifact_cache: crate::lifecycle::artifacts::ArtifactCache,
    pub(crate) client_slots: Arc<crate::client_slots::ClientSlotsBroker>,
    pub(crate) session_plugins: Arc<crate::session_plugins::SessionDynamicPluginManager>,
    pub(crate) bootstrap_state: RwLock<crate::lifecycle::first_boot::BootstrapState>,
    pub(crate) default_plugins_spec: RwLock<Vec<String>>,
    pub(crate) seed_plugins_dir: RwLock<Option<PathBuf>>,
}

impl PluginManager {
    pub(crate) fn external_plugins_disabled(&self) -> bool {
        self.external_disabled
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Validate strict SemVer 2.0.0 (`MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`)
    /// with no leading `v` prefix and no invalid leading zeros.
    pub fn is_valid_strict_semver(raw: &str) -> bool {
        semver::Version::parse(raw).is_ok()
    }

    /// Resolve an optional build-time release version (such as
    /// `option_env!("AGISTACK_RELEASE_VERSION")`) into the canonical immutable
    /// Host product version. Non-release builds and missing/blank values fall
    /// back to `CARGO_PKG_VERSION` (`0.2.0`); malformed non-empty strings fail
    /// closed.
    pub fn resolve_host_product_version(raw: Option<&str>) -> Result<String, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ver) if Self::is_valid_strict_semver(ver) => Ok(ver.to_owned()),
            Some(bad) => Err(format!(
                "invalid host product version '{bad}': expected strict SemVer (e.g. 0.3.0-beta.1 or 0.3.0)"
            )),
            None => Ok(env!("CARGO_PKG_VERSION").to_owned()),
        }
    }

    pub fn new(
        profile_name: impl Into<String>,
        data_dir: &Path,
        kernel: HostKernel,
        ptc: Arc<dyn WasmJsExecutorPort>,
    ) -> Arc<Self> {
        Self::construct(
            profile_name,
            data_dir,
            kernel,
            ptc,
            env!("CARGO_PKG_VERSION").to_owned(),
        )
    }

    /// Construct a [`PluginManager`] stamped with an immutable Host product
    /// version derived from the build's release version (`None` / blank falls
    /// back to `CARGO_PKG_VERSION`; malformed SemVer fails closed).
    pub fn new_with_host_version(
        profile_name: impl Into<String>,
        data_dir: &Path,
        kernel: HostKernel,
        ptc: Arc<dyn WasmJsExecutorPort>,
        host_version: Option<&str>,
    ) -> Result<Arc<Self>, String> {
        let resolved = Self::resolve_host_product_version(host_version)?;
        Ok(Self::construct(
            profile_name,
            data_dir,
            kernel,
            ptc,
            resolved,
        ))
    }

    fn construct(
        profile_name: impl Into<String>,
        data_dir: &Path,
        kernel: HostKernel,
        ptc: Arc<dyn WasmJsExecutorPort>,
        host_version: String,
    ) -> Arc<Self> {
        let profile_name = profile_name.into();
        let profile_dir = data_dir.join("profiles").join(&profile_name);
        let installed_dir = profile_dir.join("installed");
        let patch_path = profile_dir.join("profile.patch.yaml");
        let compat_path = profile_dir.join("compatibility.json");
        let ledger_path = profile_dir.join("installed-versions.json");
        let log_path = profile_dir.join("plugin-hub.log");

        let _ = std::fs::create_dir_all(&installed_dir);
        let patch = ProfileState::load(&patch_path);
        let compatibility = CompatibilityStore::load(&compat_path);
        let ledger = InstalledVersionsLedger::load(&ledger_path);
        let market = Arc::new(PluginMarketService::open(&profile_dir));
        let tasks = Arc::new(PluginTaskQueue::new());
        let logs = Arc::new(PluginLogStore::open(log_path));
        let ui_leases = crate::ui::UiLeases::load(&profile_dir);
        let client_slots = Arc::new(crate::client_slots::ClientSlotsBroker::new());
        let session_plugins = Arc::new(crate::session_plugins::SessionDynamicPluginManager::new(
            &profile_dir,
        ));
        let initial_bootstrap = crate::lifecycle::first_boot::BootstrapState::load(
            &profile_dir.join(".bootstrap-state.json"),
        )
        .unwrap_or_default();

        let initial_cascade = patch.cascade_disabled_dependents.clone();
        let mgr = Arc::new(Self {
            external_disabled: std::sync::atomic::AtomicBool::new(false),
            strict_packages: std::sync::atomic::AtomicBool::new(false),
            profile_name,
            host_version,
            profile_dir,
            installed_dir,
            patch_path,
            compat_path,
            ledger_path,
            kernel,
            sidecars: Default::default(),
            process_diagnostics: Default::default(),
            reviewed_archives: Default::default(),
            ptc,
            native_factories: RwLock::new(BTreeMap::new()),
            default_enabled: RwLock::new(BTreeSet::new()),
            patch: RwLock::new(patch),
            update_view: tokio::sync::watch::channel(None).0,
            config_serial: tokio::sync::Mutex::new(()),
            compatibility: RwLock::new(compatibility),
            ledger: RwLock::new(ledger),
            packages: RwLock::new(BTreeMap::new()),
            pending_restarts: RwLock::new(Vec::new()),
            cascade_disabled_dependents: RwLock::new(initial_cascade),
            market,
            tasks,
            logs,
            ui_leases,
            artifact_cache: crate::lifecycle::artifacts::ArtifactCache::new(),
            client_slots,
            session_plugins,
            bootstrap_state: RwLock::new(initial_bootstrap),
            default_plugins_spec: RwLock::new(Vec::new()),
            seed_plugins_dir: RwLock::new(None),
        });
        mgr.register_host_event_handlers();
        mgr
    }

    /// Invalidate cached artifact verifications after an external trust-store change.
    pub fn reload_trust_store(&self) -> u64 {
        self.artifact_cache.bump_trust_store_generation()
    }

    /// Enable publisher verification for legacy local development directories as well.
    /// Signed-format packages and remote downloads always enforce trust.
    pub fn enforce_package_trust(&self) {
        self.strict_packages
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Attach a shared multi-replica UI lease persistence backend (such as PostgreSQL).
    /// Switches UI lease storage off local `ui-leases.json` and enables deterministic
    /// cross-pod lease generation tokens (`cloud-{generation}`).
    pub fn attach_ui_lease_backend(&self, backend: Arc<dyn crate::ui::UiLeaseBackend>) {
        self.ui_leases.attach_backend(backend);
    }

    /// Return the content digest of the currently installed disk package for `plugin_id`,
    /// if installed on disk (used for deterministic cross-replica plugin generations).
    pub fn installed_artifact_digest(&self, plugin_id: &str) -> Option<String> {
        let pkg = self.disk_package_for(plugin_id)?;
        if let Some(sha) = self
            .ledger
            .read()
            .ok()
            .and_then(|ledger| {
                ledger
                    .packages
                    .get(&pkg.manifest.id)
                    .map(|r| r.sha256.clone())
            })
            .filter(|s| !s.is_empty())
        {
            return Some(sha);
        }
        pkg.package_binding.filter(|s| !s.is_empty())
    }

    pub fn kernel(&self) -> &HostKernel {
        &self.kernel
    }

    /// Immutable Host product version stamped at initialization (never mutable
    /// by HTTP requests or plugins). Distinct from `AGISTACK_PLUGIN_API_VERSION`
    /// (`host_api`, which remains anchored at `0.2.0`).
    pub fn host_version(&self) -> &str {
        &self.host_version
    }

    pub fn runtime(&self) -> &Context {
        self.kernel.context()
    }

    pub fn ptc(&self) -> &Arc<dyn WasmJsExecutorPort> {
        &self.ptc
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

    pub fn session_plugins(&self) -> &Arc<crate::session_plugins::SessionDynamicPluginManager> {
        &self.session_plugins
    }

    pub async fn inspect_client_slots(
        &self,
        tenant_id: &str,
        session_id: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        self.client_slots
            .request_snapshot(&self.kernel, tenant_id, session_id, timeout_ms)
            .await
    }

    pub fn submit_client_slots_reply(
        &self,
        request_id: &str,
        caller_tenant_id: &str,
        snapshot: crate::client_slots::ClientSlotsSnapshot,
    ) -> Result<(), String> {
        self.client_slots
            .submit_reply(request_id, caller_tenant_id, snapshot)
    }

    pub fn profile_name(&self) -> &str {
        &self.profile_name
    }

    /// Translate a retired capability on a single packaged plugin only.
    /// Keep an explicit deny list (including an empty grant list) intact.
    pub fn rename_legacy_grant(&self, plugin: &str, old: &str, new: &str) {
        let Ok(mut patch) = self.patch.write() else {
            return;
        };
        let Some(grants) = patch
            .current
            .plugins
            .get_mut(plugin)
            .and_then(|p| p.granted_permissions.as_mut())
        else {
            return;
        };
        if grants.iter().any(|g| g == old) {
            grants.retain(|g| g != old);
            if !grants.iter().any(|g| g == new) {
                grants.push(new.into());
            }
        }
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
        if let Some(pkg) = self.disk_package_for(plugin_id) {
            let mut manifest = pkg.manifest;
            manifest.id = plugin_id.into();
            return Some(manifest);
        }
        let package = self.instance_package(plugin_id);
        if let Some(factory) = self
            .native_factories
            .read()
            .ok()
            .and_then(|g| g.get(package.as_deref().unwrap_or(plugin_id)).cloned())
        {
            let mut manifest = factory.manifest();
            manifest.id = plugin_id.to_owned();
            return Some(manifest);
        }
        self.kernel.active_manifest(plugin_id)
    }

    pub(crate) async fn activate_known_plugin(&self, plugin_id: &str) -> Result<(), String> {
        self.activate_with_grants(plugin_id, None).await
    }

    pub(crate) async fn activate_with_grants(
        &self,
        plugin_id: &str,
        grants: Option<Vec<String>>,
    ) -> Result<(), String> {
        self.activate_registered(plugin_id, grants, false).await
    }

    pub(crate) async fn activate_registered(
        &self,
        plugin_id: &str,
        grants: Option<Vec<String>>,
        restoring: bool,
    ) -> Result<(), String> {
        // Disk package takes precedence over statically packaged factory (zero privilege!).
        if let Some(pkg) = self.disk_package_for(plugin_id) {
            let mut manifest = pkg.manifest.clone();
            manifest.id = plugin_id.into();
            return self
                .mount_zero_privilege(
                    &manifest,
                    self.prepare_disk_implementation(&pkg, false, restoring)
                        .await?,
                    grants,
                )
                .await;
        }
        self.activate_native_plugin(plugin_id, grants).await
    }

    pub(crate) async fn mount_installed_package(
        &self,
        pkg: &InstalledPackageState,
        grants: Option<Vec<String>>,
        replacing: bool,
    ) -> Result<(), String> {
        let plugin = self.disk_implementation(pkg, replacing).await?;
        self.mount_zero_privilege(&pkg.manifest, plugin, grants)
            .await
    }

    pub(crate) async fn mount_zero_privilege(
        &self,
        manifest: &PluginManifestV2,
        plugin: Arc<dyn ZeroPrivilegePlugin>,
        staged_grants: Option<Vec<String>>,
    ) -> Result<(), String> {
        // bootstrap, install and lifecycle transactions own config_serial.
        self.patch_revision()?;
        self.recover_config(manifest).await?;
        let (mut initial_config, grants) = {
            let patch = self
                .patch
                .read()
                .map_err(|_| crate::config::commit::RECOVERY_PENDING)?;
            let cfg = patch.config_for(
                &manifest.id,
                &self.kernel.effective_settings(manifest).defaults,
            );
            let grants = staged_grants.unwrap_or_else(|| {
                patch.granted_permissions_for(&manifest.id, &manifest.permissions.required)
            });
            (cfg, grants)
        };
        self.hydrate_config_secrets(&manifest.id, manifest, &mut initial_config)
            .await;

        let resource = self.resource_id(&manifest.id)?;
        self.mount_prepared(manifest, plugin, initial_config, grants, &resource)
            .await
    }

    pub(crate) async fn mount_prepared(
        &self,
        manifest: &PluginManifestV2,
        plugin: Arc<dyn ZeroPrivilegePlugin>,
        initial_config: serde_json::Value,
        grants: Vec<String>,
        resource: &str,
    ) -> Result<(), String> {
        let plugin: Arc<dyn ZeroPrivilegePlugin> = match manifest.runtime.limits.max_wall_ms {
            Some(ms) => Arc::new(crate::lifecycle::TimedActivation {
                plugin,
                timeout: std::time::Duration::from_millis(ms),
            }),
            None => plugin,
        };
        let binding = (resource != manifest.id).then_some((manifest.id.as_str(), resource));
        let previous_grants = self.kernel.permissions().plugin_grants(&manifest.id);
        let result = self
            .kernel
            .mount_plugin_at_row(plugin, Some(initial_config), Some(grants), binding)
            .await
            .map_err(|e| e.to_string())
            .and_then(|_| {
                if self.runtime().plugin_registry().is_active(&manifest.id) {
                    Ok(())
                } else {
                    Err(format!("plugin '{}' failed to activate", manifest.id))
                }
            });
        if result.is_err() {
            self.kernel
                .permissions()
                .set_plugin_grants(manifest.id.clone(), previous_grants);
        }
        result
    }

    pub(crate) fn evaluate_manifest_compat(
        &self,
        manifest: &PluginManifestV2,
    ) -> CompatibilityReport {
        self.compatibility
            .read()
            .map(|store| {
                store.evaluate_for_profile(
                    &manifest.id,
                    &manifest.version,
                    manifest.compatibility.host_api.as_deref(),
                    &manifest.compatibility.platforms,
                    Some(&self.profile_name),
                )
            })
            .unwrap_or_else(|_| {
                CompatibilityStore::default().evaluate_for_profile(
                    &manifest.id,
                    &manifest.version,
                    manifest.compatibility.host_api.as_deref(),
                    &manifest.compatibility.platforms,
                    Some(&self.profile_name),
                )
            })
    }

    /// List every known plugin (packaged `native_module` + disk-installed external packages)
    /// uniformly with live fiber state, permissions, routes, UI declarations, and config.
    pub async fn list_plugins(&self) -> Vec<InstalledPluginView> {
        self.list_plugins_versioned()
            .await
            .map(|(views, _)| views)
            .unwrap_or_default()
    }

    /// An update can hold the profile through signature verification and
    /// activation. Keep one redacted, committed read view under that lock so
    /// overview requests cannot occupy all the renderer connections.
    pub(crate) async fn lock_install_profile(
        &self,
        updating: bool,
    ) -> Result<impl Send + '_, String> {
        let serial = self.lock_profile().await?;
        let view = if updating {
            let snapshot = self.collect_plugin_views().await?;
            self.update_view.send_replace(Some(Arc::new(snapshot)));
            Some(UpdateView(&self.update_view))
        } else {
            None
        };
        // Tuple fields drop in order. Readers cannot outlive this transaction.
        Ok((view, serial))
    }

    pub(crate) fn retire_update_view(&self) {
        self.update_view
            .send_if_modified(|view| view.take().is_some());
    }

    pub async fn list_plugins_versioned(&self) -> Result<(Vec<InstalledPluginView>, u64), String> {
        // Subscribe before waiting for the lock so a request arriving while
        // the snapshot is being prepared can also use it.
        let mut views = self.update_view.subscribe();
        let _serial = tokio::select! {
            biased;
            Ok(view) = views.wait_for(Option::is_some) => {
                let snapshot = Arc::clone(view.as_ref().expect("matched a published view"));
                drop(view);
                return Ok((*snapshot).clone());
            }
            locked = self.lock_profile() => locked?,
        };
        self.collect_plugin_views().await
    }

    async fn collect_plugin_views(&self) -> Result<PluginOverview, String> {
        let revision = self.patch_revision()?;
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
            let (config, config_revision) = self
                .config_snapshot(&id)
                .await
                .map(|snapshot| (snapshot.config, snapshot.revision))
                .unwrap_or_else(|_| (serde_json::json!({}), 0));
            let grants = if enabled {
                self.kernel.permissions().plugin_grants(&id)
            } else {
                self.patch
                    .read()
                    .map(|p| p.granted_permissions_for(&id, &manifest.permissions.required))
                    .unwrap_or_else(|_| manifest.permissions.required.clone())
            };
            let source = if is_disk {
                self.disk_package_for(&id)
                    .map(|p| p.source)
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
                release: self.release_view(&id),
                execution: if enabled && manifest.runtime.is_process() {
                    self.process_diagnostics.snapshot(&id)
                } else {
                    None
                },
                plugin_id: self.instance_package(&id),
                multi_instance: manifest.multi_instance,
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
                permissions_optional: manifest.permissions.optional.clone(),
                permissions_granted: grants,
                declared_permissions: manifest.permissions.declares.clone(),
                routes: manifest.routes.clone(),
                ui_views: manifest.ui.views.clone(),
                ui_slots: manifest.ui.slots.clone(),
                ui_commands: manifest.ui.commands.clone(),
                settings_scope: manifest.settings.scope,
                has_settings_view: manifest.ui.settings_view.is_some(),
                config_schema: self.kernel.effective_settings(&manifest).schema.clone(),
                ui_schema: manifest.settings.ui_schema.clone(),
                secret_fields: manifest.settings.effective_secret_fields(),
                config,
                config_revision,
                compatibility: self.evaluate_manifest_compat(&manifest),
                can_uninstall: is_disk
                    && self.instance_package(&id).is_none()
                    && !self.has_instances(&id),
                last_error,
            });
        }
        Ok((views, revision))
    }

    pub fn process_native_promotions(&self, plugin_id: &str) -> u64 {
        self.process_diagnostics.native_promotions(plugin_id)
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

#[cfg(test)]
mod host_version_tests {
    use super::*;
    use crate::manifest::AGISTACK_PLUGIN_API_VERSION;

    #[test]
    fn resolve_host_product_version_handles_fallback_beta_stable_and_invalid() {
        assert_eq!(
            PluginManager::resolve_host_product_version(None).unwrap(),
            "0.2.0"
        );
        assert_eq!(
            PluginManager::resolve_host_product_version(Some("")).unwrap(),
            "0.2.0"
        );
        assert_eq!(
            PluginManager::resolve_host_product_version(Some("   ")).unwrap(),
            "0.2.0"
        );
        assert_eq!(
            PluginManager::resolve_host_product_version(Some("0.3.0-beta.1")).unwrap(),
            "0.3.0-beta.1"
        );
        assert_eq!(
            PluginManager::resolve_host_product_version(Some(" 0.3.0 ")).unwrap(),
            "0.3.0"
        );
        assert_eq!(
            PluginManager::resolve_host_product_version(Some("0.3.0+build.42")).unwrap(),
            "0.3.0+build.42"
        );
        for bad in [
            "v0.3.0",
            "0.3",
            "01.2.3",
            "0.3.0-beta.01",
            "0.3.0-",
            "0.3.0+",
        ] {
            assert!(
                PluginManager::resolve_host_product_version(Some(bad)).is_err(),
                "expected invalid semver '{bad}' to fail closed"
            );
        }
    }

    #[test]
    fn host_capabilities_snapshot_tracks_immutable_product_version_and_keeps_host_api_0_2_0() {
        let dir = tempfile::tempdir().unwrap();
        let ptc: Arc<dyn WasmJsExecutorPort> =
            Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new());

        let default_pm = PluginManager::new(
            "desktop",
            dir.path(),
            HostKernel::new("desktop"),
            Arc::clone(&ptc),
        );
        assert_eq!(default_pm.host_version(), "0.2.0");
        let default_snap = default_pm.host_capabilities_snapshot();
        assert_eq!(default_snap.host_version, "0.2.0");
        assert_eq!(default_snap.host_api, AGISTACK_PLUGIN_API_VERSION);
        assert_eq!(default_snap.host_api, "0.2.0");
        assert_eq!(default_snap.max_schema_version, "2.2");

        let blank_pm = PluginManager::new_with_host_version(
            "desktop",
            dir.path(),
            HostKernel::new("desktop"),
            Arc::clone(&ptc),
            Some("  "),
        )
        .unwrap();
        assert_eq!(blank_pm.host_version(), "0.2.0");
        assert_eq!(blank_pm.host_capabilities_snapshot().host_version, "0.2.0");

        for version in ["0.3.0-beta.1", "0.3.0"] {
            let pm = PluginManager::new_with_host_version(
                "desktop",
                dir.path(),
                HostKernel::new("desktop"),
                Arc::clone(&ptc),
                Some(version),
            )
            .unwrap();
            assert_eq!(pm.host_version(), version);
            let snap = pm.host_capabilities_snapshot();
            assert_eq!(snap.host_version, version);
            assert_eq!(snap.host_api, "0.2.0");
            assert_eq!(snap.max_schema_version, "2.2");
        }

        assert!(PluginManager::new_with_host_version(
            "desktop",
            dir.path(),
            HostKernel::new("desktop"),
            ptc,
            Some("v0.3.0-beta.1"),
        )
        .is_err());
    }
}
