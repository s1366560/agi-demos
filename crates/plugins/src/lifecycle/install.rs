//! Serialized FIFO install, update, uninstall, staging, and atomic rollback
//! routines for [`PluginManager`].

use std::path::Path;
use std::sync::Arc;

use agistack_runtime::{is_valid_plugin_id, PluginManifestV2, PluginRuntimeKind};
use chrono::Utc;
use serde_json::json;

use super::uninstall::guess_plugin_id_from_spec;
pub(crate) use super::uninstall::{
    read_local_archive_bounded, resolve_local_source, LocalPluginSource, TempDirCleanup,
};
use crate::agipkg;
use crate::builtin_catalog::{find_curated_plugin, materialize_curated_plugin};
use crate::diagnostics::{compute_dir_sha256, copy_dir_safe};
use crate::fiber_bridge::{InstalledPackageState, PluginInstallRequest, PluginUpdateRequest};
use crate::log_store::InstalledVersionRecord;
use crate::manager::PluginManager;
use crate::manifest::{verify_package_entries, CompatibilityState, SemVer};
use crate::market::{read_package_readme, LOCAL_INDEX_ID, LOCAL_SPEC_PREFIX};
use crate::market_download::download_remote_archive;
use crate::task_queue::{PluginTaskKind, PluginTaskSnapshot, TaskCompletion, TaskContext};

#[derive(Default)]
struct UpdateExecutionOptions {
    only_missing: bool,
    pinned_remote: Option<crate::ResolvedRemotePackage>,
    preferred_index_id: Option<String>,
    allow_downgrade: bool,
    force: bool,
}

struct StagedInstallMeta<'a> {
    source_label: &'a str,
    req: &'a PluginInstallRequest,
    download: Option<&'a crate::ResolvedRemotePackage>,
    binding: agipkg::InstallBinding<'a>,
    options: &'a UpdateExecutionOptions,
}

impl PluginManager {
    pub fn enqueue_install(
        self: &Arc<Self>,
        req: PluginInstallRequest,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_install_at_digest(req, None)
    }

    pub fn enqueue_install_at_digest(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        expected_sha256: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_install_with_options(req, expected_sha256, UpdateExecutionOptions::default())
    }

    pub(crate) fn enqueue_missing_at_digest(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        expected_sha256: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_install_with_options(
            req,
            expected_sha256,
            UpdateExecutionOptions {
                only_missing: true,
                ..Default::default()
            },
        )
    }

    pub(crate) fn enqueue_default_remote(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        remote: crate::ResolvedRemotePackage,
        expected_sha256: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_install_with_options(
            req,
            expected_sha256,
            UpdateExecutionOptions {
                only_missing: true,
                pinned_remote: Some(remote),
                ..Default::default()
            },
        )
    }

    fn enqueue_install_with_options(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        expected_sha256: Option<String>,
        options: UpdateExecutionOptions,
    ) -> Result<PluginTaskSnapshot, String> {
        if options.only_missing && self.external_plugins_disabled() {
            return Err("external plugins disabled".into());
        }
        let spec = req.spec.trim().to_string();
        if spec.is_empty() {
            return Err("install spec must not be empty".into());
        }
        let local_id = if spec.starts_with(LOCAL_SPEC_PREFIX) {
            let (id, _) = self
                .market()
                .local_selection(&spec, expected_sha256.as_deref())?;
            Some(id.to_owned())
        } else {
            None
        };
        let target_label = local_id
            .clone()
            .unwrap_or_else(|| guess_plugin_id_from_spec(&spec));
        let mgr = Arc::clone(self);
        let spec_for_task = spec.clone();

        self.tasks.enqueue(
            PluginTaskKind::Install,
            target_label,
            spec,
            move |ctx| async move {
                mgr.execute_install_task(
                    ctx,
                    req,
                    &spec_for_task,
                    agipkg::InstallBinding {
                        expected_sha256: expected_sha256.as_deref(),
                        // Enforce identity and downgrade checks even if a local
                        // install races another task for the same plugin.
                        update_id: local_id.as_deref(),
                    },
                    options,
                )
                .await
            },
        )
    }

    pub fn enqueue_update(self: &Arc<Self>, plugin_id: &str) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_update_with_request(plugin_id, PluginUpdateRequest::default())
    }

    pub fn enqueue_update_with_request(
        self: &Arc<Self>,
        plugin_id: &str,
        update_req: PluginUpdateRequest,
    ) -> Result<PluginTaskSnapshot, String> {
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
        let preferred_index_id = source.strip_prefix("market:").map(str::to_owned);
        let target_ver = update_req
            .target_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let spec = if let Some(local) = update_req.local_spec {
            let (id, version) = self
                .market()
                .local_selection(&local, update_req.expected_sha256.as_deref())?;
            if id != pid || target_ver.is_some_and(|v| v != version) {
                return Err("local market update target does not match selected release".into());
            }
            local
        } else if preferred_index_id.as_deref() == Some(LOCAL_INDEX_ID) {
            return Err("select and inspect a release in the local market before updating".into());
        } else if let Some(ver) = target_ver {
            format!("{pid}@{ver}")
        } else if let Some(local) = source.strip_prefix("local:") {
            local.to_string()
        } else if let Some(url) = source.strip_prefix("url:") {
            url.to_string()
        } else {
            pid.clone()
        };
        let mgr = Arc::clone(self);
        let expected_sha256 = update_req.expected_sha256.clone();
        let req = PluginInstallRequest {
            spec: spec.clone(),
            allow_incompatible: update_req.allow_incompatible,
            accept_risk: update_req.accept_risk,
            risk_reason: update_req.risk_reason,
        };
        let options = UpdateExecutionOptions {
            preferred_index_id,
            allow_downgrade: update_req.allow_downgrade,
            force: update_req.force,
            ..Default::default()
        };
        self.tasks.enqueue(
            PluginTaskKind::Update,
            pid.clone(),
            spec.clone(),
            move |ctx| async move {
                mgr.execute_install_task(
                    ctx,
                    req,
                    &spec,
                    agipkg::InstallBinding {
                        expected_sha256: expected_sha256.as_deref(),
                        update_id: Some(&pid),
                    },
                    options,
                )
                .await
            },
        )
    }

    /// Queue updates for all (or a selected subset of) installed plugins that have
    /// newer versions available in enabled market indexes.
    pub async fn enqueue_batch_update(
        self: &Arc<Self>,
        plugin_ids: Option<Vec<String>>,
    ) -> Result<Vec<PluginTaskSnapshot>, String> {
        let candidates = self.check_updates(false).await;
        let filter: Option<std::collections::BTreeSet<String>> =
            plugin_ids.map(|ids| ids.into_iter().map(|s| s.trim().to_owned()).collect());
        let mut tasks = Vec::new();
        for cand in candidates {
            if let Some(allowed) = &filter {
                if !allowed.contains(&cand.plugin_id) {
                    continue;
                }
            }
            let task = self.enqueue_update_with_request(
                &cand.plugin_id,
                PluginUpdateRequest {
                    target_version: Some(cand.latest_version),
                    ..PluginUpdateRequest::default()
                },
            )?;
            tasks.push(task);
        }
        Ok(tasks)
    }

    pub fn enqueue_uninstall(
        self: &Arc<Self>,
        plugin_id: &str,
    ) -> Result<PluginTaskSnapshot, String> {
        let pid = plugin_id.trim().to_string();
        if self.has_instances(&pid) {
            return Err("plugin_manager/row_conflict".into());
        }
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

    pub(crate) async fn validate_package_runtime(
        &self,
        package_dir: &Path,
        manifest: &PluginManifestV2,
    ) -> Result<(), String> {
        if manifest.runtime.kind == PluginRuntimeKind::WasmModule {
            return self.compile_guest(package_dir, manifest).await.map(drop);
        }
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
        let cache = self.profile_dir.join("cache/quickjs");
        tokio::task::spawn_blocking(move || {
            ptc.validate_js_syntax(&source)?;
            crate::wasm_host::prepare_plugin(
                ptc.as_ref(),
                &source,
                &agistack_runtime::JsExecQuota::default(),
                Some(&cache),
            )
            .map(|_| ())
        })
        .await
        .map_err(|e| format!("JS syntax validation task failed: {e}"))?
        .map_err(|e| e.to_string())
    }

    async fn execute_install_task(
        &self,
        ctx: TaskContext,
        req: PluginInstallRequest,
        spec: &str,
        binding: agipkg::InstallBinding<'_>,
        options: UpdateExecutionOptions,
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

        let mut download = None;
        let local_market = spec.starts_with(LOCAL_SPEC_PREFIX);
        let local_src = if options.pinned_remote.is_some() || local_market {
            None
        } else {
            resolve_local_source(spec)?
        };
        let source_label = if local_market {
            ctx.report(
                18,
                "extracting",
                Some("Verifying local market archive".into()),
            );
            self.stage_local_market(spec, &staging_dir).await?;
            format!("market:{LOCAL_INDEX_ID}")
        } else if let Some(local_src) = local_src {
            match local_src {
                LocalPluginSource::Directory(local_path) => {
                    agipkg::copy_source(&local_path, &staging_dir)?;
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
                        agipkg::extract(
                            &archive_bytes,
                            &extract_target,
                            agipkg::is_package(&path_for_read.to_string_lossy()),
                        )
                    })
                    .await
                    .map_err(|e| format!("local archive extraction task failed: {e}"))??;
                    format!("local:{}", archive_path.display())
                }
            }
        } else if let Some(remote) = match &options.pinned_remote {
            Some(remote) => Some(remote.clone()),
            None => {
                self.market
                    .resolve_remote_download_preferring_index(
                        spec,
                        options.preferred_index_id.as_deref(),
                    )
                    .await?
            }
        } {
            ctx.report(
                18,
                "downloading",
                Some("Downloading remote plugin archive".into()),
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
            let portable = remote.requires_portable_package();
            tokio::task::spawn_blocking(move || {
                agipkg::extract(&archive_bytes, &extract_target, portable)
            })
            .await
            .map_err(|e| format!("archive extraction task failed: {e}"))??;
            let label = remote.source_label.clone();
            download = Some(remote);
            label
        } else if let Some(curated) = find_curated_plugin(spec) {
            materialize_curated_plugin(&curated, &staging_dir)?;
            "market:agistack-official".to_string()
        } else {
            return Err(format!(
                "unable to resolve plugin spec '{spec}': pass an official catalog ID, market package, remote archive URL, or local directory/archive path"
            ));
        };

        let meta = StagedInstallMeta {
            source_label: &source_label,
            req: &req,
            download: download.as_ref(),
            binding,
            options: &options,
        };
        let result = self.finalize_staged_install(&ctx, &staging_dir, meta).await;
        staging_guard.cleanup_now();
        result
    }

    async fn finalize_staged_install(
        &self,
        ctx: &TaskContext,
        staging_dir: &Path,
        meta: StagedInstallMeta<'_>,
    ) -> Result<TaskCompletion, String> {
        let StagedInstallMeta {
            source_label,
            req,
            download,
            binding,
            options,
        } = meta;
        ctx.check_cancelled()?;
        ctx.report(
            30,
            "validating",
            Some("Validating Schema v2 manifest & declared package entries".into()),
        );

        let curated = download.is_none() && source_label == "market:agistack-official";
        let (manifest, trust) = self.authorize_install(
            staging_dir,
            download,
            curated,
            req.accept_risk,
            binding.update_id,
        )?;
        if trust.risk_accepted && req.allow_incompatible && binding.expected_sha256.is_none() {
            return Err("publisher risk requires a separate package preview".into());
        }
        let package_binding = (self.requires_publisher_trust(&trust, download)
            || binding.expected_sha256.is_some())
        .then(|| trust.binding(staging_dir))
        .transpose()?;
        if binding
            .expected_sha256
            .is_some_and(|expected| package_binding.as_deref() != Some(expected))
        {
            return Err("package or publisher trust changed since inspection".into());
        }
        if !is_valid_plugin_id(&manifest.id) {
            return Err(format!("invalid plugin id '{}'", manifest.id));
        }
        verify_package_entries(staging_dir, &manifest)?;
        self.validate_package_runtime(staging_dir, &manifest)
            .await?;

        ctx.report(
            45,
            "compatibility",
            Some("Evaluating SemVer & platform compatibility".into()),
        );
        let sha256 = compute_dir_sha256(staging_dir)?;
        let mut quiescence =
            super::replacement::Quiescence::acquire(self, &manifest.id, &sha256, ctx).await?;
        let serial = self.lock_profile().await?;
        ctx.check_cancelled()?;
        quiescence.revalidate()?;
        if options.only_missing {
            if self.external_plugins_disabled()
                || !self
                    .patch
                    .read()
                    .map_err(|_| "profile patch unavailable")?
                    .is_enabled(&manifest.id, true)
            {
                return Err(format!("{} is disabled", manifest.id));
            }
            if self.manifest_for(&manifest.id).is_some() {
                return Ok(TaskCompletion {
                    summary_line: Some("already installed".into()),
                    needs_restart: false,
                    needs_reload: false,
                });
            }
            if self
                .installed_dir
                .join(&manifest.id)
                .try_exists()
                .map_err(|e| e.to_string())?
            {
                return Err(format!("{} requires explicit repair", manifest.id));
            }
        }
        self.prevent_downgrade(&manifest.id, &trust)?;

        if binding.update_id.is_some() {
            let current_record = self
                .ledger
                .read()
                .ok()
                .and_then(|l| l.packages.get(&manifest.id).cloned());
            if let Some(prev) = current_record {
                // Selecting the same bytes from another source changes which
                // index may supply future updates.
                if !options.force
                    && prev.source == source_label
                    && prev.version == manifest.version
                    && prev.sha256 == sha256
                {
                    drop(serial);
                    return Ok(TaskCompletion {
                        summary_line: Some(format!(
                            "'{}' v{} is already up to date",
                            manifest.id, manifest.version
                        )),
                        needs_restart: false,
                        needs_reload: false,
                    });
                }
                if !options.allow_downgrade {
                    if let (Ok(target_sv), Ok(cur_sv)) = (
                        SemVer::parse(&manifest.version),
                        SemVer::parse(&prev.version),
                    ) {
                        if target_sv < cur_sv {
                            return Err(format!(
                                "version downgrade rejected for '{}': v{} -> v{} (pass allow_downgrade=true to roll back)",
                                manifest.id, prev.version, manifest.version
                            ));
                        }
                    }
                }
            }
        }

        let mut tx = self.begin_patch(None)?;
        if tx
            .next
            .instances()
            .any(|(id, package)| id == manifest.id || package == manifest.id)
        {
            return Err("plugin_manager/row_conflict".into());
        }
        tx.next.set_enabled(&manifest.id, true, true);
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

        let client_assets = crate::ui::ClientAssetIndex::build(staging_dir, &manifest)?;
        let target_dir = self.installed_dir.join(&manifest.id);
        let backup_dir = self.profile_dir.join("staging").join(format!(
            "backup-{}-{}",
            manifest.id,
            uuid::Uuid::new_v4().simple()
        ));
        let had_previous = target_dir.exists();
        let registry = self.runtime().plugin_registry();
        let was_active = registry.is_active(&manifest.id);
        let affected = registry.teardown_order(&manifest.id);
        let mut change = self.stage_lifecycle(affected.iter().map(String::as_str))?;
        let (notify, result) = change
            .view()
            .run(async {
                let unloaded = if was_active {
                    self.kernel
                        .unload_plugin(&manifest.id, true)
                        .await
                        .map_err(|e| e.to_string())?
                } else {
                    Vec::new()
                };

                // Keep the complete previous package until the new instance, its
                // dependents and the profile patch are committed. On a failed restore
                // the backup must remain on disk for recovery.
                quiescence.start_swap();
                if had_previous {
                    ctx.report(
                        55,
                        "backup",
                        Some("Staging previous package for rollback".into()),
                    );
                    if let Err(error) = std::fs::rename(&target_dir, &backup_dir) {
                        change.rollback().await;
                        quiescence.restored();
                        return Err(format!("stage previous package: {error}"));
                    }
                }

                let activation = async {
                    ctx.report(
                        70,
                        "committing",
                        Some(format!(
                            "Committing '{}' v{}",
                            manifest.id, manifest.version
                        )),
                    );
                    copy_dir_safe(staging_dir, &target_dir)?;
                    if compute_dir_sha256(&target_dir)? != sha256 {
                        return Err("staged package changed during installation".into());
                    }
                    let candidate = InstalledPackageState {
                        package_binding,
                        client_assets,
                        dir: target_dir.clone(),
                        manifest: manifest.clone(),
                        source: source_label.to_string(),
                        readme: read_package_readme(&target_dir),
                    };
                    ctx.report(
                        85,
                        "mounting",
                        Some(format!(
                            "Hot-mounting zero-privilege plugin '{}'",
                            manifest.id
                        )),
                    );
                    self.mount_installed_package(&candidate, None).await?;
                    // Only unchanged dependents inherit their previous live settings.
                    // The replacement package always starts with its own validated config.
                    let dependents: Vec<_> = unloaded
                        .iter()
                        .filter(|id| **id != manifest.id)
                        .cloned()
                        .collect();
                    change.remount(&dependents).await?;
                    let mut ledger = self
                        .ledger
                        .write()
                        .map_err(|_| "package ledger unavailable")?;
                    let mut next = ledger.clone();
                    let now = Utc::now().timestamp_millis();
                    let previous_entry = next.packages.get(&manifest.id);
                    let installed_at_ms = previous_entry.map(|r| r.installed_at_ms).unwrap_or(now);
                    let previous_version = previous_entry.and_then(|r| {
                        if r.version != manifest.version {
                            Some(r.version.clone())
                        } else {
                            r.previous_version.clone()
                        }
                    });
                    next.packages.insert(
                        manifest.id.clone(),
                        InstalledVersionRecord {
                            plugin_id: manifest.id.clone(),
                            version: manifest.version.clone(),
                            previous_version,
                            source: source_label.to_owned(),
                            installed_at_ms,
                            updated_at_ms: now,
                            sha256,
                            package_trust: Some(trust),
                        },
                    );
                    if let Err(error) = self.publish_patch_with(tx, || next.save(&self.ledger_path))
                    {
                        if error == crate::config::commit::RECOVERY_PENDING {
                            ledger.save(&self.ledger_path)?;
                        }
                        return Err(error);
                    }
                    *ledger = next;
                    Ok::<_, String>(candidate)
                }
                .await;
                let pkg_state = match activation {
                    Ok(installed) => installed,
                    Err(error) => {
                        if self.runtime().plugin_registry().is_active(&manifest.id) {
                            self.kernel
                                .unload_plugin(&manifest.id, true)
                                .await
                                .map_err(|_| crate::config::commit::RECOVERY_PENDING)?;
                        }
                        if target_dir.exists() {
                            std::fs::remove_dir_all(&target_dir)
                                .map_err(|_| crate::config::commit::RECOVERY_PENDING)?;
                        }
                        if had_previous {
                            std::fs::rename(&backup_dir, &target_dir)
                                .map_err(|_| crate::config::commit::RECOVERY_PENDING)?;
                        }
                        change.rollback().await;
                        if error != crate::config::commit::RECOVERY_PENDING {
                            quiescence.restored();
                        }
                        return Err(format!("mount failed (rolled back cleanly): {error}"));
                    }
                };
                if had_previous {
                    TempDirCleanup::new(backup_dir).cleanup_now();
                }

                if let Ok(mut guard) = self.packages.write() {
                    guard.insert(manifest.id.clone(), pkg_state);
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

                Ok::<_, String>((
                    change.commit(),
                    TaskCompletion {
                        summary_line: Some(format!(
                            "Installed '{}' v{}",
                            manifest.id, manifest.version
                        )),
                        needs_restart,
                        needs_reload: !manifest.ui.views.is_empty()
                            || !manifest.ui.slots.is_empty(),
                    },
                ))
            })
            .await?;
        quiescence.published();
        drop(serial);
        notify.await;
        Ok(result)
    }
}
