//! Contract-Aware Market Index v2 (`/v2/index.json`) generation, parsing, and
//! signed host-compatibility baseline policy (`market/host-compatibility.json`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::read_file;
use crate::compat_resolver::{HostReleaseBaseline, MarketVersionContracts};
use crate::market::MarketPluginSummary;
use crate::market_parsers::parse_dsh_v1_index;

const MAX_POLICY_BYTES: usize = 1024 * 1024;

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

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
    pub legacy_v1_allowed_versions: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub legacy_v1_upgrade_notes: BTreeMap<String, BTreeMap<String, String>>,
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
        for (plugin_id, allowed) in &policy.legacy_v1_allowed_versions {
            if !policy.legacy_v1_caps.contains_key(plugin_id) {
                return Err(format!(
                    "legacy_v1_allowed_versions for '{plugin_id}' requires a matching legacy_v1_caps entry"
                ));
            }
            if allowed.is_empty() {
                return Err(format!(
                    "legacy_v1_allowed_versions for '{plugin_id}' must not be empty"
                ));
            }
        }
        for plugin_id in policy.legacy_v1_upgrade_notes.keys() {
            if !policy.legacy_v1_caps.contains_key(plugin_id) {
                return Err(format!(
                    "legacy_v1_upgrade_notes for '{plugin_id}' requires a matching legacy_v1_caps entry"
                ));
            }
        }
        policy.validate_package_overrides()?;
        Ok(policy)
    }

    pub fn validate_package_overrides(&self) -> Result<(), String> {
        let known_baselines: BTreeSet<&str> = self
            .host_releases
            .iter()
            .map(|r| r.id.as_str())
            .filter(|id| !id.is_empty())
            .collect();
        for (key, ov) in &self.package_overrides {
            let Some((plugin_id, version)) = key.split_once('@') else {
                return Err(format!(
                    "invalid compatibility policy override key '{key}' (expected '<plugin_id>@<version>' or '<plugin_id>@*')"
                ));
            };
            if plugin_id.trim().is_empty() || version.trim().is_empty() {
                return Err(format!(
                    "invalid compatibility policy override key '{key}' (expected '<plugin_id>@<version>' or '<plugin_id>@*')"
                ));
            }
            let is_wildcard = version == "*";
            if is_wildcard && !ov.verified_baselines.is_empty() {
                return Err(format!(
                    "wildcard compatibility policy override '{key}' must not declare verified_baselines (receipts must bind an exact version and expected_sha256)"
                ));
            }
            if is_wildcard && ov.expected_sha256.is_some() {
                return Err(format!(
                    "wildcard compatibility policy override '{key}' must not declare expected_sha256"
                ));
            }
            if let Some(expected) = ov.expected_sha256.as_deref() {
                if !is_valid_sha256_hex(expected) {
                    return Err(format!(
                        "compatibility policy override '{key}' has invalid expected_sha256 '{expected}' (expected 64 hex chars)"
                    ));
                }
            }
            if !ov.verified_baselines.is_empty() {
                if ov.expected_sha256.is_none() {
                    return Err(format!(
                        "compatibility policy override '{key}' declares verified_baselines without pinning immutable expected_sha256"
                    ));
                }
                for baseline_id in &ov.verified_baselines {
                    if !known_baselines.contains(baseline_id.as_str()) {
                        return Err(format!(
                            "compatibility policy override '{key}' references unknown verified_baselines '{baseline_id}' not in host_releases"
                        ));
                    }
                }
            }
            for (svc, range) in &ov.service_contracts {
                let trimmed = range.trim();
                if trimmed.is_empty() || semver::VersionReq::parse(trimmed).is_err() {
                    return Err(format!(
                        "compatibility policy override '{key}' declares invalid service_contracts.{svc} range '{range}'"
                    ));
                }
            }
            if let Some(min_host) = ov.min_host_version.as_deref() {
                if semver::Version::parse(min_host.trim()).is_err() {
                    return Err(format!(
                        "compatibility policy override '{key}' declares invalid min_host_version '{min_host}'"
                    ));
                }
            }
            if let Some(min_client) = ov.min_client_version.as_deref() {
                if semver::Version::parse(min_client.trim()).is_err() {
                    return Err(format!(
                        "compatibility policy override '{key}' declares invalid min_client_version '{min_client}'"
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn apply_to_contracts(
        &self,
        plugin_id: &str,
        version: &str,
        sha256: &str,
        contracts: &mut MarketVersionContracts,
    ) -> Result<(), String> {
        self.validate_package_overrides()?;
        let wildcard_key = format!("{plugin_id}@*");
        let exact_key = format!("{plugin_id}@{version}");
        let wildcard_ov = self.package_overrides.get(&wildcard_key);
        let exact_ov = self.package_overrides.get(&exact_key);

        if let Some(ov) = exact_ov {
            if let Some(expected) = ov.expected_sha256.as_deref() {
                if !expected.eq_ignore_ascii_case(sha256) {
                    return Err(format!(
                        "compatibility policy override '{exact_key}' sha256 mismatch (expected {expected}, got {sha256})"
                    ));
                }
            }
            // Exact <id>@<version> overrides must never silently disagree with explicit manifest declarations.
            for (svc, range) in &ov.service_contracts {
                let exact_range = range.trim();
                if exact_range.is_empty() {
                    continue;
                }
                if let Some(manifest_range) = contracts.service_contracts.get(svc) {
                    if manifest_range.trim() != exact_range {
                        return Err(format!(
                            "compatibility policy override conflict for '{exact_key}' service_contracts.{svc}: manifest declares '{manifest_range}', exact policy override declares '{exact_range}'"
                        ));
                    }
                } else {
                    contracts
                        .service_contracts
                        .insert(svc.clone(), exact_range.to_owned());
                }
            }
        }

        // Wildcard <id>@* provides defaults strictly below manifest and exact <id>@<version> (`manifest > exact > wildcard`).
        if let Some(ov) = wildcard_ov {
            for (svc, range) in &ov.service_contracts {
                let wc_range = range.trim();
                if wc_range.is_empty() {
                    continue;
                }
                contracts
                    .service_contracts
                    .entry(svc.clone())
                    .or_insert_with(|| wc_range.to_owned());
            }
        }

        if contracts.profiles.is_empty() {
            if let Some(ov) = exact_ov.filter(|o| !o.profiles.is_empty()) {
                contracts.profiles = ov.profiles.clone();
            } else if let Some(ov) = wildcard_ov.filter(|o| !o.profiles.is_empty()) {
                contracts.profiles = ov.profiles.clone();
            }
        }

        for ov in [wildcard_ov, exact_ov].into_iter().flatten() {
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
        }

        // Verification receipts come strictly from digest-pinned exact overrides, never wildcards.
        if let Some(ov) = exact_ov {
            for baseline in &ov.verified_baselines {
                if !contracts.verified_baselines.iter().any(|b| b == baseline) {
                    contracts.verified_baselines.push(baseline.clone());
                }
            }
        }
        Ok(())
    }

    /// Filter Legacy v1 `versions[]` for a capped plugin so frozen 0.2.0 clients
    /// see only verified compatible releases (never exposing upgrade-gated
    /// versions such as 0.4.0 in Details or Installed-tab update pickers).
    pub(super) fn filter_legacy_v1_versions(
        &self,
        plugin_id: &str,
        cap_ver: &semver::Version,
        all_versions: &BTreeMap<semver::Version, Value>,
    ) -> Result<Vec<Value>, String> {
        let filtered: Vec<Value> = if let Some(allowed) =
            self.legacy_v1_allowed_versions.get(plugin_id)
        {
            let mut allowed_set = BTreeSet::new();
            for raw in allowed {
                let parsed = semver::Version::parse(raw).map_err(|_| {
                    format!("invalid legacy_v1_allowed_versions entry '{raw}' for {plugin_id}")
                })?;
                if &parsed > cap_ver {
                    return Err(format!(
                        "legacy_v1_allowed_versions entry {plugin_id}@{raw} exceeds legacy_v1_caps {cap_ver}"
                    ));
                }
                if !all_versions.contains_key(&parsed) {
                    return Err(format!(
                        "legacy_v1_allowed_versions requires {plugin_id}@{raw}, which is missing from verified releases"
                    ));
                }
                allowed_set.insert(parsed);
            }
            if !allowed_set.contains(cap_ver) {
                return Err(format!(
                    "legacy_v1_allowed_versions for {plugin_id} must include legacy_v1_caps version {cap_ver}"
                ));
            }
            all_versions
                .iter()
                .rev()
                .filter(|(ver, _)| allowed_set.contains(*ver))
                .map(|(_, desc)| desc.clone())
                .collect()
        } else {
            all_versions
                .iter()
                .rev()
                .filter(|(ver, desc)| {
                    if *ver > cap_ver {
                        return false;
                    }
                    if *ver == cap_ver {
                        return true;
                    }
                    let has_upgrade_gate = desc
                        .get("contracts")
                        .and_then(Value::as_object)
                        .is_some_and(|c| {
                            c.get("min_host_version").and_then(Value::as_str).is_some()
                                || c.get("min_client_version")
                                    .and_then(Value::as_str)
                                    .is_some()
                        });
                    !has_upgrade_gate
                })
                .map(|(_, desc)| desc.clone())
                .collect()
        };
        if filtered.is_empty() {
            return Err(format!(
                "legacy v1 filter removed all versions for {plugin_id} (cap {cap_ver})"
            ));
        }
        Ok(filtered)
    }

    /// Append optional localized plain-text upgrade guidance to Legacy v1 summary
    /// metadata ONLY when newer upgrade-gated releases exist above `cap_ver`.
    /// Never mutates `.agipkg` manifests or v2 index entries.
    pub(super) fn apply_legacy_v1_upgrade_note(
        &self,
        plugin_id: &str,
        cap_ver: &semver::Version,
        all_versions: &BTreeMap<semver::Version, Value>,
        v1_value: &mut Value,
    ) {
        if !all_versions.keys().any(|ver| ver > cap_ver) {
            return;
        }
        let Some(notes) = self.legacy_v1_upgrade_notes.get(plugin_id) else {
            return;
        };
        let base_desc = v1_value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if let Some(en_note) = notes.get("en").map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let combined = if base_desc.is_empty() {
                en_note.to_owned()
            } else {
                format!("{base_desc} {en_note}")
            };
            v1_value["description"] = Value::String(combined);
        }
        if let Some(obj) = v1_value.as_object_mut() {
            let locales = obj.entry("locales").or_insert_with(|| json!({}));
            if let Some(locale_map) = locales.as_object_mut() {
                for (lang, raw_note) in notes {
                    let note = raw_note.trim();
                    if note.is_empty() {
                        continue;
                    }
                    if let Some(meta) = locale_map.get_mut(lang).and_then(Value::as_object_mut) {
                        let cur = meta
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or(&base_desc)
                            .trim();
                        let combined = if cur.is_empty() {
                            note.to_owned()
                        } else {
                            format!("{cur} {note}")
                        };
                        meta.insert("description".into(), Value::String(combined));
                    } else {
                        let combined = if base_desc.is_empty() {
                            note.to_owned()
                        } else {
                            format!("{base_desc} {note}")
                        };
                        locale_map.insert(lang.clone(), json!({ "description": combined }));
                    }
                }
            }
        }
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
    if let Some(raw_ver) = obj.get("version") {
        if raw_ver.as_u64() != Some(2) {
            return Err(format!(
                "$.version: unsupported v2 index version {raw_ver}, expected 2"
            ));
        }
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
/// index (`schema_version == 2` / `version == 2`). Rejects any unknown or
/// non-integer `schema_version` fail-closed.
pub fn parse_market_index_any(
    payload: &Value,
    index_id: &str,
    base_url: &str,
) -> Result<(Vec<MarketPluginSummary>, Vec<HostReleaseBaseline>), String> {
    if let Some(raw_schema) = payload.get("schema_version") {
        let Some(schema_ver) = raw_schema.as_u64() else {
            return Err(format!(
                "$.schema_version: unsupported index schema_version {raw_schema}, expected integer 1 or 2"
            ));
        };
        return match schema_ver {
            2 => parse_market_index_v2(payload, index_id, base_url),
            1 => {
                let host_releases = match payload.get("host_releases") {
                    Some(raw) => serde_json::from_value::<Vec<HostReleaseBaseline>>(raw.clone())
                        .map_err(|e| {
                            format!("$.host_releases: invalid host baseline array: {e}")
                        })?,
                    None => Vec::new(),
                };
                let items = parse_dsh_v1_index(payload, index_id, base_url)?;
                Ok((items, host_releases))
            }
            other => Err(format!(
                "$.schema_version: unsupported index schema_version {other}, expected 1 or 2"
            )),
        };
    }

    if payload.get("version").and_then(Value::as_u64) == Some(2) {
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
