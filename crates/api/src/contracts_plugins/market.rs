//! Marketplace catalogue and index configuration contracts.
use super::{format_plugin_kind, CompatibilityReportDto};
use agistack_plugins::{
    MarketIndexConfig, MarketIndexKind, MarketPluginSummary, MarketSearchResponse,
    MarketVersionEntry,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MarketIndexConfigDto {
    pub id: String,
    pub name: String,
    pub url: String,
    pub kind: String,
    pub enabled: bool,
    pub priority: i32,
}

impl From<MarketIndexConfig> for MarketIndexConfigDto {
    fn from(c: MarketIndexConfig) -> Self {
        Self {
            id: c.id,
            name: c.name,
            url: c.url,
            kind: format_index_kind(c.kind).to_string(),
            enabled: c.enabled,
            priority: c.priority,
        }
    }
}

impl TryFrom<MarketIndexConfigDto> for MarketIndexConfig {
    type Error = String;
    fn try_from(d: MarketIndexConfigDto) -> Result<Self, Self::Error> {
        let kind = match d.kind.as_str() {
            "builtin" => MarketIndexKind::Builtin,
            "dsh_v1" => MarketIndexKind::DshV1,
            "dsh_hub_api" => MarketIndexKind::DshHubApi,
            other => return Err(format!("invalid market index kind '{other}'")),
        };
        Ok(Self {
            id: d.id,
            name: d.name,
            url: d.url,
            kind,
            enabled: d.enabled,
            priority: d.priority,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MarketVersionDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub signer_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sha256: Option<String>,
    pub version: String,
    pub engine_range: Option<String>,
    pub published_at: Option<String>,
    pub download_url: Option<String>,
}

impl From<MarketVersionEntry> for MarketVersionDto {
    fn from(v: MarketVersionEntry) -> Self {
        Self {
            signer_key_id: v.signer_key_id,
            sha256: v.sha256,
            version: v.version,
            engine_range: v.engine_range,
            published_at: v.published_at,
            download_url: v.download_url,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MarketPluginSummaryDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, Record<string, unknown>>")]
    pub locales: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub category: String,
    pub kind: String,
    pub keywords: Vec<String>,
    pub index_id: String,
    pub engine_range: Option<String>,
    pub platforms: Vec<String>,
    #[ts(type = "number")]
    pub stars: u64,
    #[ts(type = "number")]
    pub forks: u64,
    pub homepage: Option<String>,
    pub repository: Option<String>,
    pub icon_url: Option<String>,
    pub updated_at: Option<String>,
    pub versions: Vec<MarketVersionDto>,
    pub install_spec: String,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub update_available: bool,
    pub compatibility: Option<CompatibilityReportDto>,
}

impl From<MarketPluginSummary> for MarketPluginSummaryDto {
    fn from(s: MarketPluginSummary) -> Self {
        Self {
            locales: (!s.locales.is_empty()).then_some(s.locales),
            id: s.id,
            name: s.name,
            version: s.version,
            description: s.description,
            author: s.author,
            category: s.category,
            kind: format_plugin_kind(s.kind).to_string(),
            keywords: s.keywords,
            index_id: s.index_id,
            engine_range: s.engine_range,
            platforms: s.platforms,
            stars: s.stars,
            forks: s.forks,
            homepage: s.homepage,
            repository: s.repository,
            icon_url: s.icon_url,
            updated_at: s.updated_at,
            versions: s.versions.into_iter().map(Into::into).collect(),
            install_spec: s.install_spec,
            installed: s.installed,
            installed_version: s.installed_version,
            update_available: s.update_available,
            compatibility: s.compatibility.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MarketSearchResponseDto {
    pub items: Vec<MarketPluginSummaryDto>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub categories: Vec<String>,
    pub warnings: Vec<String>,
}

impl From<MarketSearchResponse> for MarketSearchResponseDto {
    fn from(r: MarketSearchResponse) -> Self {
        Self {
            items: r.items.into_iter().map(Into::into).collect(),
            total: r.total,
            page: r.page,
            page_size: r.page_size,
            categories: r.categories,
            warnings: r.warnings,
        }
    }
}

fn format_index_kind(k: MarketIndexKind) -> &'static str {
    match k {
        MarketIndexKind::Builtin => "builtin",
        MarketIndexKind::DshV1 => "dsh_v1",
        MarketIndexKind::DshHubApi => "dsh_hub_api",
    }
}
