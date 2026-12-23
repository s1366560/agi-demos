//! Uninstall execution, local plugin source resolution, and RAII staging cleanup.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::agipkg;
use crate::manager::PluginManager;
use crate::manifest::load_package_manifest;
use crate::task_queue::{TaskCompletion, TaskContext};

impl PluginManager {
    pub(super) async fn execute_uninstall_task(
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

        let serial = self.lock_profile().await?;
        let mut tx = self.begin_patch(None)?;
        if self.has_instances(plugin_id) {
            return Err("plugin_manager/row_conflict".into());
        }
        tx.next.remove_plugin(plugin_id);
        let manifest = self
            .packages
            .read()
            .ok()
            .and_then(|packages| packages.get(plugin_id).map(|pkg| pkg.manifest.clone()))
            .ok_or_else(|| format!("plugin '{plugin_id}' is not installed"))?;
        let durable = self
            .kernel
            .retains_policy(&manifest)
            .map_err(|e| e.to_string())?;
        let _admission = durable
            .then(|| self.kernel.freeze_policy_runs(plugin_id))
            .transpose()
            .map_err(|_| "plugin_manager/parallel_slots_busy: policy run in progress")?;
        let mut retiring = Vec::new();
        if agistack_runtime::session_module(&manifest) || durable {
            let release = self
                .release_view(plugin_id)
                .ok_or("missing session release")?;
            for digest in std::iter::once(release.artifact).chain(release.previous_artifact) {
                let in_use = if durable {
                    self.kernel
                        .policy_in_use(&manifest, &digest)
                        .await
                        .map_err(|e| e.to_string())?
                } else {
                    self.kernel
                        .session_artifacts()
                        .map_err(|e| e.to_string())?
                        .in_use(plugin_id, &digest)
                        .await
                        .map_err(|e| e.to_string())?
                };
                retiring.push(digest);
                if in_use {
                    return Err(
                        "plugin_manager/parallel_slots_busy: session has unfinished work".into(),
                    );
                }
            }
        }
        self.recover_config(&manifest).await?;

        let was_active = self.runtime().plugin_registry().is_active(plugin_id);
        let had_desktop = super::manifest_declares_desktop_capabilities(&manifest)
            || self
                .kernel
                .permissions()
                .plugin_grants(plugin_id)
                .iter()
                .any(|cap| super::is_desktop_capability(cap));
        let change = self.stage_lifecycle(std::iter::once(plugin_id))?;
        let mut next = self
            .ledger
            .read()
            .map_err(|_| "package ledger unavailable")?
            .clone();
        next.packages.remove(plugin_id);
        next.parallel.remove(plugin_id);
        let publication = change
            .view()
            .run(async {
                if self.runtime().plugin_registry().is_active(plugin_id) {
                    self.kernel
                        .unload_plugin(plugin_id, false)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                ctx.report(60, "removing", Some("Removing package directory".into()));
                let target_dir = self.installed_dir.join(plugin_id);
                let backup = self
                    .profile_dir
                    .join(format!("uninstall-{}", uuid::Uuid::new_v4()));
                let staged = target_dir.exists();
                if staged {
                    if let Err(error) = std::fs::rename(&target_dir, &backup) {
                        change.rollback().await;
                        return Err(format!("stage uninstall: {error}"));
                    }
                }
                let fence = if durable {
                    self.prepare_policy_change(&manifest, &retiring, None, &tx, &next)
                        .await
                } else {
                    Ok(true)
                };
                let mut leases = None;
                let commit = (|| {
                    if !fence? {
                        return Err(
                            "plugin_manager/parallel_slots_busy: policy run in progress".into()
                        );
                    }
                    leases = self.stage_ui_revocation([plugin_id])?;
                    let mut publication = self.lock_install_publication()?;
                    publication.publish(tx, next)?;
                    publication.packages.remove(plugin_id);
                    Ok::<_, String>(())
                })();
                if let Err(error) = commit {
                    if staged {
                        std::fs::rename(&backup, &target_dir)
                            .map_err(|_| crate::config::commit::RECOVERY_PENDING)?;
                    }
                    change.rollback().await;
                    self.restore_ui_revocation(leases, &error)?;
                    return Err(error);
                }
                let _backup = TempDirCleanup::new(backup);
                if manifest.runtime.parallel && !self.kernel.has_retired_executions(plugin_id) {
                    self.collect_unselected(plugin_id, None);
                }
                self.kernel.permissions().revoke_plugin_grants(plugin_id);
                self.purge_config_secrets(plugin_id, &manifest).await;
                if let Ok(storage) = self.kernel.storage_port() {
                    let _ = storage.purge_plugin(plugin_id).await;
                }
                if let Some(secrets) = self.kernel.secret_port() {
                    let _ = secrets.purge_plugin(plugin_id).await;
                }

                self.artifact_cache.invalidate_plugin(plugin_id);
                self.artifact_cache.invalidate_dir(&target_dir);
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

                Ok::<_, String>((
                    change.commit(),
                    TaskCompletion {
                        summary_line: Some(format!("Uninstalled '{plugin_id}'")),
                        needs_restart: false,
                        needs_reload: true,
                    },
                ))
            })
            .await;
        let recovery = self.recover_policy_change().await;
        let (notify, result) = publication?;
        self.kernel.events().revoke_executions(plugin_id);
        if was_active && had_desktop {
            self.revoke_desktop_leases_if_applicable(&[plugin_id.to_string()])
                .await;
        }
        drop(serial);
        notify.await;
        recovery?;
        Ok(result)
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
    lower.ends_with(".agipkg")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".zip")
}

pub(crate) fn resolve_local_source(spec: &str) -> Result<Option<LocalPluginSource>, String> {
    let stripped = spec
        .strip_prefix("file://localhost")
        .or_else(|| spec.strip_prefix("file://"))
        .or_else(|| spec.strip_prefix("file:"));
    let candidate = PathBuf::from(stripped.unwrap_or(spec));
    // An explicit file URI must never fall through to market lookup.
    let unresolved = || {
        if stripped.is_some() {
            Err("unable to resolve plugin spec: expected a local directory or archive".into())
        } else {
            Ok(None)
        }
    };
    let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
        return unresolved();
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
    unresolved()
}

/// Reject symlinks, limit legacy archives to 16 MiB and portable packages to 64 MiB.
pub(crate) fn read_local_archive_bounded(path: &Path) -> Result<Vec<u8>, String> {
    if agipkg::is_package(&path.to_string_lossy()) {
        agipkg::read_archive(path)
    } else {
        agipkg::read_file(path, MAX_LOCAL_ARCHIVE_BYTES)
    }
}

pub(super) fn guess_plugin_id_from_spec(spec: &str) -> String {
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
                    let stripped = if lower.ends_with(".tar.gz") || lower.ends_with(".agipkg") {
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

#[cfg(test)]
mod tests {
    use super::resolve_local_source;

    #[test]
    fn unresolved_file_specs_never_fall_back_to_market_lookup() {
        let root = tempfile::tempdir().unwrap();
        let text = root.path().join("readme.txt");
        std::fs::write(&text, "not a package").unwrap();
        for spec in [
            format!("file://{}", text.display()),
            format!("file:{}", root.path().join("missing.agipkg").display()),
        ] {
            assert!(matches!(
                resolve_local_source(&spec),
                Err(message) if message.contains("unable to resolve plugin spec")
            ));
        }
        for spec in ["acme.sample", "https://example.org/sample.agipkg"] {
            assert!(resolve_local_source(spec).unwrap().is_none());
        }
    }
}
