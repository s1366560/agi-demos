//! Three-state market visibility & contract compatibility resolver.
//!
//! Separates display projection (`latest_installable`,
//! `latest_visible_requires_upgrade`, `unsupported_or_unknown`) from
//! authoritative Host install verification while deriving both from the same
//! independent contract primitives (`host_api`, `schema_version`,
//! `service_contracts`, canonical `contract_fingerprint`, `profiles`,
//! `required_capabilities`, and 6-platform MCP `program_targets`).

use std::collections::{BTreeMap, BTreeSet};

use agistack_runtime::{
    authorization_contract_fingerprint, contract_version_satisfies, CompatibilityContracts,
    HostCapabilitiesSnapshot, PluginManifestV2, PluginRuntimeKind,
};
use serde::{Deserialize, Serialize};

use crate::compat::SemVer;
use crate::market::{MarketPluginSummary, MarketVersionEntry};

/// Canonical `<os>-<arch>` host target identifier matching `program.rs`
/// (e.g. `macos-aarch64`, `linux-x86_64`, `windows-aarch64`).
pub fn current_host_os_arch() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Published Client/Host release baseline embedded in v2 signed market indexes
/// and `market/host-compatibility.json` for accurate minimum-client derivation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostReleaseBaseline {
    pub id: String,
    pub host_version: String,
    pub client_version: String,
    pub host_api: String,
    pub max_schema_version: String,
    #[serde(default = "default_stable_channel")]
    pub channel: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub service_contracts: BTreeMap<String, Vec<String>>,
}

fn default_stable_channel() -> String {
    "stable".to_owned()
}

/// Structured contract requirements for one immutable plugin release version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketVersionContracts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_execution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_api: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service_contracts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service_fingerprints: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub program_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_common_program_target: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_baselines: Vec<String>,
}

/// Per-version visibility classification for the running Client/Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionVisibilityState {
    Installable,
    RequiresUpgrade,
    UnsupportedOrUnknown,
}

/// Detailed resolution outcome for a single version entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedVersionCompatibility {
    pub state: VersionVisibilityState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_contracts: Vec<String>,
    #[serde(default)]
    pub hard_blocked: bool,
}

/// Plugin-level three-state market action classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketResolutionStatus {
    Installable,
    UpgradeRequired,
    UpdateRequiresUpgrade,
    UnsupportedOrUnknown,
}

/// Summary of the best installable version and any newer upgrade-gated version
/// for a plugin on the current Client/Host, profile, platform, and channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketPluginResolution {
    pub status: MarketResolutionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_installable_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_visible_requires_upgrade_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_contracts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Extract structured [`MarketVersionContracts`] directly from a verified
/// package manifest and its parsed [`CompatibilityContracts`].
pub fn extract_version_contracts_from_manifest(
    manifest: &PluginManifestV2,
    compat: &CompatibilityContracts,
) -> MarketVersionContracts {
    let mut service_fingerprints = BTreeMap::new();
    if let Ok(Some(service)) = agistack_runtime::scoped_api::service::service_name(manifest) {
        service_fingerprints.insert(
            service.to_owned(),
            authorization_contract_fingerprint(manifest),
        );
    }

    let mut required_capabilities = compat.required_capabilities.clone();
    if manifest.runtime.is_process()
        && !required_capabilities
            .iter()
            .any(|cap| cap == "execution:process")
    {
        required_capabilities.push("execution:process".to_owned());
    }

    let mut program_targets = BTreeSet::new();
    let mut no_common_program_target = false;
    if manifest.runtime.kind == PluginRuntimeKind::Mcp && manifest.runtime.parallel {
        let mut intersection: Option<BTreeSet<String>> = None;
        for server in &manifest.runtime.mcp_servers {
            let Some(variants) = server.get("program_variants").and_then(|v| v.as_object()) else {
                continue;
            };
            let keys: BTreeSet<String> = variants.keys().cloned().collect();
            intersection = Some(match intersection {
                Some(prev) => prev.intersection(&keys).cloned().collect(),
                None => keys,
            });
        }
        if let Some(targets) = intersection {
            if targets.is_empty() {
                no_common_program_target = true;
            } else {
                program_targets = targets;
            }
        }
    }

    MarketVersionContracts {
        schema_version: Some(manifest.schema_version.clone()),
        runtime_execution: Some(if manifest.runtime.is_process() {
            "process".to_owned()
        } else {
            "in_process".to_owned()
        }),
        host_api: manifest.compatibility.host_api.clone(),
        service_contracts: compat.service_contracts.clone(),
        service_fingerprints,
        required_capabilities,
        platforms: manifest.compatibility.platforms.clone(),
        profiles: compat.profiles.clone(),
        program_targets: program_targets.into_iter().collect(),
        no_common_program_target,
        min_host_version: None,
        min_client_version: None,
        verified_baselines: Vec::new(),
    }
}

/// Resolve per-version and plugin-level visibility for `item` against the
/// running Host capabilities snapshot, published host baselines, and channel.
pub fn resolve_market_item(
    item: &MarketPluginSummary,
    host: &HostCapabilitiesSnapshot,
    host_releases: &[HostReleaseBaseline],
    channel: &str,
) -> (MarketPluginResolution, Vec<ResolvedVersionCompatibility>) {
    let per_version: Vec<ResolvedVersionCompatibility> = item
        .versions
        .iter()
        .map(|entry| evaluate_version_entry(entry, item, host, host_releases, channel))
        .collect();

    let installed_is_prerelease = item
        .installed_version
        .as_deref()
        .is_some_and(|v| v.contains('-'));
    let has_any_stable = item.versions.iter().any(|v| !v.prerelease);
    let allow_prerelease = channel.eq_ignore_ascii_case("beta")
        || channel.eq_ignore_ascii_case("prerelease")
        || installed_is_prerelease
        || !has_any_stable;
    let channel_allows = |entry: &MarketVersionEntry| allow_prerelease || !entry.prerelease;

    let mut latest_installable: Option<(SemVer, &str)> = None;
    let mut latest_upgrade: Option<(SemVer, &str, &ResolvedVersionCompatibility)> = None;
    let mut first_unsupported_reason: Option<String> = None;

    for (entry, vis) in item.versions.iter().zip(per_version.iter()) {
        if !channel_allows(entry) {
            continue;
        }
        let Ok(sv) = SemVer::parse(&entry.version) else {
            continue;
        };
        match vis.state {
            VersionVisibilityState::Installable => {
                if latest_installable
                    .as_ref()
                    .is_none_or(|(best, _)| sv > *best)
                {
                    latest_installable = Some((sv, entry.version.as_str()));
                }
            }
            VersionVisibilityState::RequiresUpgrade => {
                if latest_upgrade
                    .as_ref()
                    .is_none_or(|(best, _, _)| sv > *best)
                {
                    latest_upgrade = Some((sv, entry.version.as_str(), vis));
                }
            }
            VersionVisibilityState::UnsupportedOrUnknown => {
                if first_unsupported_reason.is_none() {
                    first_unsupported_reason.clone_from(&vis.reason);
                }
            }
        }
    }

    let installed_sv = item
        .installed_version
        .as_deref()
        .and_then(|v| SemVer::parse(v).ok());

    // Only surface `latest_visible_requires_upgrade_version` when it is strictly
    // newer than both `latest_installable_version` and any `installed_version`.
    let effective_upgrade = latest_upgrade.filter(|(up_sv, _, _)| {
        let newer_than_installable = latest_installable
            .as_ref()
            .is_none_or(|(inst_sv, _)| up_sv > inst_sv);
        let newer_than_installed = installed_sv.as_ref().is_none_or(|cur_sv| up_sv > cur_sv);
        newer_than_installable && newer_than_installed
    });

    let latest_installable_version = latest_installable.as_ref().map(|(_, v)| (*v).to_owned());
    let latest_visible_requires_upgrade_version =
        effective_upgrade.as_ref().map(|(_, v, _)| (*v).to_owned());

    let (status, min_host_version, min_client_version, missing_contracts, reason) =
        if let Some(cur_sv) = installed_sv {
            if latest_installable
                .as_ref()
                .is_some_and(|(inst_sv, _)| inst_sv > &cur_sv)
            {
                let (min_h, min_c, missing, rsn) = effective_upgrade
                    .map(|(_, _, vis)| {
                        (
                            vis.min_host_version.clone(),
                            vis.min_client_version.clone(),
                            vis.missing_contracts.clone(),
                            vis.reason.clone(),
                        )
                    })
                    .unwrap_or_default();
                (
                    MarketResolutionStatus::Installable,
                    min_h,
                    min_c,
                    missing,
                    rsn,
                )
            } else if let Some((_, _, vis)) = effective_upgrade {
                (
                    MarketResolutionStatus::UpdateRequiresUpgrade,
                    vis.min_host_version.clone(),
                    vis.min_client_version.clone(),
                    vis.missing_contracts.clone(),
                    vis.reason.clone(),
                )
            } else if latest_installable.is_some() {
                (
                    MarketResolutionStatus::Installable,
                    None,
                    None,
                    Vec::new(),
                    None,
                )
            } else {
                (
                    MarketResolutionStatus::UnsupportedOrUnknown,
                    None,
                    None,
                    Vec::new(),
                    first_unsupported_reason,
                )
            }
        } else if latest_installable.is_some() {
            let (min_h, min_c, missing, rsn) = effective_upgrade
                .map(|(_, _, vis)| {
                    (
                        vis.min_host_version.clone(),
                        vis.min_client_version.clone(),
                        vis.missing_contracts.clone(),
                        vis.reason.clone(),
                    )
                })
                .unwrap_or_default();
            (
                MarketResolutionStatus::Installable,
                min_h,
                min_c,
                missing,
                rsn,
            )
        } else if let Some((_, _, vis)) = effective_upgrade {
            (
                MarketResolutionStatus::UpgradeRequired,
                vis.min_host_version.clone(),
                vis.min_client_version.clone(),
                vis.missing_contracts.clone(),
                vis.reason.clone(),
            )
        } else {
            (
                MarketResolutionStatus::UnsupportedOrUnknown,
                None,
                None,
                Vec::new(),
                first_unsupported_reason,
            )
        };

    (
        MarketPluginResolution {
            status,
            latest_installable_version,
            latest_visible_requires_upgrade_version,
            min_host_version,
            min_client_version,
            missing_contracts,
            reason,
        },
        per_version,
    )
}

fn evaluate_version_entry(
    entry: &MarketVersionEntry,
    item: &MarketPluginSummary,
    host: &HostCapabilitiesSnapshot,
    host_releases: &[HostReleaseBaseline],
    channel: &str,
) -> ResolvedVersionCompatibility {
    let contracts = entry
        .contracts
        .clone()
        .unwrap_or_else(|| MarketVersionContracts {
            host_api: entry
                .engine_range
                .clone()
                .or_else(|| item.engine_range.clone()),
            platforms: item.platforms.clone(),
            ..Default::default()
        });

    // 1. Hard environment checks: profile, platform, and 6-platform MCP targets.
    if !contracts.profiles.is_empty()
        && !contracts
            .profiles
            .iter()
            .any(|p| p == "*" || p.eq_ignore_ascii_case(&host.profile))
    {
        return ResolvedVersionCompatibility {
            state: VersionVisibilityState::UnsupportedOrUnknown,
            reason: Some(format!(
                "supports profiles [{}], current host profile is '{}'",
                contracts.profiles.join(", "),
                host.profile
            )),
            min_host_version: None,
            min_client_version: None,
            missing_contracts: Vec::new(),
            hard_blocked: true,
        };
    }

    let host_os = host.os_arch.split('-').next().unwrap_or(&host.os_arch);
    let platforms = if contracts.platforms.is_empty() {
        &item.platforms
    } else {
        &contracts.platforms
    };
    if !platforms.is_empty()
        && !platforms.iter().any(|p| {
            let norm = p.trim().to_ascii_lowercase();
            norm == "*"
                || norm == "all"
                || norm == host.os_arch.to_ascii_lowercase()
                || norm == host_os.to_ascii_lowercase()
                || norm == host.profile.to_ascii_lowercase()
                || (norm == "web"
                    && matches!(
                        host.profile.to_ascii_lowercase().as_str(),
                        "cloud" | "desktop"
                    ))
        })
    {
        return ResolvedVersionCompatibility {
            state: VersionVisibilityState::UnsupportedOrUnknown,
            reason: Some(format!(
                "supports platforms [{}], current host is '{}/{}'",
                platforms.join(", "),
                host.os_arch,
                host.profile
            )),
            min_host_version: None,
            min_client_version: None,
            missing_contracts: Vec::new(),
            hard_blocked: true,
        };
    }

    if contracts.no_common_program_target {
        return ResolvedVersionCompatibility {
            state: VersionVisibilityState::UnsupportedOrUnknown,
            reason: Some("MCP servers declare no common supported os-arch target".into()),
            min_host_version: None,
            min_client_version: None,
            missing_contracts: Vec::new(),
            hard_blocked: true,
        };
    }

    if !contracts.program_targets.is_empty()
        && !contracts
            .program_targets
            .iter()
            .any(|target| target.eq_ignore_ascii_case(&host.os_arch))
    {
        return ResolvedVersionCompatibility {
            state: VersionVisibilityState::UnsupportedOrUnknown,
            reason: Some(format!(
                "missing signed native MCP program for target '{}' (available: [{}])",
                host.os_arch,
                contracts.program_targets.join(", ")
            )),
            min_host_version: None,
            min_client_version: None,
            missing_contracts: Vec::new(),
            hard_blocked: true,
        };
    }

    // 2. Host/Client contract checks (upgradable by installing a newer Client/Host).
    let mut missing = Vec::new();
    let mut contract_hard_block = false;

    if let Some(req_schema) = contracts.schema_version.as_deref() {
        if compare_schema_version(req_schema, &host.max_schema_version).is_gt() {
            missing.push(format!(
                "schema >= {req_schema} (current {})",
                host.max_schema_version
            ));
            contract_hard_block = true;
        }
    }

    if let Some(req_api) = contracts
        .host_api
        .as_deref()
        .or(entry.engine_range.as_deref())
    {
        match contract_version_satisfies(&host.host_api, req_api) {
            Ok(true) => {}
            Ok(false) => {
                missing.push(format!("host_api {req_api} (current {})", host.host_api));
            }
            Err(_) => {
                return ResolvedVersionCompatibility {
                    state: VersionVisibilityState::UnsupportedOrUnknown,
                    reason: Some(format!("invalid host_api constraint '{req_api}'")),
                    min_host_version: None,
                    min_client_version: None,
                    missing_contracts: Vec::new(),
                    hard_blocked: true,
                };
            }
        }
    }

    for cap in &contracts.required_capabilities {
        if !host.capabilities.iter().any(|c| c == cap) {
            missing.push(format!("capability:{cap}"));
            contract_hard_block = true;
        }
    }

    for (svc, req_range) in &contracts.service_contracts {
        if contract_version_satisfies("0.0.0", req_range).is_err() {
            return ResolvedVersionCompatibility {
                state: VersionVisibilityState::UnsupportedOrUnknown,
                reason: Some(format!(
                    "invalid host.service.{svc} contract constraint '{req_range}'"
                )),
                min_host_version: None,
                min_client_version: None,
                missing_contracts: Vec::new(),
                hard_blocked: true,
            };
        }
        let supported = host.service_contracts.get(svc);
        let expected_fp = contracts.service_fingerprints.get(svc);
        let satisfied = supported.is_some_and(|list| {
            list.iter().any(|spec| {
                contract_version_satisfies(&spec.contract_version, req_range).unwrap_or(false)
                    && expected_fp.is_none_or(|fp| fp == &spec.fingerprint)
            })
        });
        if !satisfied {
            let current_versions = supported
                .map(|list| {
                    list.iter()
                        .map(|s| s.contract_version.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "none".into());
            missing.push(format!(
                "host.service.{svc} {req_range} (current: {current_versions})"
            ));
            contract_hard_block = true;
        }
    }

    // For historical packages carrying only a service fingerprint (without
    // explicit service_contracts range), check both fingerprint parity and any
    // Host-enforced legacy version allowlist so market resolution matches
    // authoritative Host preflight.
    let base_ver = entry.version.split(['-', '+']).next().unwrap_or_default();
    for (svc, fp) in &contracts.service_fingerprints {
        if contracts.service_contracts.contains_key(svc) {
            continue;
        }
        let matching_specs: Vec<&agistack_runtime::ServiceContractSummary> = host
            .service_contracts
            .get(svc)
            .map(|list| list.iter().filter(|spec| &spec.fingerprint == fp).collect())
            .unwrap_or_default();
        if matching_specs.is_empty() {
            missing.push(format!("host.service.{svc} contract fingerprint mismatch"));
            contract_hard_block = true;
        } else if !matching_specs.iter().any(|spec| {
            spec.legacy_versions.is_empty() || spec.legacy_versions.iter().any(|v| v == base_ver)
        }) {
            return ResolvedVersionCompatibility {
                state: VersionVisibilityState::UnsupportedOrUnknown,
                reason: Some(format!(
                    "host.service.{svc} rejects undeclared legacy version '{}'",
                    entry.version
                )),
                min_host_version: None,
                min_client_version: None,
                missing_contracts: Vec::new(),
                hard_blocked: true,
            };
        }
    }

    if !missing.is_empty() {
        let (derived_host, derived_client) =
            derive_min_versions(&contracts, host_releases, channel);
        let min_host_version = contracts.min_host_version.clone().or(derived_host);
        let min_client_version = contracts.min_client_version.clone().or(derived_client);
        let hard_blocked = contract_hard_block || min_client_version.is_some();
        return ResolvedVersionCompatibility {
            state: VersionVisibilityState::RequiresUpgrade,
            reason: Some(format!(
                "requires newer client/host: {}",
                missing.join("; ")
            )),
            min_host_version,
            min_client_version,
            missing_contracts: missing,
            hard_blocked,
        };
    }

    // 3. Fail-closed verified baseline check: if the signed compatibility
    // matrix explicitly enumerates `verified_baselines` and the running host
    // corresponds to a known profile-qualified (or explicitly profile-independent)
    // baseline NOT in that verified set, classify as UnsupportedOrUnknown rather
    // than inferring compatibility.
    if !contracts.verified_baselines.is_empty() {
        let current_baseline_id = format!("{}-{}", host.profile, host.host_version);
        let generic_host_id = format!("host-{}", host.host_version);
        let matches_current_host_baseline = |id: &str| {
            id == current_baseline_id || id == generic_host_id || id == host.host_version
        };
        let host_is_known_baseline = host_releases
            .iter()
            .any(|b| matches_current_host_baseline(&b.id));
        let explicitly_verified = contracts
            .verified_baselines
            .iter()
            .any(|vb| matches_current_host_baseline(vb));
        if host_is_known_baseline && !explicitly_verified {
            return ResolvedVersionCompatibility {
                state: VersionVisibilityState::UnsupportedOrUnknown,
                reason: Some(format!(
                    "release '{}' is not verified for host baseline '{}'",
                    entry.version, current_baseline_id
                )),
                min_host_version: contracts.min_host_version,
                min_client_version: contracts.min_client_version,
                missing_contracts: Vec::new(),
                hard_blocked: true,
            };
        }
    }

    ResolvedVersionCompatibility {
        state: VersionVisibilityState::Installable,
        reason: None,
        min_host_version: None,
        min_client_version: None,
        missing_contracts: Vec::new(),
        hard_blocked: false,
    }
}

fn derive_min_versions(
    contracts: &MarketVersionContracts,
    host_releases: &[HostReleaseBaseline],
    channel: &str,
) -> (Option<String>, Option<String>) {
    let mut matching: Vec<(SemVer, &HostReleaseBaseline)> = host_releases
        .iter()
        .filter(|rel| {
            channel.eq_ignore_ascii_case("beta")
                || channel.eq_ignore_ascii_case("prerelease")
                || rel.channel.eq_ignore_ascii_case("stable")
        })
        .filter(|rel| baseline_satisfies(rel, contracts))
        .filter_map(|rel| SemVer::parse(&rel.client_version).ok().map(|sv| (sv, rel)))
        .collect();
    matching.sort_by(|(a, _), (b, _)| a.cmp(b));
    match matching.first() {
        Some((_, best)) => (
            Some(best.host_version.clone()),
            Some(best.client_version.clone()),
        ),
        None => (None, None),
    }
}

fn baseline_satisfies(rel: &HostReleaseBaseline, contracts: &MarketVersionContracts) -> bool {
    if let Some(req_schema) = contracts.schema_version.as_deref() {
        if compare_schema_version(req_schema, &rel.max_schema_version).is_gt() {
            return false;
        }
    }
    if let Some(req_api) = contracts.host_api.as_deref() {
        if !contract_version_satisfies(&rel.host_api, req_api).unwrap_or(false) {
            return false;
        }
    }
    for cap in &contracts.required_capabilities {
        if !rel.capabilities.iter().any(|c| c == cap) {
            return false;
        }
    }
    for (svc, req_range) in &contracts.service_contracts {
        let ok = rel.service_contracts.get(svc).is_some_and(|versions| {
            versions
                .iter()
                .any(|v| contract_version_satisfies(v, req_range).unwrap_or(false))
        });
        if !ok {
            return false;
        }
    }
    contracts
        .service_fingerprints
        .keys()
        .all(|svc| contracts.service_contracts.contains_key(svc))
        || contracts.verified_baselines.iter().any(|b| b == &rel.id)
}

fn compare_schema_version(a: &str, b: &str) -> std::cmp::Ordering {
    fn parse_pair(raw: &str) -> (u64, u64) {
        let mut parts = raw.trim().split('.');
        let major = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        (major, minor)
    }
    parse_pair(a).cmp(&parse_pair(b))
}

pub(crate) fn compat_report_from_resolution(
    item: &MarketPluginSummary,
    resolution: &MarketPluginResolution,
    compat: &crate::manifest::CompatibilityStore,
    host: &HostCapabilitiesSnapshot,
) -> crate::manifest::CompatibilityReport {
    match resolution.status {
        MarketResolutionStatus::Installable | MarketResolutionStatus::UpdateRequiresUpgrade => {
            compat.evaluate_for_profile(
                &item.id,
                &item.version,
                item.engine_range.as_deref(),
                &item.platforms,
                Some(&host.profile),
            )
        }
        MarketResolutionStatus::UpgradeRequired | MarketResolutionStatus::UnsupportedOrUnknown => {
            crate::manifest::CompatibilityReport {
                state: crate::manifest::CompatibilityState::Incompatible,
                host_api_version: host.host_api.clone(),
                required_engine: item.engine_range.clone(),
                current_platform: format!("{}/{}", host.os_arch, host.profile),
                reason: resolution.reason.clone(),
            }
        }
    }
}
