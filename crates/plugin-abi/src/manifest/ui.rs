//! Portable UI declarations shared by native and sandboxed plugins.

use serde::{Deserialize, Serialize};
use serde_json::Value;

mod sidebar;
pub use sidebar::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum PluginUiRenderer {
    ClientModule,
    SandboxIframe,
    #[default]
    Declarative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum PluginUiViewChrome {
    #[default]
    Standard,
    Fullscreen,
}

impl PluginUiViewChrome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Fullscreen => "fullscreen",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginUiViewSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default = "default_nav_group")]
    pub nav_group: String,
    #[serde(default = "default_order")]
    pub order: i32,
    #[serde(default)]
    pub chrome: PluginUiViewChrome,
    #[serde(default)]
    pub renderer: PluginUiRenderer,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "import('../json').Json | null"))]
    pub declarative_spec: Option<Value>,
}

fn default_icon() -> String {
    "box".to_string()
}

fn default_nav_group() -> String {
    "workspace".to_string()
}

fn default_order() -> i32 {
    100
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum PluginUiSlotScope {
    #[default]
    Root,
    Session,
    SessionMaybe,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginUiSlotSpec {
    pub slot: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_order")]
    pub order: i32,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub renderer: PluginUiRenderer,
    #[serde(default)]
    pub action_view: Option<String>,
    #[serde(default)]
    pub action_event: Option<String>,
    #[serde(default)]
    pub scope: PluginUiSlotScope,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub export_name: Option<String>,
    #[serde(default)]
    pub match_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub tab: Option<PluginUiTabSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginUiCommandSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub view_id: Option<String>,
    #[serde(default)]
    pub event_topic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginUiSpec {
    #[serde(
        default,
        deserialize_with = "super::notifications::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(test, ts(optional, type = "'sandbox'"))]
    pub isolation: Option<String>,
    #[serde(
        default,
        deserialize_with = "super::notifications::declaration",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(test, ts(optional))]
    pub notifications: Option<super::PluginNotificationSpec>,
    #[serde(default)]
    pub views: Vec<PluginUiViewSpec>,
    #[serde(default)]
    pub slots: Vec<PluginUiSlotSpec>,
    #[serde(default)]
    pub settings_view: Option<PluginUiViewSpec>,
    #[serde(default)]
    pub commands: Vec<PluginUiCommandSpec>,
    #[serde(default)]
    pub external_imports: Vec<String>,
}

/// Public import specifiers mirrored by @agistack/plugin-bundler.
pub const SHARED_CLIENT_MODULES: &[&str] = &[
    "react",
    "react-dom",
    "react/jsx-runtime",
    "zustand",
    "zustand/react/shallow",
    "@agistack/plugin-ui-sdk",
    "@agistack/ui-primitives",
];

pub fn canonical_ui_path(path: &str) -> bool {
    !path.contains("..")
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'_' | b'-'))
        })
}

impl PluginUiSpec {
    pub fn sandboxed(&self) -> bool {
        self.isolation.as_deref() == Some("sandbox")
    }

    /// Only host presentation policy may differ between pinned UI revisions.
    pub fn same_entries(&self, other: &Self) -> bool {
        self.slots == other.slots
            && self.views == other.views
            && self.commands == other.commands
            && self.external_imports == other.external_imports
            && self.settings_view == other.settings_view
    }

    pub(super) fn validate_slots(&self, owner: &str, extended: bool) -> Result<(), String> {
        let mut imports = std::collections::BTreeSet::new();
        for dep in &self.external_imports {
            if !extended
                || !imports.insert(dep)
                || dep == owner
                || !(SHARED_CLIENT_MODULES.contains(&dep.as_str())
                    || super::is_valid_plugin_id(dep))
            {
                return Err("invalid or duplicate ui.external_imports specifier".into());
            }
        }
        let mut slots = std::collections::BTreeSet::new();
        for slot in &self.slots {
            if slot.id.trim().is_empty()
                || slot.slot.trim().is_empty()
                || !slots.insert((&slot.slot, &slot.id))
            {
                return Err("empty or duplicate UI slot".into());
            }
            if !extended
                && (slot.entry.is_some()
                    || slot.export_name.is_some()
                    || slot.match_key.is_some()
                    || slot.scope != PluginUiSlotScope::Root)
            {
                return Err("component slots require Schema 2.1".into());
            }
            if let Some(path) = &slot.entry {
                if !canonical_ui_path(path)
                    || match slot.renderer {
                        PluginUiRenderer::ClientModule => {
                            !path.ends_with(".mjs") && !path.ends_with(".js")
                        }
                        PluginUiRenderer::SandboxIframe => {
                            !path.ends_with(".html") && !path.ends_with(".htm")
                        }
                        PluginUiRenderer::Declarative => true,
                    }
                {
                    return Err("invalid UI slot entry".into());
                }
            }
            if let Some(export) = &slot.export_name {
                if slot.renderer != PluginUiRenderer::ClientModule
                    || slot.entry.is_none()
                    || export.is_empty()
                    || !export.bytes().enumerate().all(|(i, c)| {
                        c.is_ascii_alphabetic()
                            || matches!(c, b'_' | b'$')
                            || i > 0 && c.is_ascii_digit()
                    })
                {
                    return Err("invalid UI slot component export".into());
                }
            }
        }
        self.validate_sidebar()
    }
}
