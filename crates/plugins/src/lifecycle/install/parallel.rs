//! Parallel installs use the same FIFO, profile transaction and publisher
//! checks as ordinary installs. Only the pointer changes at commit.
use std::{collections::BTreeSet, future::Future};

use agistack_runtime::scoped_api::service::{service_name, stream_service};
use agistack_runtime::{permission_matches, PluginManifestV2};

use super::intent::InstallIntent;
use super::*;
use crate::config::transaction::PatchTransaction;
use crate::lifecycle::ui_contract::same_ui_contract;
use crate::log_store::ParallelRelease;
use crate::market_packs::provides;

pub(super) struct Candidate<'a> {
    pub rollback: bool,
    pub repair: Option<&'a PluginManifestV2>,
    pub manifest: PluginManifestV2,
    pub source: &'a str,
    pub staging_dir: &'a Path,
    pub trust: agipkg::PackageTrust,
    pub sha256: String,
    pub intent: InstallIntent,
    pub approved: &'a [&'a str],
    pub package_binding: Option<String>,
}

const BUSY: &str =
    "plugin_manager/parallel_slots_busy: prepared, waiting for previous tasks or panels to finish";
const STALE: &str = "plugin_manager/revision_conflict";

impl PluginManager {
    pub(super) fn check_release_transition(
        &self,
        manifest: &PluginManifestV2,
        expected: Option<u64>,
    ) -> Result<(), String> {
        let id = &manifest.id;
        let ledger = self
            .ledger
            .read()
            .map_err(|_| "package ledger unavailable")?;
        let release = ledger.parallel.get(id);
        if expected.is_some_and(|revision| release.is_none_or(|r| r.revision != revision)) {
            return Err(STALE.into());
        }
        if release.is_some() && !manifest.runtime.parallel {
            return Err("parallel installation requires an explicitly compatible release".into());
        }
        if release.is_none()
            && ledger
                .packages
                .get(id)
                .is_some_and(|r| self.has_ui_references(id, &r.sha256))
        {
            return Err(
                "plugin_manager/parallel_slots_busy: a panel requires this legacy dependency"
                    .into(),
            );
        }
        Ok(())
    }

    /// Re-open the exact previously signed files, without a network request
    /// or a new market selection. A queued rollback must never cross an install.
    pub fn enqueue_rollback(
        self: &Arc<Self>,
        id: &str,
        expected_revision: u64,
    ) -> Result<PluginTaskSnapshot, String> {
        self.queue_rollback(id, expected_revision, None)
    }

    pub(super) fn rollback_target(
        &self,
        id: &str,
        expected_revision: u64,
    ) -> Result<InstalledVersionRecord, String> {
        if self.external_plugins_disabled() {
            return Err("external plugins disabled".into());
        }
        let ledger = self
            .ledger
            .read()
            .map_err(|_| "package ledger unavailable")?;
        let release = ledger.parallel.get(id).ok_or("no parallel release")?;
        if release.revision != expected_revision {
            return Err(STALE.into());
        }
        release
            .previous
            .clone()
            .ok_or_else(|| "no previous parallel release".into())
    }

    pub(super) fn queue_rollback(
        self: &Arc<Self>,
        id: &str,
        expected_revision: u64,
        approval: Option<approval::Approval>,
    ) -> Result<PluginTaskSnapshot, String> {
        let previous = self.rollback_target(id, expected_revision)?;
        let manager = self.clone();
        let id = id.to_owned();
        self.tasks.enqueue(
            PluginTaskKind::Update,
            id.clone(),
            format!("rollback:{}", previous.sha256),
            move |ctx| async move {
                let pkg = manager.open_artifact(&id, &previous)?;
                let req = PluginInstallRequest {
                    spec: id.clone(),
                    allow_incompatible: false,
                    accept_risk: false,
                    risk_reason: None,
                };
                let options = UpdateExecutionOptions {
                    approval,
                    expected_release: Some(expected_revision),
                    allow_downgrade: true,
                    force: true,
                    ..Default::default()
                };
                manager
                    .finalize_staged_install(
                        &ctx,
                        &pkg.dir,
                        StagedInstallMeta {
                            source_label: &previous.source,
                            req: &req,
                            download: None,
                            binding: agipkg::InstallBinding {
                                update_id: Some(&id),
                                expected_sha256: pkg.package_binding.as_deref(),
                            },
                            options: &options,
                        },
                    )
                    .await
            },
        )
    }

    pub(super) async fn install_parallel(
        &self,
        ctx: &TaskContext,
        tx: PatchTransaction,
        candidate: Candidate<'_>,
    ) -> Result<(impl Future<Output = ()> + Send + 'static, TaskCompletion), String> {
        let Candidate {
            rollback,
            repair,
            manifest,
            source,
            staging_dir,
            trust,
            sha256,
            intent,
            approved,
            package_binding,
        } = candidate;
        let id = &manifest.id;
        if manifest
            .permissions
            .required
            .iter()
            .any(|p| !intent.grants.iter().any(|g| permission_matches(g, p)))
        {
            return Err("parallel release requires additional permissions".into());
        }
        let missing = if intent.enabled {
            self.validate_parallel_candidate(&manifest)?
        } else {
            // A cascading disable can take both ends of an existing edge
            // offline. Defer only unchanged required edges without a live
            // provider. Activation checks the full signed manifest again.
            let mut candidate = manifest.clone();
            if let Some(previous) = self.manifest_for(id).as_ref().or(repair) {
                candidate.dependencies.retain(|dep| {
                    dep.optional
                        || !previous.dependencies.contains(dep)
                        || self.kernel.is_dependency_satisfied(&dep.target)
                        || provides(&manifest, &dep.target)
                });
            }
            self.validate_parallel_candidate(&candidate)?
        };
        let mut next = self
            .ledger
            .read()
            .map_err(|_| "package ledger unavailable")?
            .clone();
        let current = next.packages.get(id);
        let prior = next.parallel.get(id);
        let now = Utc::now().timestamp_millis();
        let record = InstalledVersionRecord {
            plugin_id: id.clone(),
            version: manifest.version.clone(),
            previous_version: current.and_then(|old| {
                if old.version != manifest.version {
                    Some(old.version.clone())
                } else {
                    old.previous_version.clone()
                }
            }),
            source: source.to_owned(),
            installed_at_ms: current.map_or(now, |old| old.installed_at_ms),
            updated_at_ms: now,
            sha256: sha256.clone(),
            package_trust: Some(trust),
        };
        ctx.report(60, "preparing", Some("Verifying immutable release".into()));
        if intent.enabled {
            self.validate_parallel_imports(&manifest)?;
        }
        self.store_artifact(staging_dir, &sha256)?;
        #[cfg(test)]
        crate::config::transaction::parallel_crash::interrupt(&self.profile_dir, "artifact");
        let package = self.open_artifact(id, &record)?;
        if manifest != package.manifest || package.package_binding != package_binding {
            return Err("package or publisher changed during staging".into());
        }
        let same = current.is_some_and(|r| r.sha256 == sha256);
        let previous = prior.and_then(|p| p.previous.as_ref());
        let evicted = previous.filter(|r| !same && r.sha256 != sha256);
        // A retiring request can write its first durable checkpoint just
        // before it exits. Observe the drain before reading persistent pins.
        if evicted.is_some() && self.kernel.has_retired_executions(id) {
            self.collect_unselected(id, Some(&sha256));
            return Err(BUSY.into());
        }
        let session_busy =
            if let Some(r) = evicted.filter(|_| agistack_runtime::session_module(&manifest)) {
                self.kernel
                    .session_artifacts()
                    .map_err(|e| e.to_string())?
                    .in_use(id, &r.sha256)
                    .await
                    .map_err(|e| e.to_string())?
            } else {
                false
            };
        // On the first upgrade a compatible, non-parallel stream can drain
        // from memory. There is no signed rollback slot for this predecessor.
        let legacy_busy = !same
            && prior.is_some()
            && previous.is_none()
            && stream_service(&manifest)
            && self.kernel.has_retired_executions(id);
        let pinned = match evicted {
            Some(old) => self
                .kernel
                .policy_in_use(&manifest, &old.sha256)
                .await
                .map_err(|e| e.to_string())?,
            None => false,
        };
        let panel_busy = evicted.is_some_and(|r| self.has_ui_references(id, &r.sha256));
        if session_busy || pinned || legacy_busy || panel_busy {
            self.collect_unselected(id, Some(&sha256));
            if panel_busy
                && manifest
                    .ui
                    .slots
                    .iter()
                    .any(|s| s.slot == "workspace.rightbar")
            {
                return Err("plugin_manager/parallel_slots_busy: workspace layout".into());
            }
            return Err(BUSY.into());
        }
        let mut release = ParallelRelease {
            revision: tx.next.revision,
            installation: prior
                .map(|p| p.installation.clone())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            previous: if same {
                previous.cloned()
            } else if prior.is_some() {
                current.cloned()
            } else {
                None
            },
            unavailable_optional: missing.clone(),
        };
        let legacy = prior.is_none() && current.is_some();
        if prior.is_some()
            && self.disk_package_for(id).is_some_and(|old| {
                let before = &old.manifest;
                let restoring = rollback && previous.is_some_and(|saved| saved.sha256 == sha256);
                if restoring && restores_panel(before, &manifest) {
                    return false;
                }
                // A page can call the current command endpoint after cutover.
                // Preserve its adapter and declared entry points across both slots.
                agistack_runtime::session_module(before)
                    != agistack_runtime::session_module(&manifest)
                    || (before.runtime.kind == agistack_runtime::PluginRuntimeKind::WasmModule
                        && !stream_service(before)
                        && !agistack_runtime::session_module(before)
                        && (!same_ui_contract(&before.ui, &manifest.ui)
                            || before.routes != manifest.routes
                            || before.runtime.kind != manifest.runtime.kind))
                    || ((stream_service(before) || stream_service(&manifest))
                        && (service_name(before).ok() != service_name(&manifest).ok()
                            || (!same_ui_contract(&before.ui, &manifest.ui)
                                && !settings_transition(before, &manifest, approved, restoring))))
            })
        {
            return Err(
                "cannot change session binding contract or stream interface during replacement"
                    .into(),
            );
        }
        // A prior host can have installed an opt-in build in the old location.
        // Import it only after checking its original record, signer and digest.
        if let Some(old) = current.filter(|_| legacy && !same && repair.is_none()) {
            let path = self.installed_dir.join(id);
            let (old_manifest, _) = self.read_installed(&path)?;
            if old_manifest.runtime.parallel {
                self.store_artifact(&path, &old.sha256)?;
                self.open_artifact(id, old)?;
                release.previous = Some(old.clone());
            }
        }
        // A signed service changing journal authority must not load either
        // guest under the other's permissions. Block new runs before checking
        // pins and keep admission frozen through publication. The remote store
        // rechecks retirement atomically during prepare_policy_change.
        let mut retiring: Vec<_> = evicted.map(|r| r.sha256.clone()).into_iter().collect();
        let mut _admission = None;
        // A skipped guest cannot be a runnable rollback slot. Drain every
        // reference before retiring it with the normal journal transaction.
        if repair.is_some() {
            let old = current.ok_or(STALE)?;
            _admission = Some(self.kernel.freeze_policy_runs(id).map_err(|_| BUSY)?);
            if self.kernel.has_retired_executions(id)
                || self.has_ui_references(id, &old.sha256)
                || self
                    .kernel
                    .policy_in_use(&manifest, &old.sha256)
                    .await
                    .map_err(|e| e.to_string())?
            {
                return Err(BUSY.into());
            }
            retiring.push(old.sha256.clone());
            release.previous = None;
        }
        if let Some(old) = release.previous.as_ref() {
            let retained = self
                .kernel
                .retains_policy(&manifest)
                .map_err(|e| e.to_string())?;
            let check = retained
                || (agistack_runtime::session_module(&manifest) && (!intent.enabled || legacy));
            if check && self.open_session_predecessor(&manifest, old)?.is_none() {
                _admission = Some(self.kernel.freeze_policy_runs(id).map_err(|_| BUSY)?);
                if self
                    .kernel
                    .policy_in_use(&manifest, &old.sha256)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    return Err(BUSY.into());
                }
                retiring.push(old.sha256.clone());
            }
        }
        let drain_legacy = legacy
            && self
                .kernel
                .active_manifest(id)
                .is_some_and(|old| can_drain_legacy(&old, &manifest, approved));
        let retain = release.previous.is_some() || prior.is_some() || drain_legacy;
        next.parallel.insert(id.clone(), release);
        next.packages.insert(id.clone(), record);
        ctx.check_cancelled()?;
        let was_active = self.runtime().plugin_registry().is_active(id);
        let change = self.stage_lifecycle(std::iter::once(id.as_str()))?;
        if retain && was_active && intent.enabled {
            change.preserve_executions(id)?
        }
        let result: Result<(), String> = change
            .view()
            .run(async {
                if was_active
                    && retain
                    && intent.enabled
                    && !self
                        .runtime()
                        .plugin_registry()
                        .direct_dependents(id)
                        .is_empty()
                {
                    change.retire_provider(&manifest)?;
                } else if was_active {
                    self.kernel
                        .unload_plugin(id, false)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                if intent.enabled {
                    self.mount_installed_package(&package, Some(intent.grants), was_active)
                        .await?;
                } else {
                    self.kernel.permissions().revoke_plugin_grants(id);
                }
                ctx.check_cancelled()?;
                self.revalidate_mount(&package)?;
                // The initial lookup is advisory. A remote first checkpoint
                // may have committed while staging this installation.
                if !self
                    .prepare_policy_change(&manifest, &retiring, Some(&sha256), &tx, &next)
                    .await?
                {
                    return Err(BUSY.into());
                }
                Ok(())
            })
            .await;
        // Keep unversioned readers of the release pointer and package table
        // behind the same synchronous publication as execution admission.
        // Cleanup and subscribers run only after all guards are released.
        let mut staged = Some(change);
        let committed = result.and_then(|()| {
            let mut publication = self.lock_install_publication()?;
            ctx.check_cancelled()?;
            publication.publish(tx, next)?;
            publication.packages.insert(id.clone(), package);
            Ok(staged.take().expect("single publication").commit())
        });
        let notify = match committed {
            Ok(notify) => notify,
            Err(error) => {
                if let Some(change) = staged {
                    change.rollback().await;
                }
                return Err(format!("parallel mount failed (rolled back): {error}"));
            }
        };
        self.artifact_cache.invalidate_plugin(id);
        self.collect_unselected(id, None);
        let summary = format!(
            "Installed '{}' v{} ({})",
            id,
            manifest.version,
            if intent.enabled { "active" } else { "disabled" }
        );
        self.logs.record(
            "info",
            "install",
            Some(id),
            Some(ctx.task_id()),
            summary.clone(),
            json!({"version":manifest.version,"artifact":sha256,"unavailable_optional":missing}),
        );
        Ok((
            notify,
            TaskCompletion {
                needs_restart: false,
                needs_reload: false,
                summary_line: Some(summary),
            },
        ))
    }

    pub(crate) fn validate_parallel_candidate(
        &self,
        manifest: &PluginManifestV2,
    ) -> Result<Vec<String>, String> {
        let mut all = self.kernel.active_manifests();
        if let Some(old) = all.iter().find(|p| p.id == manifest.id) {
            validate_consumers(old, manifest, &all)?;
        }
        all.retain(|m| m.id != manifest.id);
        for provided in &manifest.provides {
            if all.iter().any(|other| provides(other, provided)) {
                return Err(format!("conflicting provider for {provided}"));
            }
        }
        all.push(manifest.clone());
        let mut missing = BTreeSet::new();
        check_dependencies(
            manifest,
            &all,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            &mut missing,
        )?;
        Ok(missing.into_iter().collect())
    }
}

// A provider may keep its callers running only when every existing
// required edge still resolves to that provider under the new version.
fn validate_consumers(
    old: &PluginManifestV2,
    next: &PluginManifestV2,
    active: &[PluginManifestV2],
) -> Result<(), String> {
    for consumer in active.iter().filter(|m| m.id != old.id) {
        for dep in consumer
            .dependencies
            .iter()
            .filter(|dep| !dep.optional && provides(old, &dep.target))
        {
            if !provides(next, &dep.target)
                || dep.version_range.as_ref().is_some_and(|range| {
                    !crate::semver_matches_range(&next.version, range).unwrap_or(false)
                })
            {
                return Err(format!(
                    "{} requires compatible provider for {}",
                    consumer.id, dep.target
                ));
            }
        }
    }
    Ok(())
}

fn check_dependencies<'a>(
    m: &'a PluginManifestV2,
    all: &'a [PluginManifestV2],
    visiting: &mut BTreeSet<&'a str>,
    done: &mut BTreeSet<&'a str>,
    missing: &mut BTreeSet<String>,
) -> Result<(), String> {
    if done.contains(m.id.as_str()) {
        return Ok(());
    }
    if !visiting.insert(&m.id) {
        return Err(format!("circular dependency on {}", m.id));
    }
    for dep in &m.dependencies {
        let mut found = all.iter().filter(|p| provides(p, &dep.target));
        let first = found.next();
        if found.next().is_some() {
            return Err(format!("conflicting providers for {}", dep.target));
        }
        let selected = first.filter(|p| {
            dep.version_range
                .as_ref()
                .is_none_or(|v| crate::semver_matches_range(&p.version, v).unwrap_or(false))
        });
        if let Some(provider) = selected {
            check_dependencies(provider, all, visiting, done, missing)?;
        } else if dep.optional {
            missing.insert(dep.target.clone());
        } else {
            return Err(format!(
                "required dependency unavailable or incompatible: {}",
                dep.target
            ));
        }
    }
    visiting.remove(m.id.as_str());
    done.insert(&m.id);
    Ok(())
}

// A parallel service can expose its existing client module in Settings
// after explicit consent. Only rollback to the retained build can remove it.
// All prior entry points stay identical for pages with outstanding leases.
fn settings_transition(
    before: &PluginManifestV2,
    next: &PluginManifestV2,
    approved: &[&str],
    restoring: bool,
) -> bool {
    use agistack_runtime::{PluginRuntimeKind, PluginUiRenderer};
    let (base, extended) = match (&before.ui.settings_view, &next.ui.settings_view) {
        (None, Some(_)) if approved.contains(&"ui:view") => (before, next),
        (Some(_), None) if restoring => (next, before),
        _ => return false,
    };
    if base.id != extended.id
        || !stream_service(base)
        || !stream_service(extended)
        || service_name(base).ok() != service_name(extended).ok()
        || base.runtime.kind != PluginRuntimeKind::WasmModule
        || base.runtime.kind != extended.runtime.kind
        || base.assets.ui_dir.is_none()
        || base.assets.ui_dir != extended.assets.ui_dir
        || !base.ui.views.is_empty()
    {
        return false;
    }
    let mut ui = extended.ui.clone();
    let Some(settings) = ui.settings_view.take() else {
        return false;
    };
    let [slot] = base.ui.slots.as_slice() else {
        return false;
    };
    // Reuse the client module and settings entry checks from UI migration.
    let declared = |m: &PluginManifestV2| {
        session_approval::ui_grants(m).is_some_and(|required| {
            required
                .iter()
                .all(|cap| m.permissions.required.iter().any(|p| p == cap))
        })
    };
    ui.same_entries(&base.ui)
        && slot.renderer == PluginUiRenderer::ClientModule
        && slot.entry.as_deref().is_some_and(|entry| !entry.is_empty())
        && settings.id == slot.id
        && settings.nav_group == "settings"
        && settings.declarative_spec.is_none()
        && declared(base)
        && declared(extended)
}

#[cfg(test)]
#[path = "parallel_settings_tests.rs"]
mod parallel_settings_tests;

// A panel may add a read-only layout helper to an otherwise declarative UI.
// Only a revision-checked rollback to its retained artifact can remove that
// helper. Existing leases keep their signed UI and cannot call another handler.
fn restores_panel(current: &PluginManifestV2, previous: &PluginManifestV2) -> bool {
    use agistack_runtime::PluginRuntimeKind;
    if current.runtime.kind != PluginRuntimeKind::WasmModule
        || previous.runtime.kind != PluginRuntimeKind::Declarative
        || previous.runtime.entry.is_some()
        || previous.ui.slots.is_empty()
        || !previous.routes.is_empty()
        || current.routes.is_empty()
        || current.routes.iter().any(|r| r.method != "GET")
        || !previous
            .permissions
            .required
            .iter()
            .all(|grant| grant.starts_with("ui:"))
        || !previous.permissions.optional.is_empty()
    {
        return false;
    }
    let mut panel = current.clone();
    panel.version.clone_from(&previous.version);
    panel.description.clone_from(&previous.description);
    // A retained Schema 2.1 panel predates the worker options. Removing its
    // read-only helper also removes the execution policy for that helper.
    if panel.runtime.is_process() && previous.supports_portable_runtime() {
        panel.schema_version.clone_from(&previous.schema_version);
        panel.runtime.execution = None;
        panel.runtime.activation = None;
    }
    panel.runtime.kind = PluginRuntimeKind::Declarative;
    panel.runtime.entry = None;
    for route in panel.routes.drain(..) {
        let grant = format!("route:register:{}", route.path);
        panel.permissions.required.retain(|cap| cap != &grant);
    }
    &panel == previous
}

// A validated service can keep its existing consumers and drain old calls
// when the only change to its authority is an explicitly approved extension.
// The retiring generation retains its original grants.
fn can_drain_legacy(old: &PluginManifestV2, next: &PluginManifestV2, approved: &[&str]) -> bool {
    if !stream_service(next)
        || service_name(old).ok() != service_name(next).ok()
        || old.routes != next.routes
        || old.events != next.events
    {
        return false;
    }
    if old.permissions.same_backend_permissions(&next.permissions)
        || agistack_runtime::scoped_api::service::first_ui_transition(old, next)
    {
        return true;
    }
    let mut before = next.permissions.clone();
    before.required.retain(|p| !approved.contains(&p.as_str()));
    !approved.is_empty()
        && !old.runtime.parallel
        && before.same_backend_permissions(&old.permissions)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn draining_a_legacy_provider_requires_an_exact_authorized_extension() {
        let mut old = PluginManifestV2::new(
            "test.notes",
            "Notes",
            "1.0.0",
            agistack_runtime::PluginRuntimeKind::WasmModule,
        );
        old.permissions.required = vec![
            "event:request:host.service.notes".into(),
            "storage:kv:self".into(),
        ];
        let mut new = old.clone();
        new.runtime.parallel = true;
        let added = "event:request:notes.edit";
        new.permissions.required.push(added.into());
        assert!(!can_drain_legacy(&old, &new, &[]));
        assert!(!can_drain_legacy(&old, &new, &["other"]));
        assert!(can_drain_legacy(&old, &new, &[added]));
        new.permissions.required.remove(1);
        assert!(!can_drain_legacy(&old, &new, &[added]));
    }

    #[test]
    fn only_an_unchanged_declarative_panel_can_retire_a_read_only_helper() {
        use agistack_runtime::PluginRuntimeKind;
        let mut panel = PluginManifestV2::new(
            "test.panel",
            "Panel",
            "1.0.0",
            PluginRuntimeKind::Declarative,
        );
        panel.schema_version = "2.1".into();
        panel.runtime.parallel = true;
        panel.permissions.required =
            vec!["ui:client_module".into(), "ui:slot:header.actions".into()];
        panel.ui.slots = serde_json::from_value(json!([{
            "slot":"header.actions", "id":"panel", "title":"Panel", "renderer":"client_module",
            "scope":"root", "entry":"ui/main.mjs", "export_name":"Panel"
        }]))
        .unwrap();
        let mut helper = panel.clone();
        helper.version = "2.0.0".into();
        helper.description = "With automatic sizing".into();
        helper.runtime.kind = PluginRuntimeKind::WasmModule;
        helper.runtime.entry = Some("backend/plugin.wasm".into());
        helper
            .permissions
            .required
            .insert(0, "route:register:/size".into());
        helper.routes = serde_json::from_value(json!([{"method":"GET","path":"/size"}])).unwrap();
        assert!(restores_panel(&helper, &panel));
        assert!(!restores_panel(&panel, &helper));
        helper.schema_version = "2.2".into();
        helper.runtime.execution = Some(agistack_runtime::PluginExecution::Process);
        helper.runtime.activation = Some(agistack_runtime::PluginActivation::OnRequest);
        helper.validate().unwrap();
        assert!(restores_panel(&helper, &panel));
        let mut changed = panel.clone();
        changed.ui.slots.clear();
        assert!(!restores_panel(&helper, &changed));
        let mut changed = helper.clone();
        changed.permissions.required.push("storage:kv:self".into());
        assert!(!restores_panel(&changed, &panel));
        helper.routes[0].method = "POST".into();
        assert!(!restores_panel(&helper, &panel));
    }

    #[test]
    fn replacement_must_still_satisfy_enabled_consumers() {
        let mut provider = PluginManifestV2::new(
            "test.provider",
            "Service",
            "1.0.0",
            agistack_runtime::PluginRuntimeKind::Declarative,
        );
        provider.provides = vec!["capability:tools".into()];
        let mut consumer = PluginManifestV2::new(
            "test.consumer",
            "Client",
            "1.0.0",
            agistack_runtime::PluginRuntimeKind::Declarative,
        );
        consumer.dependencies =
            serde_json::from_value(json!([{"target":"capability:tools","version_range":"^1.0.0"}]))
                .unwrap();
        let active = [consumer];
        let mut next = provider.clone();
        next.version = "1.2.0".into();
        validate_consumers(&provider, &next, &active).unwrap();
        next.version = "2.0.0".into();
        assert!(validate_consumers(&provider, &next, &active).is_err());
        next.version = "1.2.0".into();
        next.provides.clear();
        assert!(validate_consumers(&provider, &next, &active).is_err());
    }
}
