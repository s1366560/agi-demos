//! Serialized FIFO install, update, uninstall, staging, and atomic rollback
//! routines for [`PluginManager`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agistack_runtime::{is_valid_plugin_id, PluginManifestV2, PluginRuntimeKind};
use chrono::Utc;
use serde_json::json;

use crate::archive::extract_archive_safe;
use crate::builtin_catalog::{find_curated_plugin, materialize_curated_plugin};
use crate::diagnostics::{compute_dir_sha256, copy_dir_safe};
use crate::fiber_bridge::{InstalledPackageState, PluginInstallRequest};
use crate::log_store::InstalledVersionRecord;
use crate::manager::PluginManager;
use crate::manifest::{load_package_manifest, verify_package_entries, CompatibilityState};
use crate::market::read_package_readme;
use crate::market_download::download_remote_archive;
use crate::task_queue::{PluginTaskKind, PluginTaskSnapshot, TaskCompletion, TaskContext};

impl PluginManager {
    pub fn enqueue_install(
        self: &Arc<Self>,
        req: PluginInstallRequest,
    ) -> Result<PluginTaskSnapshot, String> {
        let spec = req.spec.trim().to_string();
        if spec.is_empty() {
            return Err("install spec must not be empty".into());
        }
        let target_label = guess_plugin_id_from_spec(&spec);
        let mgr = Arc::clone(self);
        let spec_for_task = spec.clone();

        self.tasks.enqueue(
            PluginTaskKind::Install,
            target_label,
            spec,
            move |ctx| async move { mgr.execute_install_task(ctx, req, &spec_for_task).await },
        )
    }

    pub fn enqueue_update(self: &Arc<Self>, plugin_id: &str) -> Result<PluginTaskSnapshot, String> {
        let pid = plugin_id.trim().to_string();
        if !self
            .packages
            .read()
            .ok()
            .is_some_and(|g| g.contains_key(&pid))
        {
            return Err(format!("plugin '{pid}' is not a disk-installed package"));
        }
        let source = self
            .ledger
            .read()
            .ok()
            .and_then(|l| l.packages.get(&pid).map(|r| r.source.clone()))
            .unwrap_or_else(|| pid.clone());
        let mgr = Arc::clone(self);
        let spec = if let Some(local) = source.strip_prefix("local:") {
            local.to_string()
        } else if let Some(url) = source.strip_prefix("url:") {
            url.to_string()
        } else {
            pid.clone()
        };
        let req = PluginInstallRequest {
            spec: spec.clone(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        };
        self.tasks.enqueue(
            PluginTaskKind::Update,
            pid,
            spec.clone(),
            move |ctx| async move { mgr.execute_install_task(ctx, req, &spec).await },
        )
    }

    pub fn enqueue_uninstall(
        self: &Arc<Self>,
        plugin_id: &str,
    ) -> Result<PluginTaskSnapshot, String> {
        let pid = plugin_id.trim().to_string();
        let is_installed = self
            .packages
            .read()
            .ok()
            .is_some_and(|g| g.contains_key(&pid));
        if !is_installed {
            if self
                .native_factories
                .read()
                .ok()
                .is_some_and(|g| g.contains_key(&pid))
            {
                return Err(format!(
                    "plugin '{pid}' is statically packaged in the binary; disable it via toggle instead of deleting disk files"
                ));
            }
            return Err(format!("plugin '{pid}' is not installed"));
        }
        let mgr = Arc::clone(self);
        let pid_clone = pid.clone();
        self.tasks.enqueue(
            PluginTaskKind::Uninstall,
            pid.clone(),
            pid,
            move |ctx| async move { mgr.execute_uninstall_task(ctx, &pid_clone).await },
        )
    }

    pub(crate) async fn validate_package_js_syntax(
        &self,
        package_dir: &Path,
        manifest: &PluginManifestV2,
    ) -> Result<(), String> {
        if manifest.runtime.kind != PluginRuntimeKind::WasmJs {
            return Ok(());
        }
        let entry = manifest
            .runtime
            .entry
            .as_deref()
            .ok_or_else(|| format!("wasm_js plugin '{}' missing runtime.entry", manifest.id))?;
        let entry_path = package_dir.join(entry);
        let source = std::fs::read_to_string(&entry_path)
            .map_err(|e| format!("read plugin entry '{}': {e}", entry_path.display()))?;
        let ptc = Arc::clone(&self.ptc);
        tokio::task::spawn_blocking(move || ptc.validate_js_syntax(&source))
            .await
            .map_err(|e| format!("JS syntax validation task failed: {e}"))?
            .map_err(|e| e.to_string())
    }

    async fn execute_install_task(
        &self,
        ctx: TaskContext,
        req: PluginInstallRequest,
        spec: &str,
    ) -> Result<TaskCompletion, String> {
        ctx.report(
            10,
            "staging",
            Some(format!("Staging package from '{spec}'")),
        );
        ctx.check_cancelled()?;

        let staging_dir = self
            .profile_dir
            .join("staging")
            .join(format!("stage-{}", uuid::Uuid::new_v4().simple()));
        let _ = std::fs::remove_dir_all(&staging_dir);
        let mut staging_guard = TempDirCleanup::new(staging_dir.clone());

        let source_label = if let Some(local_src) = resolve_local_source(spec)? {
            match local_src {
                LocalPluginSource::Directory(local_path) => {
                    copy_dir_safe(&local_path, &staging_dir)?;
                    format!("local:{}", local_path.display())
                }
                LocalPluginSource::Archive(archive_path) => {
                    ctx.report(
                        18,
                        "extracting",
                        Some(format!(
                            "Extracting local plugin archive '{}'",
                            archive_path.display()
                        )),
                    );
                    ctx.check_cancelled()?;
                    let path_for_read = archive_path.clone();
                    let extract_target = staging_dir.clone();
                    tokio::task::spawn_blocking(move || {
                        let archive_bytes = read_local_archive_bounded(&path_for_read)?;
                        extract_archive_safe(&archive_bytes, &extract_target)
                    })
                    .await
                    .map_err(|e| format!("local archive extraction task failed: {e}"))??;
                    format!("local:{}", archive_path.display())
                }
            }
        } else if let Some(curated) = find_curated_plugin(spec) {
            materialize_curated_plugin(&curated, &staging_dir)?;
            "market:agistack-official".to_string()
        } else if let Some(remote) = self.market.resolve_remote_download(spec).await? {
            ctx.report(
                18,
                "downloading",
                Some(format!("Downloading remote archive '{}'", remote.url)),
            );
            ctx.check_cancelled()?;
            let archive_bytes =
                download_remote_archive(&remote.url, remote.expected_sha256.as_deref()).await?;
            ctx.report(
                24,
                "extracting",
                Some("Extracting verified plugin archive".into()),
            );
            let extract_target = staging_dir.clone();
            tokio::task::spawn_blocking(move || {
                extract_archive_safe(&archive_bytes, &extract_target)
            })
            .await
            .map_err(|e| format!("archive extraction task failed: {e}"))??;
            remote.source_label
        } else {
            return Err(format!(
                "unable to resolve plugin spec '{spec}': pass an official catalog ID, market package, remote archive URL, or local directory/archive path"
            ));
        };

        let result = self
            .finalize_staged_install(&ctx, &staging_dir, &source_label, &req)
            .await;
        staging_guard.cleanup_now();
        result
    }

    async fn finalize_staged_install(
        &self,
        ctx: &TaskContext,
        staging_dir: &Path,
        source_label: &str,
        req: &PluginInstallRequest,
    ) -> Result<TaskCompletion, String> {
        ctx.check_cancelled()?;
        ctx.report(
            30,
            "validating",
            Some("Validating Schema v2 manifest & declared package entries".into()),
        );

        let manifest = load_package_manifest(staging_dir)?;
        if !is_valid_plugin_id(&manifest.id) {
            return Err(format!("invalid plugin id '{}'", manifest.id));
        }
        verify_package_entries(staging_dir, &manifest)?;
        self.validate_package_js_syntax(staging_dir, &manifest)
            .await?;

        ctx.report(
            45,
            "compatibility",
            Some("Evaluating SemVer & platform compatibility".into()),
        );
        let mut compat = self.evaluate_manifest_compat(&manifest);
        if compat.state == CompatibilityState::Incompatible {
            if req.allow_incompatible && req.accept_risk {
                self.set_exemption(
                    &manifest.id,
                    &manifest.version,
                    true,
                    req.risk_reason
                        .as_deref()
                        .unwrap_or("explicitly allowed during install"),
                )?;
                compat = self.evaluate_manifest_compat(&manifest);
            } else {
                return Err(format!(
                    "plugin '{}' v{} is incompatible: {}. Pass allow_incompatible=true and accept_risk=true to grant an exemption.",
                    manifest.id,
                    manifest.version,
                    compat.reason.as_deref().unwrap_or("engine constraint mismatch")
                ));
            }
        }
        ctx.check_cancelled()?;

        let sha256 = compute_dir_sha256(staging_dir)?;
        let target_dir = self.installed_dir.join(&manifest.id);
        let backup_dir = self.profile_dir.join("staging").join(format!(
            "backup-{}-{}",
            manifest.id,
            uuid::Uuid::new_v4().simple()
        ));
        let mut backup_guard = TempDirCleanup::new(backup_dir.clone());

        let had_previous = target_dir.exists();
        let prev_fiber_state = self
            .kernel
            .context()
            .fiber_info(&manifest.id)
            .map(|f| f.state);
        let was_active = prev_fiber_state == Some(agistack_runtime::FiberState::Active);
        let mut cascaded_unloaded = Vec::new();
        if had_previous {
            ctx.report(
                55,
                "backup",
                Some("Snapshotting existing package for atomic rollback".into()),
            );
            copy_dir_safe(&target_dir, &backup_dir)?;
            if was_active {
                if let Ok(unloaded) = self.kernel.unload_plugin(&manifest.id, true).await {
                    cascaded_unloaded = unloaded;
                }
            }
            std::fs::remove_dir_all(&target_dir)
                .map_err(|e| format!("clear previous package dir: {e}"))?;
        } else if was_active {
            // Installing a disk package replacing a packaged native_module of the same ID!
            if let Ok(unloaded) = self.kernel.unload_plugin(&manifest.id, true).await {
                cascaded_unloaded = unloaded;
            }
        }

        ctx.report(
            70,
            "committing",
            Some(format!(
                "Committing '{}' v{}",
                manifest.id, manifest.version
            )),
        );
        if let Err(err) = copy_dir_safe(staging_dir, &target_dir) {
            rollback_package_dir(&target_dir, &backup_dir, had_previous);
            self.restore_after_install_rollback(InstallRollbackCtx {
                plugin_id: &manifest.id,
                target_dir: &target_dir,
                source_label,
                had_previous,
                was_active,
                prev_fiber_state,
                cascaded_unloaded: &cascaded_unloaded,
            })
            .await;
            backup_guard.cleanup_now();
            return Err(err);
        }

        let readme = read_package_readme(&target_dir);
        let pkg_state = InstalledPackageState {
            dir: target_dir.clone(),
            manifest: manifest.clone(),
            source: source_label.to_string(),
            readme,
        };

        ctx.report(
            85,
            "mounting",
            Some(format!(
                "Hot-mounting zero-privilege plugin '{}'",
                manifest.id
            )),
        );
        if let Err(mount_err) = self.mount_installed_package(&pkg_state).await {
            rollback_package_dir(&target_dir, &backup_dir, had_previous);
            self.restore_after_install_rollback(InstallRollbackCtx {
                plugin_id: &manifest.id,
                target_dir: &target_dir,
                source_label,
                had_previous,
                was_active,
                prev_fiber_state,
                cascaded_unloaded: &cascaded_unloaded,
            })
            .await;
            backup_guard.cleanup_now();
            return Err(format!("mount failed (rolled back cleanly): {mount_err}"));
        }

        backup_guard.cleanup_now();

        if let Ok(mut guard) = self.packages.write() {
            guard.insert(manifest.id.clone(), pkg_state);
        }
        for dep_id in cascaded_unloaded.into_iter().rev() {
            if dep_id == manifest.id {
                continue;
            }
            if let Err(err) = self.activate_known_plugin(&dep_id).await {
                tracing::warn!(
                    plugin = %dep_id,
                    parent = %manifest.id,
                    error = %err,
                    "failed to re-activate cascaded dependent after package install"
                );
            }
        }
        if let Ok(mut ledger) = self.ledger.write() {
            let now = Utc::now().timestamp_millis();
            let installed_at_ms = ledger
                .packages
                .get(&manifest.id)
                .map(|r| r.installed_at_ms)
                .unwrap_or(now);
            ledger.packages.insert(
                manifest.id.clone(),
                InstalledVersionRecord {
                    plugin_id: manifest.id.clone(),
                    version: manifest.version.clone(),
                    source: source_label.to_string(),
                    installed_at_ms,
                    updated_at_ms: now,
                    sha256,
                },
            );
            let _ = ledger.save(&self.ledger_path);
        }
        if let Ok(mut patch) = self.patch.write() {
            patch.set_enabled(&manifest.id, true, true);
            let _ = patch.save(&self.patch_path);
        }

        let needs_restart = manifest.assets.patch_file.is_some();
        if needs_restart {
            self.record_pending_restart(
                &manifest.id,
                "package declares a startup profile patch file",
            );
        }

        self.logs.record(
            "info",
            "install",
            Some(&manifest.id),
            Some(ctx.task_id()),
            format!(
                "Installed & hot-mounted '{}' v{}",
                manifest.id, manifest.version
            ),
            json!({
                "version": manifest.version,
                "kind": manifest.runtime.kind,
                "compatibility": compat.state,
                "routes": manifest.routes.len(),
                "views": manifest.ui.views.len(),
            }),
        );

        Ok(TaskCompletion {
            summary_line: Some(format!("Installed '{}' v{}", manifest.id, manifest.version)),
            needs_restart,
            needs_reload: !manifest.ui.views.is_empty() || !manifest.ui.slots.is_empty(),
        })
    }
}

struct InstallRollbackCtx<'a> {
    plugin_id: &'a str,
    target_dir: &'a Path,
    source_label: &'a str,
    had_previous: bool,
    was_active: bool,
    prev_fiber_state: Option<agistack_runtime::FiberState>,
    cascaded_unloaded: &'a [String],
}

impl PluginManager {
    async fn restore_after_install_rollback(&self, rb: InstallRollbackCtx<'_>) {
        if !rb.was_active {
            // Previously disabled/unmounted plugin must NOT be activated on rollback;
            // revoke tentative grants and reset any transient Failed state back to Disposed.
            self.kernel.permissions().revoke_plugin_grants(rb.plugin_id);
            if rb.prev_fiber_state != Some(agistack_runtime::FiberState::Failed) {
                self.kernel
                    .context()
                    .plugin_registry()
                    .mark_disposed_if_failed(rb.plugin_id);
            }
            return;
        }
        if rb.had_previous {
            if let Ok(prev_manifest) = load_package_manifest(rb.target_dir) {
                let prev_state = InstalledPackageState {
                    dir: rb.target_dir.to_path_buf(),
                    manifest: prev_manifest,
                    source: rb.source_label.to_string(),
                    readme: read_package_readme(rb.target_dir),
                };
                let _ = self.mount_installed_package(&prev_state).await;
            }
        } else {
            let has_native = self
                .native_factories
                .read()
                .ok()
                .is_some_and(|g| g.contains_key(rb.plugin_id));
            if has_native {
                let _ = self.activate_native_plugin(rb.plugin_id).await;
            }
        }
        for dep_id in rb.cascaded_unloaded.iter().rev() {
            if dep_id == rb.plugin_id {
                continue;
            }
            if let Err(err) = self.activate_known_plugin(dep_id).await {
                tracing::warn!(
                    plugin = %dep_id,
                    parent = %rb.plugin_id,
                    error = %err,
                    "failed to re-activate cascaded dependent during install rollback"
                );
            }
        }
    }

    async fn execute_uninstall_task(
        &self,
        ctx: TaskContext,
        plugin_id: &str,
    ) -> Result<TaskCompletion, String> {
        ctx.report(
            25,
            "unmounting",
            Some(format!("Unloading plugin '{plugin_id}'")),
        );
        ctx.check_cancelled()?;

        let _serial = self.config_serial.lock().await;
        let manifest_for_purge = self.manifest_for(plugin_id);
        if let Some(manifest) = &manifest_for_purge {
            self.recover_config(manifest).await?;
        }

        if self.kernel.context().plugin_registry().is_active(plugin_id) {
            self.kernel
                .unload_plugin(plugin_id, false)
                .await
                .map_err(|e| e.to_string())?;
        }
        self.kernel.permissions().revoke_plugin_grants(plugin_id);

        if let Some(manifest) = manifest_for_purge {
            self.purge_config_secrets(plugin_id, &manifest).await;
        }

        ctx.report(60, "removing", Some("Removing package directory".into()));
        let target_dir = self.installed_dir.join(plugin_id);
        if target_dir.exists() {
            std::fs::remove_dir_all(&target_dir)
                .map_err(|e| format!("remove '{}': {e}", target_dir.display()))?;
        }

        if let Ok(mut guard) = self.packages.write() {
            guard.remove(plugin_id);
        }
        if let Ok(mut ledger) = self.ledger.write() {
            ledger.packages.remove(plugin_id);
            let _ = ledger.save(&self.ledger_path);
        }
        if let Ok(mut patch) = self.patch.write() {
            patch.remove_plugin(plugin_id);
            let _ = patch.save(&self.patch_path);
        }
        drop(_serial);
        if let Ok(mut pr) = self.pending_restarts.write() {
            pr.retain(|item| item.plugin_id != plugin_id);
        }

        self.logs.record(
            "info",
            "uninstall",
            Some(plugin_id),
            Some(ctx.task_id()),
            format!("Uninstalled plugin '{plugin_id}'"),
            json!({}),
        );

        Ok(TaskCompletion {
            summary_line: Some(format!("Uninstalled '{plugin_id}'")),
            needs_restart: false,
            needs_reload: true,
        })
    }
}

const MAX_LOCAL_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) enum LocalPluginSource {
    Directory(PathBuf),
    Archive(PathBuf),
}

fn is_supported_local_archive_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".tar.gz") || lower.ends_with(".tgz") || lower.ends_with(".zip")
}

pub(crate) fn resolve_local_source(spec: &str) -> Result<Option<LocalPluginSource>, String> {
    let stripped = spec
        .strip_prefix("file://localhost")
        .or_else(|| spec.strip_prefix("file://"))
        .or_else(|| spec.strip_prefix("file:"));
    let candidate = PathBuf::from(stripped.unwrap_or(spec));
    let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
        return Ok(None);
    };
    if meta.file_type().is_symlink() {
        return Err(format!(
            "refusing to install local plugin from symlink '{}'",
            candidate.display()
        ));
    }
    if meta.is_dir() {
        return Ok(Some(LocalPluginSource::Directory(candidate)));
    }
    if meta.is_file() && is_supported_local_archive_name(&candidate) {
        return Ok(Some(LocalPluginSource::Archive(candidate)));
    }
    // Non-archive local files (e.g. file:///etc/passwd) are never opened or read.
    Ok(None)
}

/// TOCTOU-safe, symlink-rejecting, 16 MiB bounded local archive reader.
pub(crate) fn read_local_archive_bounded(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read as _;

    let lmeta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat local archive '{}': {e}", path.display()))?;
    if lmeta.file_type().is_symlink() {
        return Err(format!(
            "refusing to read symlink local archive '{}'",
            path.display()
        ));
    }
    if !lmeta.is_file() {
        return Err(format!(
            "local archive '{}' is not a regular file",
            path.display()
        ));
    }
    if lmeta.len() > MAX_LOCAL_ARCHIVE_BYTES {
        return Err(format!(
            "local archive '{}' exceeds maximum size ({MAX_LOCAL_ARCHIVE_BYTES} bytes)",
            path.display()
        ));
    }

    let file = std::fs::File::open(path)
        .map_err(|e| format!("open local archive '{}': {e}", path.display()))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("fstat local archive '{}': {e}", path.display()))?;
    if !fmeta.is_file() {
        return Err(format!(
            "local archive '{}' is not a regular file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if lmeta.dev() != fmeta.dev() || lmeta.ino() != fmeta.ino() {
            return Err(format!(
                "local archive '{}' changed concurrently during open",
                path.display()
            ));
        }
    }
    if fmeta.len() > MAX_LOCAL_ARCHIVE_BYTES {
        return Err(format!(
            "local archive '{}' exceeds maximum size ({MAX_LOCAL_ARCHIVE_BYTES} bytes)",
            path.display()
        ));
    }

    let mut bytes = Vec::with_capacity(fmeta.len().min(MAX_LOCAL_ARCHIVE_BYTES) as usize);
    file.take(MAX_LOCAL_ARCHIVE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read local archive '{}': {e}", path.display()))?;
    if bytes.len() as u64 > MAX_LOCAL_ARCHIVE_BYTES {
        return Err(format!(
            "local archive '{}' exceeded maximum size ({MAX_LOCAL_ARCHIVE_BYTES} bytes)",
            path.display()
        ));
    }
    Ok(bytes)
}

fn guess_plugin_id_from_spec(spec: &str) -> String {
    if let Ok(Some(src)) = resolve_local_source(spec) {
        match src {
            LocalPluginSource::Directory(p) => {
                if let Ok(m) = load_package_manifest(&p) {
                    return m.id;
                }
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    return name.to_string();
                }
            }
            LocalPluginSource::Archive(p) => {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    let lower = name.to_ascii_lowercase();
                    let stripped = if lower.ends_with(".tar.gz") {
                        &name[..name.len() - 7]
                    } else if lower.ends_with(".tgz") || lower.ends_with(".zip") {
                        &name[..name.len() - 4]
                    } else {
                        name
                    };
                    if !stripped.is_empty() {
                        return stripped.to_string();
                    }
                }
            }
        }
    }
    spec.to_string()
}

fn rollback_package_dir(target_dir: &Path, backup_dir: &Path, had_previous: bool) {
    let _ = std::fs::remove_dir_all(target_dir);
    if had_previous && backup_dir.exists() {
        let _ = copy_dir_safe(backup_dir, target_dir);
    }
}

/// RAII cleanup guard ensuring temporary staging, backup, and inspect directories
/// are always removed on early `?` returns, cancellations, or unwinds.
pub(crate) struct TempDirCleanup(Option<PathBuf>);

impl TempDirCleanup {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    pub(crate) fn cleanup_now(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        self.cleanup_now();
    }
}
