//! Contract-Aware Market Index v2 (`/v2/index.json`) generation, parsing, and
//! signed host-compatibility baseline policy (`market/host-compatibility.json`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::read_file;
use crate::compat_resolver::{HostReleaseBaseline, MarketVersionContracts};
use crate::market::MarketPluginSummary;
use crate::market_parsers::parse_dsh_v1_index;

const MAX_POLICY_BYTES: usize = 1024 * 1024;

/// Additive metadata annotation for immutable historical `.agipkg` releases
/// that predate explicit `[compatibility.service_contracts]` declarations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageContractOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service_contracts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_baselines: Vec<String>,
}

/// Repository-checked compatibility matrix driving dual v1/v2 index generation
/// without mutating or re-signing any immutable `.agipkg` archive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostCompatibilityPolicy {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_v1_client_note: Option<String>,
    #[serde(default)]
    pub host_releases: Vec<HostReleaseBaseline>,
    #[serde(default)]
    pub legacy_v1_caps: BTreeMap<String, String>,
    #[serde(default)]
    pub package_overrides: BTreeMap<String, PackageContractOverride>,
}

impl HostCompatibilityPolicy {
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = read_file(path, MAX_POLICY_BYTES)?;
        let policy: Self = serde_json::from_slice(&bytes)
            .map_err(|e| format!("invalid compatibility policy {}: {e}", path.display()))?;
        if policy.schema_version != 1 {
            return Err(format!(
                "unsupported compatibility policy schema_version {}, expected 1",
                policy.schema_version
            ));
        }
        Ok(policy)
    }

    pub fn apply_to_contracts(
        &self,
        plugin_id: &str,
        version: &str,
        sha256: &str,
        contracts: &mut MarketVersionContracts,
    ) -> Result<(), String> {
        let wildcard_key = format!("{plugin_id}@*");
        let exact_key = format!("{plugin_id}@{version}");
        for key in [wildcard_key, exact_key] {
            let Some(ov) = self.package_overrides.get(&key) else {
                continue;
            };
            if let Some(expected) = ov.expected_sha256.as_deref() {
                if !expected.eq_ignore_ascii_case(sha256) {
                    return Err(format!(
                        "compatibility policy override '{key}' sha256 mismatch (expected {expected}, got {sha256})"
                    ));
                }
            }
            for (svc, range) in &ov.service_contracts {
                contracts
                    .service_contracts
                    .entry(svc.clone())
                    .or_insert_with(|| range.clone());
            }
            if contracts.profiles.is_empty() && !ov.profiles.is_empty() {
                contracts.profiles = ov.profiles.clone();
            }
            for cap in &ov.required_capabilities {
                if !contracts.required_capabilities.iter().any(|c| c == cap) {
                    contracts.required_capabilities.push(cap.clone());
                }
            }
            if ov.min_host_version.is_some() {
                contracts.min_host_version = ov.min_host_version.clone();
            }
            if ov.min_client_version.is_some() {
                contracts.min_client_version = ov.min_client_version.clone();
            }
            for baseline in &ov.verified_baselines {
                if !contracts.verified_baselines.iter().any(|b| b == baseline) {
                    contracts.verified_baselines.push(baseline.clone());
                }
            }
        }
        Ok(())
    }
}

/// Build the Contract-Aware v2 signed market index document (`/v2/index.json`).
pub(super) fn build_v2_index_document(
    title: &str,
    generated_at: &str,
    host_releases: &[HostReleaseBaseline],
    packages: Vec<Value>,
) -> Value {
    json!({
        "schema_version": 2,
        "version": 2,
        "title": title,
        "generated_at": generated_at,
        "host_releases": host_releases,
        "packages": packages,
    })
}

/// Parse a Contract-Aware v2 market index document (`schema_version == 2`),
/// extracting both normalized plugin summaries and published host baselines.
pub fn parse_market_index_v2(
    payload: &Value,
    index_id: &str,
    base_url: &str,
) -> Result<(Vec<MarketPluginSummary>, Vec<HostReleaseBaseline>), String> {
    let obj = payload
        .as_object()
        .ok_or_else(|| "$: expected JSON object for Market Index v2".to_string())?;
    let schema_ver = obj
        .get("schema_version")
        .or_else(|| obj.get("version"))
        .and_then(Value::as_u64)
        .ok_or_else(|| "$.schema_version: missing integer version".to_string())?;
    if schema_ver != 2 {
        return Err(format!(
            "$.schema_version: unsupported v2 index format {schema_ver}, expected 2"
        ));
    }
    let host_releases: Vec<HostReleaseBaseline> = match obj.get("host_releases") {
        Some(raw) => serde_json::from_value(raw.clone())
            .map_err(|e| format!("$.host_releases: invalid host baseline array: {e}"))?,
        None => Vec::new(),
    };
    let mut normalized = payload.clone();
    if let Some(map) = normalized.as_object_mut() {
        map.insert("version".into(), Value::from(1));
    }
    let items = parse_dsh_v1_index(&normalized, index_id, base_url)?;
    Ok((items, host_releases))
}

/// Parse either a Legacy v1 DSH index (`version == 1`) or a Contract-Aware v2
/// index (`schema_version == 2` / `version == 2`).
pub fn parse_market_index_any(
    payload: &Value,
    index_id: &str,
    base_url: &str,
) -> Result<(Vec<MarketPluginSummary>, Vec<HostReleaseBaseline>), String> {
    let schema_ver = payload
        .get("schema_version")
        .or_else(|| payload.get("version"))
        .and_then(Value::as_u64);
    if schema_ver == Some(2) {
        parse_market_index_v2(payload, index_id, base_url)
    } else {
        let host_releases = match payload.get("host_releases") {
            Some(raw) => serde_json::from_value::<Vec<HostReleaseBaseline>>(raw.clone())
                .map_err(|e| format!("$.host_releases: invalid host baseline array: {e}"))?,
            None => Vec::new(),
        };
        let items = parse_dsh_v1_index(payload, index_id, base_url)?;
        Ok((items, host_releases))
    }
}
