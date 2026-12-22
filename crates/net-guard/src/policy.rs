//! Global network security policy configuration and process-wide live store.
//!
//! Defaults to [`GlobalNetworkPolicyConfig::unrestricted`] (no outbound network
//! restrictions beyond URL syntax, HTTP/HTTPS/WS/WSS scheme, and transport bounds).
//! The Host persists user customizations and publishes updates here live so all
//! outbound clients (LLM, MCP, built-in tools, plugin market) see changes immediately.

use std::net::IpAddr;
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};

use crate::{
    NetGuardPolicy, DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_TIMEOUT_SECS,
};
use std::time::Duration;

const MAX_HOST_RULES: usize = 256;
const MAX_HOST_PATTERN_LEN: usize = 253;

/// High-level preset mode for the global network security policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicyMode {
    /// No SSRF or host restrictions (default).
    #[default]
    Unrestricted,
    /// Fail-closed SSRF protection (blocks loopback, private, synthetic DNS, special IPs, redirects, proxy).
    Strict,
    /// User-defined combination of toggles and host allowlist/blocklist rules.
    Custom,
}

/// Serializable global network security policy configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalNetworkPolicyConfig {
    pub mode: NetworkPolicyMode,
    pub allow_loopback: bool,
    pub allow_private_ips: bool,
    pub allow_synthetic_dns: bool,
    pub allow_special_ips: bool,
    pub allow_redirects: bool,
    pub allow_system_proxy: bool,
    pub allowed_hosts: Vec<String>,
    pub blocked_hosts: Vec<String>,
    pub synthetic_dns_grants: crate::SyntheticDnsGrants,
}

impl Default for GlobalNetworkPolicyConfig {
    fn default() -> Self {
        Self::unrestricted()
    }
}

impl GlobalNetworkPolicyConfig {
    /// Default policy with no network security restrictions.
    pub fn unrestricted() -> Self {
        Self {
            mode: NetworkPolicyMode::Unrestricted,
            allow_loopback: true,
            allow_private_ips: true,
            allow_synthetic_dns: true,
            allow_special_ips: true,
            allow_redirects: true,
            allow_system_proxy: true,
            allowed_hosts: Vec::new(),
            blocked_hosts: Vec::new(),
            synthetic_dns_grants: Default::default(),
        }
    }

    /// Strict fail-closed SSRF protection preset.
    pub fn strict() -> Self {
        Self {
            mode: NetworkPolicyMode::Strict,
            allow_loopback: false,
            allow_private_ips: false,
            allow_synthetic_dns: false,
            allow_special_ips: false,
            allow_redirects: false,
            allow_system_proxy: false,
            allowed_hosts: Vec::new(),
            blocked_hosts: Vec::new(),
            synthetic_dns_grants: Default::default(),
        }
    }

    /// Normalize host patterns, enforce preset invariants, and validate all rules.
    pub fn normalize_and_validate(&mut self) -> Result<(), String> {
        match self.mode {
            NetworkPolicyMode::Unrestricted => {
                *self = Self::unrestricted();
                Ok(())
            }
            NetworkPolicyMode::Strict => {
                *self = Self::strict();
                Ok(())
            }
            NetworkPolicyMode::Custom => {
                self.synthetic_dns_grants.normalize()?;
                if !self.synthetic_dns_grants.is_empty()
                    && (self.allow_synthetic_dns || self.allow_system_proxy || self.allow_redirects)
                {
                    return Err("Scoped DNS grants require global synthetic DNS, system proxy and automatic redirects to be disabled".into());
                }
                self.allowed_hosts = normalize_host_list(&self.allowed_hosts, "allowed_hosts")?;
                self.blocked_hosts = normalize_host_list(&self.blocked_hosts, "blocked_hosts")?;
                Ok(())
            }
        }
    }

    /// Convert this global configuration into a runtime [`NetGuardPolicy`].
    pub fn to_net_guard_policy(&self) -> NetGuardPolicy {
        NetGuardPolicy {
            allow_loopback: self.allow_loopback,
            allow_private_ips: self.allow_private_ips,
            allow_synthetic_dns: self.allow_synthetic_dns,
            allow_special_ips: self.allow_special_ips,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            follow_redirects: self.allow_redirects,
            allow_system_proxy: self.allow_system_proxy,
            user_agent: None,
            synthetic_dns_host: None,
            synthetic_dns_hosts: Vec::new(),
            purpose: crate::NetworkPurpose::General,
            allowed_hosts: self.allowed_hosts.clone(),
            blocked_hosts: self.blocked_hosts.clone(),
        }
    }
}

/// Result of evaluating a candidate URL against a [`NetGuardPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyTestOutcome {
    pub allowed: bool,
    pub reason: Option<String>,
    pub resolved_addresses: Vec<String>,
}

fn global_store() -> &'static RwLock<GlobalNetworkPolicyConfig> {
    static STORE: OnceLock<RwLock<GlobalNetworkPolicyConfig>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(GlobalNetworkPolicyConfig::unrestricted()))
}

/// Read a snapshot of the active global network security policy configuration.
pub fn global_policy_config() -> GlobalNetworkPolicyConfig {
    global_store()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Publish a new global network security policy configuration for all outbound clients.
pub fn set_global_policy(mut config: GlobalNetworkPolicyConfig) {
    if config.normalize_and_validate().is_err() {
        config = GlobalNetworkPolicyConfig::strict();
    }
    let mut guard = global_store().write().unwrap_or_else(|e| e.into_inner());
    *guard = config;
}

/// Reset the global network security policy back to the unrestricted default.
pub fn reset_global_policy() {
    set_global_policy(GlobalNetworkPolicyConfig::unrestricted());
}

/// RAII guard that temporarily sets the global network policy and restores the previous
/// configuration when dropped (useful for deterministic integration tests).
pub struct ScopedGlobalPolicyGuard {
    previous: GlobalNetworkPolicyConfig,
}

impl ScopedGlobalPolicyGuard {
    pub fn install(config: GlobalNetworkPolicyConfig) -> Self {
        let previous = global_policy_config();
        set_global_policy(config);
        Self { previous }
    }
}

impl Drop for ScopedGlobalPolicyGuard {
    fn drop(&mut self) {
        set_global_policy(self.previous.clone());
    }
}

/// Run an async closure with a temporary global network security policy, serialized
/// across concurrent tests via a `tokio::sync::Mutex` so parallel tests never race.
pub async fn with_global_policy_async<F, Fut, T>(config: GlobalNetworkPolicyConfig, f: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    let _mutex_guard = LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let _policy_guard = ScopedGlobalPolicyGuard::install(config);
    f().await
}

fn normalize_host_list(raw: &[String], field: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for entry in raw {
        let trimmed = entry.trim().trim_end_matches('.').to_ascii_lowercase();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > MAX_HOST_PATTERN_LEN {
            return Err(format!(
                "{field}: host pattern '{trimmed}' exceeds {MAX_HOST_PATTERN_LEN} characters"
            ));
        }
        if !is_valid_host_pattern(&trimmed) {
            return Err(format!(
                "{field}: invalid host pattern '{trimmed}' (use exact domain, '*.domain', or IP literal)"
            ));
        }
        if !out.contains(&trimmed) {
            out.push(trimmed);
        }
        if out.len() > MAX_HOST_RULES {
            return Err(format!(
                "{field}: exceeds maximum of {MAX_HOST_RULES} entries"
            ));
        }
    }
    Ok(out)
}

fn is_valid_host_pattern(pattern: &str) -> bool {
    if pattern.is_empty()
        || pattern.contains('/')
        || pattern.contains('@')
        || pattern.chars().any(char::is_whitespace)
    {
        return false;
    }
    let stripped_brackets = pattern
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(pattern);
    if stripped_brackets.parse::<IpAddr>().is_ok() {
        return true;
    }
    let domain = pattern.strip_prefix("*.").unwrap_or(pattern);
    if domain.is_empty() || domain.contains('*') || domain.contains(':') {
        return false;
    }
    domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Match a normalized host (domain or IP string) against a normalized rule pattern.
///
/// Supports:
/// - Exact domain or IP match (`api.openai.com`, `127.0.0.1`, `::1`)
/// - Wildcard subdomain suffix (`*.example.com` matches `api.example.com` and `a.b.example.com`,
///   and also matches the apex `example.com`)
pub(crate) fn host_matches_pattern(host: &str, pattern: &str) -> bool {
    let norm_host = host
        .trim()
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let norm_pat = pattern
        .trim()
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if norm_host.is_empty() || norm_pat.is_empty() {
        return false;
    }
    if let Some(suffix) = norm_pat.strip_prefix("*.") {
        norm_host == suffix
            || (norm_host.len() > suffix.len()
                && norm_host.ends_with(suffix)
                && norm_host.as_bytes()[norm_host.len() - suffix.len() - 1] == b'.')
    } else {
        norm_host == norm_pat
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{evaluate_url_policy, validate_url_static};

    #[test]
    fn default_global_policy_is_unrestricted() {
        let cfg = GlobalNetworkPolicyConfig::default();
        assert_eq!(cfg.mode, NetworkPolicyMode::Unrestricted);
        let policy = cfg.to_net_guard_policy();
        assert!(policy.is_unrestricted());
        for url in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:8080/api",
            "http://192.168.1.50/v1",
            "http://10.0.0.1/internal",
            "http://198.18.0.97/fake",
            "http://169.254.169.254/latest/meta-data/",
            "http://metadata.google.internal/",
            "https://api.openai.com/v1",
        ] {
            assert!(
                validate_url_static(url, &policy).is_ok(),
                "unrestricted policy must allow {url}"
            );
        }
        assert!(validate_url_static("file:///etc/passwd", &policy).is_err());
    }

    #[test]
    fn custom_allowlist_and_blocklist_with_blocklist_precedence() {
        let mut cfg = GlobalNetworkPolicyConfig {
            mode: NetworkPolicyMode::Custom,
            allow_loopback: true,
            allow_private_ips: true,
            allow_synthetic_dns: true,
            allow_special_ips: true,
            allow_redirects: true,
            allow_system_proxy: true,
            allowed_hosts: vec!["*.Example.com.".into(), "127.0.0.1".into()],
            blocked_hosts: vec!["evil.example.com".into()],
            synthetic_dns_grants: Default::default(),
        };
        cfg.normalize_and_validate().unwrap();
        assert_eq!(cfg.allowed_hosts, vec!["*.example.com", "127.0.0.1"]);
        assert_eq!(cfg.blocked_hosts, vec!["evil.example.com"]);

        let policy = cfg.to_net_guard_policy();
        assert!(validate_url_static("https://api.example.com/v1", &policy).is_ok());
        assert!(validate_url_static("https://example.com/v1", &policy).is_ok());
        assert!(validate_url_static("http://127.0.0.1:11434", &policy).is_ok());
        // Blocklist overrides allowlist
        assert!(validate_url_static("https://evil.example.com/v1", &policy).is_err());
        // Non-allowlisted host denied
        assert!(validate_url_static("https://other.org/v1", &policy).is_err());
    }

    #[test]
    fn invalid_host_patterns_are_rejected() {
        let mut cfg = GlobalNetworkPolicyConfig {
            mode: NetworkPolicyMode::Custom,
            allowed_hosts: vec!["https://api.openai.com".into()],
            ..GlobalNetworkPolicyConfig::unrestricted()
        };
        assert!(cfg.normalize_and_validate().is_err());
    }

    #[tokio::test]
    async fn evaluate_url_policy_reflects_unrestricted_and_strict() {
        let unrestricted = NetGuardPolicy::unrestricted();
        let res = evaluate_url_policy("http://127.0.0.1:11434/v1", &unrestricted).await;
        assert!(res.allowed);
        assert!(res.reason.is_none());

        let strict = NetGuardPolicy::strict();
        let res_strict = evaluate_url_policy("http://127.0.0.1:11434/v1", &strict).await;
        assert!(!res_strict.allowed);
        assert!(res_strict
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("SSRF_DENIED"));
    }
}
