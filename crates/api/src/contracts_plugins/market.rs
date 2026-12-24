//! Marketplace catalogue and index configuration contracts.
use super::{format_plugin_kind, CompatibilityReportDto};
use agistack_plugins::{
    MarketIndexConfig, MarketIndexKind, MarketIndexRefreshResult, MarketPluginResolution,
    MarketPluginSummary, MarketResolutionStatus, MarketSearchResponse, MarketVersionEntry,
    PluginUpdateCandidate, PluginUpdateRequest, PluginUpdateReviewDto,
    ResolvedVersionCompatibility, TrustedPublisherEntry, VersionVisibilityState,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub public_key: Option<String>,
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
            public_key: c.public_key,
        }
    }
}

impl TryFrom<MarketIndexConfigDto> for MarketIndexConfig {
    type Error = String;
    fn try_from(d: MarketIndexConfigDto) -> Result<Self, Self::Error> {
        let kind = match d.kind.as_str() {
            "builtin" => MarketIndexKind::Builtin,
            "local_dir" => MarketIndexKind::LocalDir,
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
            public_key: d.public_key,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MarketIndexRefreshRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub index_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MarketIndexRefreshResultDto {
    pub id: String,
    pub name: String,
    pub ok: bool,
    pub item_count: usize,
    pub signature_verified: bool,
    #[ts(type = "number")]
    pub fetched_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
}

impl From<MarketIndexRefreshResult> for MarketIndexRefreshResultDto {
    fn from(r: MarketIndexRefreshResult) -> Self {
        Self {
            id: r.id,
            name: r.name,
            ok: r.ok,
            item_count: r.item_count,
            signature_verified: r.signature_verified,
            fetched_at_ms: r.fetched_at_ms,
            error: r.error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct TrustedPublisherDto {
    pub key_id: String,
    pub public_key_ed25519: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub label: Option<String>,
}

impl From<TrustedPublisherEntry> for TrustedPublisherDto {
    fn from(e: TrustedPublisherEntry) -> Self {
        Self {
            key_id: e.key_id,
            public_key_ed25519: e.public_key_ed25519,
            label: e.label,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AddTrustedPublisherRequest {
    pub public_key_ed25519: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginUpdateRequestDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub allow_notifications: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present_review",
        skip_serializing_if = "Option::is_none"
    )]
    #[ts(
        optional,
        type = "import('./PluginUpdateReviewDto').PluginUpdateReviewDto"
    )]
    pub approved_review: Option<PluginUpdateReviewDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session_document_migration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub ui_module_migration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub local_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub target_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub allow_incompatible: bool,
    #[serde(default)]
    pub accept_risk: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub risk_reason: Option<String>,
    #[serde(default)]
    pub allow_downgrade: bool,
    #[serde(default)]
    pub force: bool,
}

impl From<PluginUpdateRequestDto> for PluginUpdateRequest {
    fn from(d: PluginUpdateRequestDto) -> Self {
        Self {
            local_spec: d.local_spec,
            target_version: d.target_version,
            expected_sha256: d.expected_sha256,
            allow_incompatible: d.allow_incompatible,
            accept_risk: d.accept_risk,
            risk_reason: d.risk_reason,
            allow_downgrade: d.allow_downgrade,
            force: d.force,
        }
    }
}

// A missing field selects the legacy update path. A null review must not
// accidentally select that path, especially when the default means all plugins.
fn present_review<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginUpdatePreviewRequest {
    pub plugin_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginBatchUpdateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub plugin_ids: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "present_review",
        skip_serializing_if = "Option::is_none"
    )]
    #[ts(
        optional,
        type = "Array<import('./PluginUpdateReviewDto').PluginUpdateReviewDto>"
    )]
    pub reviewed_updates: Option<Vec<PluginUpdateReviewDto>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginUpdateCandidateDto {
    pub plugin_id: String,
    pub name: String,
    pub current_version: String,
    pub latest_version: String,
    pub index_id: String,
    pub source: String,
    pub is_major_update: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub signer_key_id: Option<String>,
    pub signer_matches_installed: bool,
    pub compatibility: CompatibilityReportDto,
    pub available_versions: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub requires_client_upgrade: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub upgrade_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<String>>", optional)]
    pub missing_contracts: Vec<String>,
}

impl From<PluginUpdateCandidate> for PluginUpdateCandidateDto {
    fn from(c: PluginUpdateCandidate) -> Self {
        Self {
            plugin_id: c.plugin_id,
            name: c.name,
            current_version: c.current_version,
            latest_version: c.latest_version,
            index_id: c.index_id,
            source: c.source,
            is_major_update: c.is_major_update,
            signer_key_id: c.signer_key_id,
            signer_matches_installed: c.signer_matches_installed,
            compatibility: c.compatibility.into(),
            available_versions: c.available_versions,
            requires_client_upgrade: c.requires_client_upgrade,
            upgrade_version: c.upgrade_version,
            min_host_version: c.min_host_version,
            min_client_version: c.min_client_version,
            missing_contracts: c.missing_contracts,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ResolvedVersionCompatibilityDto {
    #[ts(type = "'installable' | 'requires_upgrade' | 'unsupported_or_unknown'")]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<String>>", optional)]
    pub missing_contracts: Vec<String>,
    pub hard_blocked: bool,
}

impl From<ResolvedVersionCompatibility> for ResolvedVersionCompatibilityDto {
    fn from(v: ResolvedVersionCompatibility) -> Self {
        let state = match v.state {
            VersionVisibilityState::Installable => "installable",
            VersionVisibilityState::RequiresUpgrade => "requires_upgrade",
            VersionVisibilityState::UnsupportedOrUnknown => "unsupported_or_unknown",
        }
        .to_owned();
        Self {
            state,
            reason: v.reason,
            min_host_version: v.min_host_version,
            min_client_version: v.min_client_version,
            missing_contracts: v.missing_contracts,
            hard_blocked: v.hard_blocked,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MarketPluginResolutionDto {
    #[ts(
        type = "'installable' | 'upgrade_required' | 'update_requires_upgrade' | 'unsupported_or_unknown'"
    )]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub latest_installable_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub latest_visible_requires_upgrade_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<String>>", optional)]
    pub missing_contracts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reason: Option<String>,
}

impl From<MarketPluginResolution> for MarketPluginResolutionDto {
    fn from(r: MarketPluginResolution) -> Self {
        let status = match r.status {
            MarketResolutionStatus::Installable => "installable",
            MarketResolutionStatus::UpgradeRequired => "upgrade_required",
            MarketResolutionStatus::UpdateRequiresUpgrade => "update_requires_upgrade",
            MarketResolutionStatus::UnsupportedOrUnknown => "unsupported_or_unknown",
        }
        .to_owned();
        Self {
            status,
            latest_installable_version: r.latest_installable_version,
            latest_visible_requires_upgrade_version: r.latest_visible_requires_upgrade_version,
            min_host_version: r.min_host_version,
            min_client_version: r.min_client_version,
            missing_contracts: r.missing_contracts,
            reason: r.reason,
        }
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
    pub install_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub signer_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sha256: Option<String>,
    pub version: String,
    #[serde(default)]
    pub prerelease: bool,
    pub engine_range: Option<String>,
    pub published_at: Option<String>,
    pub download_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub visibility: Option<ResolvedVersionCompatibilityDto>,
}

impl From<MarketVersionEntry> for MarketVersionDto {
    fn from(v: MarketVersionEntry) -> Self {
        Self {
            install_spec: v.install_spec,
            signer_key_id: v.signer_key_id,
            sha256: v.sha256,
            version: v.version,
            prerelease: v.prerelease,
            engine_range: v.engine_range,
            published_at: v.published_at,
            download_url: v.download_url,
            visibility: v.visibility.map(Into::into),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub resolution: Option<MarketPluginResolutionDto>,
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
            resolution: s.resolution.map(Into::into),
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
        MarketIndexKind::LocalDir => "local_dir",
        MarketIndexKind::DshV1 => "dsh_v1",
        MarketIndexKind::DshHubApi => "dsh_hub_api",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct BootstrapStateDto {
    pub completed: bool,
    pub status: String,
    pub requested_plugins: Vec<String>,
    pub installed_plugins: Vec<String>,
    pub failed_plugins: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub current_plugin: Option<String>,
    #[ts(type = "number")]
    pub updated_at_ms: i64,
}

impl From<agistack_plugins::BootstrapState> for BootstrapStateDto {
    fn from(s: agistack_plugins::BootstrapState) -> Self {
        let status = match s.status {
            agistack_plugins::BootstrapStatus::Idle => "idle",
            agistack_plugins::BootstrapStatus::Running => "running",
            agistack_plugins::BootstrapStatus::Completed => "completed",
            agistack_plugins::BootstrapStatus::Failed => "failed",
        }
        .to_string();
        Self {
            completed: s.completed,
            status,
            requested_plugins: s.requested_plugins,
            installed_plugins: s.installed_plugins,
            failed_plugins: s.failed_plugins,
            current_plugin: s.current_plugin,
            updated_at_ms: s.updated_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MarketPackSummaryDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub plugin_ids: Vec<String>,
    pub installed_count: usize,
    pub total_count: usize,
}

impl From<agistack_plugins::MarketPackSummary> for MarketPackSummaryDto {
    fn from(p: agistack_plugins::MarketPackSummary) -> Self {
        Self {
            id: p.id,
            name: p.name,
            description: p.description,
            category: p.category,
            plugin_ids: p.plugin_ids,
            installed_count: p.installed_count,
            total_count: p.total_count,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct InstallPlanStepDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub permissions_optional: Option<Vec<String>>,
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub runtime_kind: String,
    pub already_installed: bool,
    pub required_by: Vec<String>,
    pub permissions: Vec<String>,
    pub official: bool,
}

impl From<agistack_plugins::InstallPlanStep> for InstallPlanStepDto {
    fn from(s: agistack_plugins::InstallPlanStep) -> Self {
        Self {
            plugin_id: s.plugin_id,
            name: s.name,
            version: s.version,
            runtime_kind: s.runtime_kind,
            already_installed: s.already_installed,
            required_by: s.required_by,
            permissions: s.permissions,
            permissions_optional: Some(s.permissions_optional),
            official: s.official,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct InstallPlanDto {
    pub plan_sha256: String,
    pub requested: Vec<String>,
    pub steps: Vec<InstallPlanStepDto>,
    pub unresolved: Vec<String>,
    pub to_install_count: usize,
}

impl From<agistack_plugins::InstallPlan> for InstallPlanDto {
    fn from(p: agistack_plugins::InstallPlan) -> Self {
        Self {
            plan_sha256: p.plan_sha256,
            requested: p.requested,
            steps: p.steps.into_iter().map(Into::into).collect(),
            unresolved: p.unresolved,
            to_install_count: p.to_install_count,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginInstallPlanRequest {
    pub specs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginBatchInstallRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub notification_grants: Option<Vec<String>>,
    pub plan_sha256: String,
    pub specs: Vec<String>,
    #[serde(default)]
    pub accept_risk: bool,
    #[serde(default)]
    pub accept_compat_exception: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginBatchInstallResponseDto {
    pub requested: Vec<String>,
    pub enqueued_tasks: Vec<super::PluginTaskDto>,
    pub skipped_already_installed: Vec<String>,
    pub unresolved: Vec<String>,
}

impl From<agistack_plugins::BatchInstallResult> for PluginBatchInstallResponseDto {
    fn from(r: agistack_plugins::BatchInstallResult) -> Self {
        Self {
            requested: r.requested,
            enqueued_tasks: r.enqueued_tasks.into_iter().map(Into::into).collect(),
            skipped_already_installed: r.skipped_already_installed,
            unresolved: r.unresolved,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginReleaseDto {
    pub revision: String,
    pub artifact: String,
    pub previous_artifact: Option<String>,
    pub unavailable_optional: Vec<String>,
}

impl From<agistack_plugins::fiber_bridge::PluginReleaseView> for PluginReleaseDto {
    fn from(v: agistack_plugins::fiber_bridge::PluginReleaseView) -> Self {
        Self {
            revision: v.revision.to_string(),
            artifact: v.artifact,
            previous_artifact: v.previous_artifact,
            unavailable_optional: v.unavailable_optional,
        }
    }
}
