//! Shared market index configuration, version descriptor, and search DTO types.

use std::collections::BTreeMap;

use agistack_runtime::PluginRuntimeKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::compat_resolver::{
    MarketPluginResolution, MarketVersionContracts, ResolvedVersionCompatibility,
};
use crate::manifest::CompatibilityReport;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketIndexKind {
    Builtin,
    DshV1,
    DshHubApi,
    LocalDir,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketIndexConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    pub kind: MarketIndexKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

fn default_true() -> bool {
    true
}

impl MarketIndexConfig {
    // An unfiltered market request is the online view. Local disk access
    // requires an explicit selection, including during a manual refresh.
    pub(super) fn selected(&self, index_id: Option<&str>) -> bool {
        self.enabled
            && match index_id.filter(|id| !id.trim().is_empty()) {
                Some(id) => self.id == id,
                None => self.kind != MarketIndexKind::LocalDir,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketIndexRefreshResult {
    pub id: String,
    pub name: String,
    pub ok: bool,
    pub item_count: usize,
    pub signature_verified: bool,
    pub fetched_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketVersionEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_key_id: Option<String>,
    pub version: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_range: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contracts: Option<MarketVersionContracts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<ResolvedVersionCompatibility>,
}

/// Normalized market plugin record across built-in, DSH v1/v2, and `dsh-plugin.org` sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketPluginSummary {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub locales: BTreeMap<String, Value>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub category: String,
    pub kind: PluginRuntimeKind,
    pub keywords: Vec<String>,
    pub index_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_range: Option<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub stars: u64,
    #[serde(default)]
    pub forks: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub versions: Vec<MarketVersionEntry>,
    pub install_spec: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default)]
    pub update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<CompatibilityReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<MarketPluginResolution>,
}

#[derive(Debug, Clone, Default)]
pub struct MarketSearchQuery {
    pub query: Option<String>,
    pub category: Option<String>,
    pub kind: Option<String>,
    pub index_id: Option<String>,
    pub sort: Option<String>,
    pub installed_only: bool,
    pub updates_only: bool,
    pub force_refresh: bool,
    pub page: usize,
    pub page_size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketSearchResponse {
    pub items: Vec<MarketPluginSummary>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub categories: Vec<String>,
    pub warnings: Vec<String>,
}
