//! Portable UI declarations shared by native and sandboxed plugins.

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    #[serde(default)]
    pub views: Vec<PluginUiViewSpec>,
    #[serde(default)]
    pub slots: Vec<PluginUiSlotSpec>,
    #[serde(default)]
    pub settings_view: Option<PluginUiViewSpec>,
    #[serde(default)]
    pub commands: Vec<PluginUiCommandSpec>,
}
