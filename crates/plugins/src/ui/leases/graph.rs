//! Select a closed graph at acquisition time. Later requests resolve only
//! the pinned artifacts, rechecking the live grants of every installation.
use crate::ui::modules::{dependencies, ordered_modules};
use agistack_runtime::{PluginUiRenderer, PluginUiSlotSpec};
use std::collections::BTreeSet;

use super::*;
use crate::fiber_bridge::InstalledPackageState;
use crate::ui::{UiAssemblySlot, UiAssemblyView};

pub(super) struct ResolvedGraph {
    pub(super) modules: Vec<(String, ClientModules)>,
    pub(super) packages: BTreeMap<String, InstalledPackageState>,
    slots: Vec<PluginUiSlotSpec>,
}

impl ClientModules {
    pub(super) fn entry_path(&self, id: &str, url: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|path| url == format!("/api/v1/plugins/{id}/assets/{path}?rev={}", self.revision))
            .map(String::as_str)
    }
}

impl PluginManager {
    /// Check active providers separately from the immutable JS file index.
    /// A later replacement must always resolve against its own current graph.
    pub(crate) fn validate_parallel_imports(
        &self,
        manifest: &PluginManifestV2,
    ) -> Result<(), String> {
        for name in dependencies(&manifest.ui.external_imports) {
            let pins = self
                .pin_ui_graph(name)
                .ok_or_else(|| format!("unavailable UI dependency {name}"))?;
            if pins.contains_key(&manifest.id) {
                return Err(format!("circular UI dependency on {name}"));
            }
            for (dep, pin) in pins {
                self.pinned_package(&dep, &pin)
                    .ok_or_else(|| format!("untrusted UI dependency {dep}"))?;
            }
        }
        Ok(())
    }

    pub(super) fn current_ui_pin(&self, id: &str) -> Option<Pin> {
        if let Some((artifact, revision)) = self.parallel_entry(id) {
            return Some(Pin {
                installation: self.parallel_installation(id)?,
                artifact,
                revision,
                parallel: true,
            });
        }
        // Single-version dependencies are usable only while their exact
        // signed installation is current. No historical remount is allowed.
        let ledger = self.ledger.read().ok()?;
        let record = ledger.packages.get(id)?;
        let trust = record.package_trust.as_ref()?;
        if !trust.portable || !trust.trusted || trust.signer_key_id.is_none() {
            return None;
        }
        Some(Pin {
            installation: record.installed_at_ms.to_string(),
            artifact: record.sha256.clone(),
            revision: u64::try_from(record.updated_at_ms).ok()?,
            parallel: false,
        })
    }

    pub(super) fn pinned_package(&self, id: &str, pin: &Pin) -> Option<InstalledPackageState> {
        self.kernel.active_manifest(id)?;
        if pin.parallel {
            if self.parallel_installation(id)? != pin.installation {
                return None;
            }
            return self.parallel_package(id, &pin.artifact);
        }
        if &self.current_ui_pin(id)? != pin {
            return None;
        }
        let pkg = self.disk_package_for(id)?;
        if let Some(meta) = self.artifact_cache.get(&pkg.dir, &pin.artifact) {
            return (meta.package_binding.is_some()
                && meta.package_binding == pkg.package_binding
                && meta.manifest == pkg.manifest)
                .then_some(pkg);
        }
        let generation = self.artifact_cache.generation();
        let (manifest, binding) = self.read_installed(&pkg.dir).ok()?;
        if binding.is_some() && binding == pkg.package_binding && manifest == pkg.manifest {
            self.artifact_cache.insert(
                pkg.dir.clone(),
                pin.artifact.clone(),
                generation,
                crate::lifecycle::artifacts::VerifiedArtifactMeta {
                    manifest,
                    trust: None,
                    package_binding: binding,
                    client_assets: pkg.client_assets.clone(),
                    readme: pkg.readme.clone(),
                },
            );
            Some(pkg)
        } else {
            None
        }
    }

    pub(super) fn pin_ui_graph(&self, id: &str) -> Option<BTreeMap<String, Pin>> {
        let mut pins = BTreeMap::new();
        let mut todo = vec![id.to_owned()];
        while let Some(name) = todo.pop() {
            if pins.contains_key(&name) {
                continue;
            }
            let pin = self.current_ui_pin(&name)?;
            let modules = self.client_modules(&name)?;
            todo.extend(dependencies(&modules.imports).cloned());
            pins.insert(name, pin);
        }
        Some(pins)
    }

    /// A tab can split its body and title across modules. Only join the
    /// matching, independently granted slots of this exact installation.
    fn panel_slots(&self, lease: &Lease, manifest: &PluginManifestV2) -> Vec<PluginUiSlotSpec> {
        let authorized = manifest.ui.slots.iter().filter(|slot| {
            slot.renderer == PluginUiRenderer::ClientModule
                && slot.entry.is_some()
                && self.has_slot_grant(&lease.plugin_id, &slot.slot)
        });
        let paired = |slot: &PluginUiSlotSpec| {
            matches!(
                slot.slot.as_str(),
                "rightbar.tab.body" | "rightbar.tab.title"
            )
        };
        let ids: BTreeSet<_> = authorized
            .clone()
            .filter(|slot| paired(slot) && slot.entry.as_ref() == Some(&lease.entry))
            .map(|slot| &slot.id)
            .collect();
        authorized
            .filter(|slot| {
                slot.entry.as_ref() == Some(&lease.entry)
                    || (paired(slot) && ids.contains(&slot.id))
            })
            .cloned()
            .collect()
    }

    pub(super) fn resolve_ui_graph(&self, lease: &Lease) -> Option<ResolvedGraph> {
        let id = &lease.plugin_id;
        if self.external_plugins_disabled() || !lease.pins.get(id)?.parallel {
            return None;
        }
        let mut remaining = BTreeMap::new();
        let mut packages = BTreeMap::new();
        let mut slots = Vec::new();
        for (name, pin) in &lease.pins {
            let pkg = self.pinned_package(name, pin)?;
            let mut modules = self.package_modules(name, &pkg)?;
            if name == id {
                if !pkg.manifest.runtime.parallel
                    || !matches!(
                        pkg.manifest.runtime.kind,
                        PluginRuntimeKind::Declarative | PluginRuntimeKind::WasmModule
                    )
                    || (lease.session.is_some() != agistack_runtime::session_module(&pkg.manifest))
                {
                    return None;
                }
                if !modules.entries.contains(&lease.entry) {
                    return None;
                }
                slots = self.panel_slots(lease, &pkg.manifest);
                modules.entries.retain(|entry| {
                    entry == &lease.entry || slots.iter().any(|s| s.entry.as_ref() == Some(entry))
                });
            }
            packages.insert(name.clone(), pkg);
            remaining.insert(name.clone(), (pin.artifact.clone(), modules));
        }
        Some(ResolvedGraph {
            modules: ordered_modules(remaining)?,
            packages,
            slots,
        })
    }

    /// Lightweight hot-path validation of a pinned UI lease graph.
    /// Enforces the exact same graph, active-manifest, and renderer/grant
    /// checks as `lease_snapshot` without allocating snapshot URLs or redacting configs.
    pub(super) fn validate_ui_lease_graph(&self, lease: &Lease) -> bool {
        let id = &lease.plugin_id;
        let Some(ResolvedGraph {
            modules: _,
            packages,
            slots,
        }) = self.resolve_ui_graph(lease)
        else {
            return false;
        };
        if !packages
            .keys()
            .all(|name| self.kernel.active_manifest(name).is_some())
        {
            return false;
        }
        let Some(root_pkg) = packages.get(id) else {
            return false;
        };
        let manifest = &root_pkg.manifest;
        let matches = |renderer, entry: &Option<String>| {
            renderer == PluginUiRenderer::ClientModule && entry.as_ref() == Some(&lease.entry)
        };
        let has_view = manifest
            .ui
            .views
            .iter()
            .any(|v| matches(v.renderer, &v.entry));
        let has_slot = slots.iter().any(|s| s.entry.is_some());
        let has_settings = manifest
            .ui
            .settings_view
            .as_ref()
            .is_some_and(|v| matches(v.renderer, &v.entry))
            && self.stream_ui(id);
        has_view || has_slot || has_settings
    }

    pub(super) fn lease_snapshot(&self, key: &str, lease: &Lease) -> Option<UiLeaseSnapshot> {
        let id = &lease.plugin_id;
        let ResolvedGraph {
            modules: graph,
            mut packages,
            slots,
        } = self.resolve_ui_graph(lease)?;
        let configs = self.restored_ui_configs(lease, &packages)?;
        let manifest = packages.remove(id)?.manifest;
        let rev = &graph.iter().find(|(name, _)| name == id)?.1.revision;
        let module_url =
            |path: &str| format!("/api/v1/plugins/{id}/leases/{key}/modules/{rev}/{path}");
        let matches = |renderer, entry: &Option<String>| {
            renderer == PluginUiRenderer::ClientModule && entry.as_ref() == Some(&lease.entry)
        };
        let mut assembly = UiAssemblySnapshot {
            active_plugins: vec![id.clone()],
            ..Default::default()
        };
        // Leases pin code for continuity, never notification rights. Only the
        // active signed artifact may publish through the current host.
        if self
            .current_ui_pin(id)
            .is_some_and(|pin| pin == lease.pins[id])
        {
            self.project_ui_policy(&mut assembly, &manifest);
        } else if manifest.ui.sandboxed() {
            assembly.sandbox_plugins.push(id.clone());
        }
        for view in manifest
            .ui
            .views
            .into_iter()
            .filter(|v| matches(v.renderer, &v.entry))
        {
            let full_view_id = format!("{id}:{}", view.id);
            if manifest.runtime.is_process() {
                assembly.on_demand_views.push(full_view_id.clone());
            }
            assembly.views.push(UiAssemblyView {
                plugin_id: id.clone(),
                plugin_name: manifest.name.clone(),
                full_view_id,
                module_url: Some(module_url(&lease.entry)),
                asset_url: None,
                view,
            });
        }
        assembly.on_demand_views.sort();
        assembly.on_demand_views.dedup();
        for slot in slots {
            assembly.slots.push(UiAssemblySlot {
                plugin_id: id.clone(),
                module_url: Some(module_url(slot.entry.as_deref()?)),
                asset_url: None,
                slot,
            });
        }
        // Settings-only packages borrow the authorized settings section
        // from the live assembly. The lease carries only the matching code.
        let settings = manifest
            .ui
            .settings_view
            .as_ref()
            .is_some_and(|v| matches(v.renderer, &v.entry))
            && self.stream_ui(id);
        if assembly.views.is_empty() && assembly.slots.is_empty() && !settings {
            return None;
        }
        Some(UiLeaseSnapshot {
            lease_id: key.into(),
            plugin_id: id.clone(),
            scope: lease.scope.clone(),
            entry: module_url(&lease.entry),
            expires_at_ms: lease.expires_at_ms,
            generation: self.ui_leases.generation(lease),
            modules: graph,
            configs,
            assembly,
        })
    }
}
