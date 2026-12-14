//! SemVer constraint matching, compatibility evaluation, per-profile
//! `compatibility.json` exemptions, and minimal-diff `profile.patch.yaml`.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const AGISTACK_PLUGIN_API_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Normalized SemVer (`major.minor.patch[-pre]`) with total ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().trim_start_matches('v');
        let no_build = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre) = match no_build.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (no_build, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return Err(format!("invalid semver '{raw}'"));
        }
        let major = parts[0]
            .parse::<u64>()
            .map_err(|_| format!("invalid semver major in '{raw}'"))?;
        let minor = if parts.len() >= 2 {
            parts[1]
                .parse::<u64>()
                .map_err(|_| format!("invalid semver minor in '{raw}'"))?
        } else {
            0
        };
        let patch = if parts.len() == 3 {
            parts[2]
                .parse::<u64>()
                .map_err(|_| format!("invalid semver patch in '{raw}'"))?
        } else {
            0
        };
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Evaluate npm/Cargo-style SemVer ranges (`^`, `~`, `>=`, `<=`, `>`, `<`, `=`, `*`,
/// space/comma AND clauses, `||` OR clauses).
pub fn semver_matches_range(version: &str, range: &str) -> Result<bool, String> {
    let ver = SemVer::parse(version)?;
    let trimmed = range.trim();
    if trimmed.is_empty() || trimmed == "*" || trimmed.eq_ignore_ascii_case("latest") {
        return Ok(true);
    }
    for or_clause in trimmed.split("||") {
        let clause = or_clause.trim();
        if clause.is_empty() {
            continue;
        }
        let mut all_ok = true;
        for token in clause
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|t| !t.is_empty())
        {
            if !matches_single_comparator(&ver, token)? {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            return Ok(true);
        }
    }
    Ok(false)
}

fn matches_single_comparator(ver: &SemVer, comp: &str) -> Result<bool, String> {
    if comp == "*" || comp == "x" || comp == "X" {
        return Ok(true);
    }
    if let Some(rest) = comp.strip_prefix(">=") {
        return Ok(ver >= &SemVer::parse(rest)?);
    }
    if let Some(rest) = comp.strip_prefix("<=") {
        return Ok(ver <= &SemVer::parse(rest)?);
    }
    if let Some(rest) = comp.strip_prefix('>') {
        return Ok(ver > &SemVer::parse(rest)?);
    }
    if let Some(rest) = comp.strip_prefix('<') {
        return Ok(ver < &SemVer::parse(rest)?);
    }
    if let Some(rest) = comp.strip_prefix('^') {
        let base = SemVer::parse(rest)?;
        let upper = if base.major > 0 {
            SemVer {
                major: base.major + 1,
                minor: 0,
                patch: 0,
                pre: None,
            }
        } else if base.minor > 0 {
            SemVer {
                major: 0,
                minor: base.minor + 1,
                patch: 0,
                pre: None,
            }
        } else {
            SemVer {
                major: 0,
                minor: 0,
                patch: base.patch + 1,
                pre: None,
            }
        };
        return Ok(ver >= &base && ver < &upper);
    }
    if let Some(rest) = comp.strip_prefix('~') {
        let base = SemVer::parse(rest)?;
        let upper = SemVer {
            major: base.major,
            minor: base.minor + 1,
            patch: 0,
            pre: None,
        };
        return Ok(ver >= &base && ver < &upper);
    }
    let rest = comp.strip_prefix('=').unwrap_or(comp);
    Ok(ver == &SemVer::parse(rest)?)
}

/// Compatibility evaluation status for a plugin version against the running host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityState {
    Compatible,
    Exempted,
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityReport {
    pub state: CompatibilityState,
    pub host_api_version: String,
    pub required_engine: Option<String>,
    pub current_platform: String,
    pub reason: Option<String>,
}

/// Per-profile compatibility exemption persisted in `compatibility.json`.
/// Bound to exact `(plugin_id, allowed_version, host_api_version)` so neither
/// plugin nor host upgrades silently inherit an old risk acceptance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityExemption {
    pub plugin_id: String,
    pub allowed_version: String,
    #[serde(default)]
    pub host_api_version: String,
    pub reason: String,
    pub granted_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompatibilityStore {
    #[serde(default)]
    pub exemptions: BTreeMap<String, CompatibilityExemption>,
}

impl CompatibilityStore {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, body).map_err(|e| format!("write {}: {e}", path.display()))
    }

    pub fn evaluate(
        &self,
        plugin_id: &str,
        version: &str,
        engine_range: Option<&str>,
        platforms: &[String],
    ) -> CompatibilityReport {
        let current_platform = current_host_platform().to_string();
        let mut issues = Vec::new();

        if let Some(range) = engine_range {
            match semver_matches_range(AGISTACK_PLUGIN_API_VERSION, range) {
                Ok(true) => {}
                Ok(false) => issues.push(format!(
                    "requires engine '{range}', current host API is '{AGISTACK_PLUGIN_API_VERSION}'"
                )),
                Err(e) => issues.push(format!("invalid engine constraint '{range}': {e}")),
            }
        }

        if !platforms.is_empty()
            && !platforms.iter().any(|p| {
                let norm = p.trim().to_ascii_lowercase();
                norm == "*"
                    || norm == current_platform
                    || norm == "all"
                    || norm == "web"
                    || norm == "desktop"
                    || norm == "cloud"
            })
        {
            issues.push(format!(
                "supports platforms [{}], current host is '{current_platform}'",
                platforms.join(", ")
            ));
        }

        if issues.is_empty() {
            return CompatibilityReport {
                state: CompatibilityState::Compatible,
                host_api_version: AGISTACK_PLUGIN_API_VERSION.to_string(),
                required_engine: engine_range.map(str::to_string),
                current_platform,
                reason: None,
            };
        }

        let combined = issues.join("; ");
        if let Some(ex) = self.exemptions.get(plugin_id) {
            if ex.allowed_version != "*"
                && ex.allowed_version == version
                && ex.host_api_version == AGISTACK_PLUGIN_API_VERSION
            {
                return CompatibilityReport {
                    state: CompatibilityState::Exempted,
                    host_api_version: AGISTACK_PLUGIN_API_VERSION.to_string(),
                    required_engine: engine_range.map(str::to_string),
                    current_platform,
                    reason: Some(format!("exempted ({}) despite: {combined}", ex.reason)),
                };
            }
        }

        CompatibilityReport {
            state: CompatibilityState::Incompatible,
            host_api_version: AGISTACK_PLUGIN_API_VERSION.to_string(),
            required_engine: engine_range.map(str::to_string),
            current_platform,
            reason: Some(combined),
        }
    }
}

pub fn current_host_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// Minimal user departure patch persisted per profile in `profile.patch.yaml`
/// (inspired by DeepSeek Harness layered `cordis.patch.yml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginPatchOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granted_permissions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfilePatchFile {
    #[serde(default = "default_patch_version")]
    pub version: u32,
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginPatchOverride>,
}

fn default_patch_version() -> u32 {
    1
}

impl Default for ProfilePatchFile {
    fn default() -> Self {
        Self {
            version: 1,
            plugins: BTreeMap::new(),
        }
    }
}

impl ProfilePatchFile {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_yaml::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
        }
        let body = serde_yaml::to_string(self).map_err(|_| "encode profile settings")?;
        // Publish only complete snapshots in the same directory and filesystem.
        let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut file = std::fs::File::create_new(&tmp).map_err(|_| "prepare profile settings")?;
        let publish = || -> std::io::Result<()> {
            use std::io::Write;
            file.write_all(body.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, path)
        };
        if publish().is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("publish profile settings".into());
        }
        Ok(())
    }

    pub(crate) fn config_revision(&self, id: &str) -> u64 {
        self.plugins
            .get(id)
            .and_then(|v| v.config_revision)
            .unwrap_or(1)
    }

    pub fn is_enabled(&self, plugin_id: &str, default_enabled: bool) -> bool {
        self.plugins
            .get(plugin_id)
            .and_then(|o| o.enabled)
            .unwrap_or(default_enabled)
    }

    pub fn set_enabled(&mut self, plugin_id: &str, enabled: bool, default_enabled: bool) {
        let entry = self.plugins.entry(plugin_id.to_string()).or_default();
        if enabled == default_enabled {
            entry.enabled = None;
        } else {
            entry.enabled = Some(enabled);
        }
        self.prune_if_empty(plugin_id);
    }

    pub fn set_config(&mut self, plugin_id: &str, config: Value, default_config: &Value) {
        let entry = self.plugins.entry(plugin_id.to_string()).or_default();
        if &config == default_config {
            entry.config = None;
        } else {
            entry.config = Some(config);
        }
        self.prune_if_empty(plugin_id);
    }

    pub fn config_for(&self, plugin_id: &str, default_config: &Value) -> Value {
        match self.plugins.get(plugin_id).and_then(|o| o.config.as_ref()) {
            Some(saved) if default_config.is_object() && saved.is_object() => {
                let mut merged = default_config.clone();
                agistack_runtime::merge_json_overlay(&mut merged, saved);
                merged
            }
            Some(saved) => saved.clone(),
            None => default_config.clone(),
        }
    }

    pub fn set_granted_permissions(
        &mut self,
        plugin_id: &str,
        grants: Vec<String>,
        default_grants: &[String],
    ) {
        let entry = self.plugins.entry(plugin_id.to_string()).or_default();
        if grants == default_grants {
            entry.granted_permissions = None;
        } else {
            entry.granted_permissions = Some(grants);
        }
        self.prune_if_empty(plugin_id);
    }

    pub fn granted_permissions_for(
        &self,
        plugin_id: &str,
        default_grants: &[String],
    ) -> Vec<String> {
        self.plugins
            .get(plugin_id)
            .and_then(|o| o.granted_permissions.clone())
            .unwrap_or_else(|| default_grants.to_vec())
    }

    pub fn remove_plugin(&mut self, plugin_id: &str) {
        self.plugins.remove(plugin_id);
    }

    fn prune_if_empty(&mut self, plugin_id: &str) {
        let should_remove = self.plugins.get(plugin_id).is_some_and(|o| {
            o.enabled.is_none()
                && o.config.is_none()
                && o.config_revision.is_none()
                && o.granted_permissions.is_none()
                && o.source.is_none()
        });
        if should_remove {
            self.plugins.remove(plugin_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_range_evaluation_handles_caret_tilde_and_compounds() {
        assert!(semver_matches_range("0.2.0", "^0.2.0").unwrap());
        assert!(!semver_matches_range("0.3.0", "^0.2.0").unwrap());
        assert!(semver_matches_range("1.4.2", "^1.2.0").unwrap());
        assert!(!semver_matches_range("2.0.0", "^1.2.0").unwrap());
        assert!(semver_matches_range("1.2.9", "~1.2.3").unwrap());
        assert!(!semver_matches_range("1.3.0", "~1.2.3").unwrap());
        assert!(semver_matches_range("0.2.0", ">=0.1.0 <1.0.0").unwrap());
        assert!(semver_matches_range("0.2.0", ">=2.0.0 || ^0.2.0").unwrap());
        assert!(!semver_matches_range("0.2.0", ">=9.0.0").unwrap());
    }

    #[test]
    fn compatibility_store_enforces_engine_range_and_exemptions() {
        let mut store = CompatibilityStore::default();
        let r1 = store.evaluate("demo", "2.0.0", Some(">=9.0.0"), &[]);
        assert_eq!(r1.state, CompatibilityState::Incompatible);

        store.exemptions.insert(
            "demo".into(),
            CompatibilityExemption {
                plugin_id: "demo".into(),
                allowed_version: "2.0.0".into(),
                host_api_version: AGISTACK_PLUGIN_API_VERSION.to_string(),
                reason: "operator accepted risk".into(),
                granted_at_ms: 100,
            },
        );
        let r2 = store.evaluate("demo", "2.0.0", Some(">=9.0.0"), &[]);
        assert_eq!(r2.state, CompatibilityState::Exempted);

        // Mismatched host API version or wildcard version must NOT be exempted.
        store.exemptions.insert(
            "demo".into(),
            CompatibilityExemption {
                plugin_id: "demo".into(),
                allowed_version: "*".into(),
                host_api_version: AGISTACK_PLUGIN_API_VERSION.to_string(),
                reason: "wildcard attempt".into(),
                granted_at_ms: 101,
            },
        );
        assert_eq!(
            store.evaluate("demo", "2.0.0", Some(">=9.0.0"), &[]).state,
            CompatibilityState::Incompatible
        );
        store.exemptions.insert(
            "demo".into(),
            CompatibilityExemption {
                plugin_id: "demo".into(),
                allowed_version: "2.0.0".into(),
                host_api_version: "0.1.0".into(),
                reason: "stale host version".into(),
                granted_at_ms: 102,
            },
        );
        assert_eq!(
            store.evaluate("demo", "2.0.0", Some(">=9.0.0"), &[]).state,
            CompatibilityState::Incompatible
        );
    }

    #[test]
    fn profile_patch_records_only_minimal_departures_from_defaults() {
        let mut patch = ProfilePatchFile::default();
        patch.set_enabled("bundle-lsp", false, true);
        assert_eq!(patch.plugins["bundle-lsp"].enabled, Some(false));

        // Returning to default prunes the entry completely.
        patch.set_enabled("bundle-lsp", true, true);
        assert!(!patch.plugins.contains_key("bundle-lsp"));
    }
}
