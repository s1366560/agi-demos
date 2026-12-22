//! UI assembly aggregation, external `client_module` rev-hash computation,
//! and safe plugin static asset reading extracted from [`PluginManager`].

use agistack_runtime::{manifest::is_sidebar_slot, permission_matches, PluginUiRenderer};
use sha2::{Digest, Sha256};

use super::{
    UiAssemblyCommand, UiAssemblySettingsSection, UiAssemblySlot, UiAssemblySnapshot,
    UiAssemblyView,
};
use crate::manager::PluginManager;
use crate::manifest::read_package_asset;

/// Capability required for an external plugin to expose a host-loaded ES module view.
pub const PERM_UI_CLIENT_MODULE: &str = "ui:client_module";

/// Static plugin asset payload plus integrity and `client_module` authorization metadata.
#[derive(Debug, Clone)]
pub struct PluginAssetResponse {
    pub mime: String,
    pub bytes: Vec<u8>,
    pub sha256_hex: String,
    pub is_granted_client_module_entry: bool,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_js_module_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".js") || lower.ends_with(".mjs")
}

impl PluginManager {
    pub(super) fn has_plugin_grant(&self, plugin_id: &str, capability: &str) -> bool {
        self.kernel
            .permissions()
            .plugin_grants(plugin_id)
            .iter()
            .any(|g| permission_matches(g, capability))
    }

    /// A title, guide or bottom pane cannot outlive its owner's primary slot.
    pub(super) fn has_slot_grant(&self, plugin_id: &str, slot: &str) -> bool {
        let granted = |name: &str| self.has_plugin_grant(plugin_id, &format!("ui:slot:{name}"));
        granted(slot)
            && match slot {
                "rightbar.tab.title" | "rightbar.guide" => granted("rightbar.tab.body"),
                "workspace.bottom" => granted("workspace.rightbar"),
                _ => true,
            }
    }

    fn compute_client_module_url(
        &self,
        plugin_id: &str,
        renderer: PluginUiRenderer,
        entry: Option<&str>,
    ) -> Option<String> {
        if renderer != PluginUiRenderer::ClientModule {
            return None;
        }
        let entry = entry?;
        let normalized = entry.trim_start_matches('/');
        if normalized.is_empty() || !is_js_module_path(normalized) {
            return None;
        }
        if !self.has_plugin_grant(plugin_id, PERM_UI_CLIENT_MODULE) {
            return None;
        }
        let modules = self.client_modules(plugin_id)?;
        if !modules.entries.iter().any(|name| name == normalized) {
            return None;
        }
        let rev = modules.revision;
        Some(format!(
            "/api/v1/plugins/{plugin_id}/assets/{normalized}?rev={rev}"
        ))
    }

    /// Aggregate live UI assembly metadata (views, slots, commands, settings sections)
    /// strictly from active plugins.
    pub async fn ui_assembly(&self) -> UiAssemblySnapshot {
        let mut assembly = UiAssemblySnapshot::default();

        for manifest in self.kernel.active_manifests() {
            let pid = manifest.id.clone();
            assembly.active_plugins.push(pid.clone());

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
                let module_url =
                    self.compute_client_module_url(&pid, view.renderer, view.entry.as_deref());
                let full_view_id = format!("{pid}:{}", view.id);
                if manifest.runtime.is_process() && view.renderer == PluginUiRenderer::ClientModule
                {
                    assembly.on_demand_views.push(full_view_id.clone());
                }
                assembly.views.push(UiAssemblyView {
                    plugin_id: pid.clone(),
                    plugin_name: manifest.name.clone(),
                    full_view_id,
                    view: view.clone(),
                    asset_url,
                    module_url,
                });
            }

            for slot in &manifest.ui.slots {
                if slot.entry.is_some() && !self.has_slot_grant(&pid, &slot.slot) {
                    continue;
                }
                let module_url =
                    self.compute_client_module_url(&pid, slot.renderer, slot.entry.as_deref());
                if is_sidebar_slot(&slot.slot)
                    && slot.renderer == PluginUiRenderer::ClientModule
                    && module_url.is_none()
                {
                    continue;
                }
                let asset_url = slot
                    .entry
                    .as_ref()
                    .filter(|_| slot.renderer == PluginUiRenderer::SandboxIframe)
                    .map(|entry| format!("/api/v1/plugins/{pid}/assets/{entry}"));
                assembly.slots.push(UiAssemblySlot {
                    module_url,
                    asset_url,
                    plugin_id: pid.clone(),
                    slot: slot.clone(),
                });
            }

            for cmd in &manifest.ui.commands {
                assembly.commands.push(UiAssemblyCommand {
                    plugin_id: pid.clone(),
                    command: cmd.clone(),
                });
            }

            let has_settings =
                manifest.settings.schema.is_some() || manifest.ui.settings_view.is_some();
            if has_settings {
                let ns = format!("plugin:{pid}");
                let patch = self.patch.read().ok();
                let revision = patch
                    .as_ref()
                    .map(|p| p.config_revision(&pid))
                    .unwrap_or_default();
                let value = self
                    .kernel
                    .context()
                    .settings()
                    .get_redacted(&ns)
                    .unwrap_or_else(|| serde_json::json!({}));
                // Resolving a client module reads the patch again. Release
                // the settings snapshot first so a queued writer can proceed.
                drop(patch);
                let settings_asset_url = manifest.ui.settings_view.as_ref().and_then(|sv| {
                    if sv.renderer == PluginUiRenderer::SandboxIframe {
                        sv.entry.as_ref().map(|e| {
                            format!("/api/v1/plugins/{pid}/assets/{}", e.trim_start_matches('/'))
                        })
                    } else {
                        None
                    }
                });
                assembly.settings_sections.push(UiAssemblySettingsSection {
                    revision,
                    plugin_id: pid.clone(),
                    plugin_name: manifest.name.clone(),
                    description: manifest.description.clone(),
                    scope: manifest.settings.scope,
                    category: manifest.settings.category.clone(),
                    placement: manifest.settings.placement.clone(),
                    patch_fields: manifest.settings.patch_fields.clone(),
                    schema: manifest.settings.schema.clone(),
                    ui_schema: manifest.settings.ui_schema.clone(),
                    secret_fields: manifest.settings.effective_secret_fields(),
                    value,
                    settings_view: manifest.ui.settings_view.clone(),
                    settings_asset_url,
                    settings_module_url: manifest.ui.settings_view.as_ref().and_then(|view| {
                        self.compute_client_module_url(&pid, view.renderer, view.entry.as_deref())
                    }),
                });
            }
        }

        assembly
            .views
            .sort_by_key(|v| (v.view.order, v.full_view_id.clone()));
        assembly
            .slots
            .sort_by_key(|s| (s.slot.order, s.slot.id.clone()));
        assembly
    }

    /// Safely read a static UI asset file owned by an installed plugin.
    pub fn read_plugin_asset(
        &self,
        plugin_id: &str,
        rel_path: &str,
    ) -> Result<(String, Vec<u8>), String> {
        let pkg = self
            .disk_package_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' has no disk UI assets"))?;
        read_package_asset(&pkg.dir, rel_path)
    }

    /// Read a static plugin asset along with its SHA-256 digest and fail-closed
    /// `ui:client_module` entry check for immutable ESM caching.
    pub fn read_plugin_asset_with_meta(
        &self,
        plugin_id: &str,
        rel_path: &str,
    ) -> Result<PluginAssetResponse, String> {
        let (mime, bytes) = self.read_plugin_asset(plugin_id, rel_path)?;
        let digest = sha256_hex(&bytes);
        let normalized = rel_path.trim_start_matches('/');
        let is_granted_client_module_entry =
            self.client_modules(plugin_id).is_some_and(|modules| {
                modules.entries.iter().any(|entry| entry == normalized)
                    && self.matches_active_asset(plugin_id, &modules.revision, normalized, &bytes)
            });
        Ok(PluginAssetResponse {
            mime,
            bytes,
            sha256_hex: digest,
            is_granted_client_module_entry,
        })
    }
}
