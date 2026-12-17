//! Layout and panel contributions are owned by the manifest that defines them.

use super::{default_icon, PluginUiRenderer, PluginUiSlotScope, PluginUiSpec};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum PluginUiTabLocation {
    #[default]
    Right,
    Bottom,
    Float,
}

fn default_locations() -> Vec<PluginUiTabLocation> {
    vec![PluginUiTabLocation::Right]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginUiTabSpec {
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub keep_mounted: bool,
    #[serde(default = "default_locations")]
    pub locations: Vec<PluginUiTabLocation>,
    #[serde(default)]
    pub default_location: PluginUiTabLocation,
}

/// Session HTML fragments cannot register as installed layout or tab providers.
pub fn is_sidebar_slot(slot: &str) -> bool {
    matches!(
        slot,
        "workspace.rightbar"
            | "workspace.bottom"
            | "rightbar.tab.body"
            | "rightbar.tab.title"
            | "rightbar.guide"
    )
}

impl PluginUiSpec {
    pub(super) fn validate_sidebar(&self) -> Result<(), String> {
        let mut layouts = BTreeSet::new();
        let mut tabs = BTreeMap::new();
        let mut decorations = Vec::new();
        for slot in &self.slots {
            let name = slot.slot.as_str();
            if slot.tab.is_some() && name != "rightbar.tab.body" {
                return Err("tab metadata requires rightbar.tab.body".into());
            }
            // Older body overrides do not create a panel in the catalogue.
            if !is_sidebar_slot(name) || (name == "rightbar.tab.body" && slot.tab.is_none()) {
                continue;
            }
            if slot.renderer != PluginUiRenderer::ClientModule || slot.entry.is_none() {
                return Err(format!("{name} requires a client_module entry"));
            }
            if matches!(name, "workspace.rightbar" | "workspace.bottom") {
                if slot.scope != PluginUiSlotScope::Root
                    || slot.match_key.is_some()
                    || !layouts.insert(name)
                {
                    return Err(format!(
                        "{name} requires a single unkeyed root contribution"
                    ));
                }
                continue;
            }
            // The Host qualifies each local ID with its owner. Foreign IDs and
            // wildcard matches must not select another package's content.
            if slot.scope == PluginUiSlotScope::Root
                || !slot
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
                || slot.match_key.as_ref().is_some_and(|key| key != &slot.id)
            {
                return Err(format!(
                    "{name} requires a local ID and session or session_maybe scope"
                ));
            }
            if let Some(tab) = &slot.tab {
                if tab.icon.trim().is_empty()
                    || !tab.locations.contains(&tab.default_location)
                    || tab.locations.iter().collect::<BTreeSet<_>>().len() != tab.locations.len()
                {
                    return Err(
                        "tab requires an icon and distinct locations including its default".into(),
                    );
                }
                tabs.insert(&slot.id, slot.scope);
            } else {
                decorations.push(slot);
            }
        }
        if layouts.contains("workspace.bottom") && !layouts.contains("workspace.rightbar") {
            return Err("workspace.bottom requires workspace.rightbar in the same package".into());
        }
        for slot in decorations {
            if tabs.get(&slot.id) != Some(&slot.scope) {
                return Err(format!(
                    "{} requires a local tab with the same ID and scope",
                    slot.slot
                ));
            }
        }
        Ok(())
    }
}
