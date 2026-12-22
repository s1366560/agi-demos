//! `agistack-net-guard`: shared SSRF-safe HTTP and WebSocket client guard.
//!
//! Enforces strict URL scheme validation, comprehensive IPv4/IPv6/tunneling/mapped-IP
//! and cloud metadata hostname blocking, fail-closed DNS resolution with address pinning
//! (`resolve_to_addrs` + fail-closed fallback resolver), redirect blocking, proxy bypass
//! prevention (`no_proxy`), and bounded streaming response readers.

mod grants;
pub use grants::{
    dev_market_fake_dns_enabled, enable_dev_market_fake_dns, NetworkPurpose, SyntheticDnsGrants,
};

pub mod http;
pub mod ip;
pub mod policy;
pub mod ws;

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use thiserror::Error;
use url::{Host, Url};

pub use http::{
    read_response_bytes_strict, read_response_bytes_truncated, read_response_json_strict,
    read_response_text_strict, BoundedBody, ValidatedHttpClient,
};
pub use ip::{validate_hostname, validate_ip, validate_ipv4, validate_ipv6};
pub use policy::{
    global_policy_config, reset_global_policy, set_global_policy, with_global_policy_async,
    GlobalNetworkPolicyConfig, NetworkPolicyMode, PolicyTestOutcome, ScopedGlobalPolicyGuard,
};
pub use reqwest;
#[cfg(feature = "ws")]
pub use tokio_tungstenite;
pub use url;
pub use ws::connect_tcp_pinned;
#[cfg(feature = "ws")]
pub use ws::connect_ws_pinned;

pub(crate) const DEFAULT_MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const DEFAULT_TIMEOUT_SECS: u64 = 20;
pub(crate) const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;

/// Security and transport bounds applied to every outbound HTTP or WebSocket request.
#[derive(Debug, Clone)]
pub struct NetGuardPolicy {
    pub allow_loopback: bool,
    pub allow_private_ips: bool,
    pub allow_synthetic_dns: bool,
    pub allow_special_ips: bool,
    pub max_response_bytes: usize,
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub follow_redirects: bool,
    pub allow_system_proxy: bool,
    pub user_agent: Option<String>,
    /// Optional exact HTTPS host for trusted 198.18.0.0/15 DNS proxies.
    pub synthetic_dns_host: Option<String>,
    pub(crate) synthetic_dns_hosts: Vec<String>,
    pub(crate) purpose: NetworkPurpose,
    /// Optional host allowlist (empty = unrestricted; non-empty = only matching hosts allowed).
    pub allowed_hosts: Vec<String>,
    /// Optional host blocklist (checked before allowlist; matching hosts are always denied).
    pub blocked_hosts: Vec<String>,
}

impl Default for NetGuardPolicy {
    fn default() -> Self {
        Self::global()
    }
}

impl NetGuardPolicy {
    /// Build a policy from the live process-wide global network security policy.
    ///
    /// By default (unless customized by the user/Host), this is [`Self::unrestricted`].
    pub fn global() -> Self {
        global_policy_config().to_net_guard_policy()
    }

    /// Unrestricted policy: allows loopback, private IPs, synthetic DNS, special IPs,
    /// HTTP redirects, and system proxies, with no host allowlist/blocklist.
    pub fn unrestricted() -> Self {
        GlobalNetworkPolicyConfig::unrestricted().to_net_guard_policy()
    }

    /// Fail-closed strict policy: blocks loopback, RFC1918/ULA private networks,
    /// link-local/cloud metadata, CGNAT, tunneling ranges, synthetic DNS, HTTP redirects,
    /// and system proxies.
    pub fn strict() -> Self {
        Self {
            allow_loopback: false,
            allow_private_ips: false,
            allow_synthetic_dns: false,
            allow_special_ips: false,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            follow_redirects: false,
            allow_system_proxy: false,
            user_agent: None,
            synthetic_dns_host: None,
            synthetic_dns_hosts: Vec::new(),
            purpose: NetworkPurpose::General,
            allowed_hosts: Vec::new(),
            blocked_hosts: Vec::new(),
        }
    }

    /// Returns true when no SSRF, host-list, redirect, or proxy restrictions are active.
    pub fn is_unrestricted(&self) -> bool {
        self.allow_loopback
            && self.allow_private_ips
            && self.allow_synthetic_dns
            && self.allow_special_ips
            && self.follow_redirects
            && self.allow_system_proxy
            && self.allowed_hosts.is_empty()
            && self.blocked_hosts.is_empty()
    }

    pub fn with_allow_loopback(mut self, allow: bool) -> Self {
        self.allow_loopback = allow;
        self
    }

    pub fn with_allow_private_ips(mut self, allow: bool) -> Self {
        self.allow_private_ips = allow;
        self
    }

    pub fn with_allow_synthetic_dns(mut self, allow: bool) -> Self {
        self.allow_synthetic_dns = allow;
        self
    }

    pub fn with_allow_special_ips(mut self, allow: bool) -> Self {
        self.allow_special_ips = allow;
        self
    }

    pub fn with_max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_bytes = max_bytes;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    pub fn with_follow_redirects(mut self, follow: bool) -> Self {
        self.follow_redirects = follow;
        self
    }

    pub fn with_allow_system_proxy(mut self, allow: bool) -> Self {
        self.allow_system_proxy = allow;
        self
    }

    /// Accept only a complete synthetic IPv4 answer for this exact HTTPS
    /// domain. IP literals, mixed answers and other hosts retain strict checks.
    pub fn with_synthetic_dns_host(mut self, host: impl Into<String>) -> Self {
        self.synthetic_dns_host = Some(host.into());
        self
    }

    pub fn with_allowed_hosts(mut self, hosts: Vec<String>) -> Self {
        self.allowed_hosts = hosts;
        self
    }

    pub fn with_blocked_hosts(mut self, hosts: Vec<String>) -> Self {
        self.blocked_hosts = hosts;
        self
    }

    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }
}

/// Errors produced by `agistack-net-guard`.
///
/// Every SSRF policy or DNS validation rejection begins with `"SSRF_DENIED: "`.
#[derive(Debug, Error)]
pub enum NetGuardError {
    #[error("SSRF_DENIED: invalid URL: {0}")]
    InvalidUrl(String),
    #[error("SSRF_DENIED: disallowed URL scheme '{0}'")]
    DisallowedScheme(String),
    #[error("SSRF_DENIED: URL missing host")]
    MissingHost,
    #[error("SSRF_DENIED: host '{host}' blocked ({reason})")]
    BlockedHost { host: String, reason: &'static str },
    #[error("SSRF_DENIED: IP '{ip}' blocked ({reason})")]
    BlockedIp { ip: IpAddr, reason: &'static str },
    #[error("SSRF_DENIED: synthetic DNS answer blocked (benchmarking address 198.18.0.0/15)")]
    SyntheticDns,
    #[error("SSRF_DENIED: DNS returned a mixture of restricted and other addresses")]
    MixedDns,
    #[error("SSRF_DENIED: DNS lookup failed for '{host}': {detail}")]
    DnsLookupFailed { host: String, detail: String },
    #[error("SSRF_DENIED: host '{host}' resolved to no addresses")]
    NoResolvedAddresses { host: String },
    #[error("SSRF_DENIED: HTTP redirects are disallowed by net-guard policy")]
    RedirectsDisallowed,
    #[error("net-guard HTTP client init failed: {0}")]
    ClientInit(String),
    #[error("network transport error: {0}")]
    Transport(String),
    #[error("response body exceeded maximum allowed size of {limit} bytes")]
    ResponseTooLarge { limit: usize },
    #[error("response body is not valid UTF-8: {0}")]
    InvalidUtf8(String),
    #[error("response body is not valid JSON: {0}")]
    InvalidJson(String),
}

/// A URL validated against [`NetGuardPolicy`] together with its verified socket addresses.
#[derive(Debug, Clone)]
pub struct ValidatedTarget {
    url: Url,
    pin_host: Option<String>,
    addrs: Vec<SocketAddr>,
}

impl ValidatedTarget {
    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn into_url(self) -> Url {
        self.url
    }

    /// Original domain string to pin with `resolve_to_addrs` (`None` for IP literals).
    pub fn pin_host(&self) -> Option<&str> {
        self.pin_host.as_deref()
    }

    /// Deduplicated, policy-verified socket addresses for the target host and port.
    pub fn addrs(&self) -> &[SocketAddr] {
        &self.addrs
    }
}

/// Synchronously validate URL syntax, HTTP/HTTPS scheme, hostname, and literal IP
/// without performing DNS resolution.
pub fn validate_url_static(raw_url: &str, policy: &NetGuardPolicy) -> Result<Url, NetGuardError> {
    validate_url_static_schemes(raw_url, &["http", "https"], policy)
}

/// Synchronously validate URL syntax, WS/WSS scheme, hostname, and literal IP
/// without performing DNS resolution.
pub fn validate_ws_url_static(
    raw_url: &str,
    policy: &NetGuardPolicy,
) -> Result<Url, NetGuardError> {
    validate_url_static_schemes(raw_url, &["ws", "wss"], policy)
}

/// Validate an HTTP/HTTPS URL, resolve DNS fail-closed, validate every resolved IP,
/// and return a [`ValidatedTarget`] suitable for pinned connection setup.
pub async fn validate_and_resolve(
    raw_url: &str,
    policy: &NetGuardPolicy,
) -> Result<ValidatedTarget, NetGuardError> {
    let url = validate_url_static(raw_url, policy)?;
    resolve_validated_url(url, policy).await
}

/// Validate a WS/WSS URL, resolve DNS fail-closed, validate every resolved IP,
/// and return a [`ValidatedTarget`] suitable for pinned WebSocket connection setup.
pub async fn validate_and_resolve_ws(
    raw_url: &str,
    policy: &NetGuardPolicy,
) -> Result<ValidatedTarget, NetGuardError> {
    let url = validate_ws_url_static(raw_url, policy)?;
    resolve_validated_url(url, policy).await
}

fn validate_url_static_schemes(
    raw_url: &str,
    allowed_schemes: &[&str],
    policy: &NetGuardPolicy,
) -> Result<Url, NetGuardError> {
    let parsed =
        Url::parse(raw_url.trim()).map_err(|e| NetGuardError::InvalidUrl(e.to_string()))?;
    if !allowed_schemes.contains(&parsed.scheme()) {
        return Err(NetGuardError::DisallowedScheme(parsed.scheme().to_string()));
    }
    let host = parsed.host().ok_or(NetGuardError::MissingHost)?;
    match host {
        Host::Ipv4(v4) => {
            ip::validate_host_lists(&v4.to_string(), policy)?;
            validate_ipv4(v4, policy)?;
        }
        Host::Ipv6(v6) => {
            ip::validate_host_lists(&v6.to_string(), policy)?;
            validate_ipv6(v6, policy)?;
        }
        Host::Domain(domain) => validate_hostname(domain, policy)?,
    }
    Ok(parsed)
}

/// Evaluate whether `raw_url` (`http`/`https`/`ws`/`wss`) is permitted under `policy`.
///
/// Used by the Settings UI policy tester to give immediate feedback without issuing
/// any outbound HTTP requests.
pub async fn evaluate_url_policy(raw_url: &str, policy: &NetGuardPolicy) -> PolicyTestOutcome {
    let schemes: &[&str] = match policy.purpose {
        NetworkPurpose::Market | NetworkPurpose::WebFetch => &["http", "https"],
        NetworkPurpose::General | NetworkPurpose::Mcp => &["http", "https", "ws", "wss"],
    };
    let url = match validate_url_static_schemes(raw_url, schemes, policy) {
        Ok(url) => url,
        Err(err) => {
            return PolicyTestOutcome {
                allowed: false,
                reason: Some(err.to_string()),
                resolved_addresses: Vec::new(),
            };
        }
    };
    let pinned_ws = policy.purpose == NetworkPurpose::Mcp && matches!(url.scheme(), "ws" | "wss");
    if !pinned_ws && (policy.is_unrestricted() || policy.allow_system_proxy) {
        let resolved_addresses = match url.host() {
            Some(Host::Ipv4(v4)) => vec![v4.to_string()],
            Some(Host::Ipv6(v6)) => vec![v6.to_string()],
            _ => Vec::new(),
        };
        return PolicyTestOutcome {
            allowed: true,
            reason: None,
            resolved_addresses,
        };
    }
    match resolve_validated_url(url, policy).await {
        Ok(target) => PolicyTestOutcome {
            allowed: true,
            reason: None,
            resolved_addresses: target
                .addrs()
                .iter()
                .take(8)
                .map(|a| a.ip().to_string())
                .collect(),
        },
        Err(err) => PolicyTestOutcome {
            allowed: false,
            reason: Some(err.to_string()),
            resolved_addresses: Vec::new(),
        },
    }
}

async fn resolve_validated_url(
    url: Url,
    policy: &NetGuardPolicy,
) -> Result<ValidatedTarget, NetGuardError> {
    let port = url.port_or_known_default().ok_or_else(|| {
        NetGuardError::InvalidUrl(format!("unable to determine port for '{}'", url.scheme()))
    })?;

    match url.host().ok_or(NetGuardError::MissingHost)? {
        Host::Ipv4(v4) => {
            ip::validate_host_lists(&v4.to_string(), policy)?;
            validate_ipv4(v4, policy)?;
            Ok(ValidatedTarget {
                url,
                pin_host: None,
                addrs: vec![SocketAddr::new(IpAddr::V4(v4), port)],
            })
        }
        Host::Ipv6(v6) => {
            ip::validate_host_lists(&v6.to_string(), policy)?;
            validate_ipv6(v6, policy)?;
            Ok(ValidatedTarget {
                url,
                pin_host: None,
                addrs: vec![SocketAddr::new(IpAddr::V6(v6), port)],
            })
        }
        Host::Domain(domain) => {
            validate_hostname(domain, policy)?;
            let domain_owned = domain.to_string();
            let lookup = tokio::time::timeout(
                policy.connect_timeout,
                tokio::net::lookup_host((domain_owned.as_str(), port)),
            )
            .await
            .map_err(|_| NetGuardError::DnsLookupFailed {
                host: domain_owned.clone(),
                detail: format!("DNS lookup timed out after {:?}", policy.connect_timeout),
            })?
            .map_err(|e| NetGuardError::DnsLookupFailed {
                host: domain_owned.clone(),
                detail: e.to_string(),
            })?;

            let mut addrs = Vec::new();
            for addr in lookup {
                if !addrs.contains(&addr) {
                    addrs.push(addr);
                }
            }
            validate_dns_answer(&url, &domain_owned, &addrs, policy)?;
            Ok(ValidatedTarget {
                url,
                pin_host: Some(domain_owned),
                addrs,
            })
        }
    }
}

/// Return the exact domain eligible for a synthetic DNS grant, independent
/// of a provider's separate permission to use loopback for local models.
pub fn synthetic_dns_domain(url: &Url) -> Option<&str> {
    scoped_domain(url, false)
}

fn scoped_domain(url: &Url, wss: bool) -> Option<&str> {
    let domain = url.domain()?;
    if !(url.scheme() == "https" || (wss && url.scheme() == "wss"))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || domain.len() > 253
        || !domain.contains('.')
        || domain.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || validate_hostname(domain, &NetGuardPolicy::strict()).is_err()
    {
        return None;
    }
    Some(domain)
}

/// The IPv4 benchmarking block used by some local DNS proxies.
pub fn is_synthetic_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(ip) if matches!(ip.octets(), [198, 18 | 19, _, _]))
}

fn validate_dns_answer(
    url: &Url,
    domain: &str,
    addrs: &[SocketAddr],
    policy: &NetGuardPolicy,
) -> Result<(), NetGuardError> {
    if addrs.is_empty() {
        return Err(NetGuardError::NoResolvedAddresses {
            host: domain.to_owned(),
        });
    }
    if !policy.allow_synthetic_dns
        && addrs.iter().all(|a| is_synthetic_ip(a.ip()))
        && scoped_domain(url, policy.purpose == NetworkPurpose::Mcp) == Some(domain)
    {
        let single = url.scheme() == "https"
            && policy
                .synthetic_dns_host
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(domain));
        return if single || policy.synthetic_dns_hosts.iter().any(|host| host == domain) {
            Ok(())
        } else {
            Err(NetGuardError::SyntheticDns)
        };
    }
    if let Err(blocked) = addrs
        .iter()
        .try_for_each(|addr| validate_ip(addr.ip(), policy))
    {
        if addrs.iter().any(|a| validate_ip(a.ip(), policy).is_ok())
            || (!policy.allow_synthetic_dns
                && addrs.iter().any(|a| is_synthetic_ip(a.ip()))
                && addrs.iter().any(|a| !is_synthetic_ip(a.ip())))
        {
            return Err(NetGuardError::MixedDns);
        }
        return Err(blocked);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_dns_only_for_complete_answers_and_one_https_host() {
        let strict = NetGuardPolicy::strict();
        let configured = strict.clone().with_synthetic_dns_host("docs.example.org");
        let check = |raw: &str, policy: &NetGuardPolicy, ips: &[&str]| {
            let url = Url::parse(raw).unwrap();
            let addrs = ips
                .iter()
                .map(|ip| SocketAddr::new(ip.parse().unwrap(), 443))
                .collect::<Vec<_>>();
            validate_dns_answer(&url, url.domain().unwrap(), &addrs, policy).is_ok()
        };
        let doc = "https://docs.example.org";
        let fake = ["198.18.0.0", "198.19.255.255"];
        assert!(check(doc, &configured, &fake));
        assert!(!check(doc, &strict, &fake));
        for raw in [
            "https://sub.docs.example.org",
            "http://docs.example.org",
            "https://docs.example.org:8443",
            "https://untrusted@docs.example.org",
            "https://a:b@docs.example.org",
        ] {
            assert!(!check(raw, &configured, &fake));
        }
        for policy in [&strict, &configured] {
            assert!(check(doc, policy, &["8.8.8.8", "2606:4700:4700::1111"]));
            assert!(!check(doc, policy, &[]));
            assert!(!check(doc, policy, &["198.18.0.1", "8.8.8.8"]));
            for blocked in [
                "10.0.0.1",
                "127.0.0.1",
                "169.254.169.254",
                "100.64.0.1",
                "::1",
                "::ffff:198.18.0.1",
                "fc00::1",
            ] {
                assert!(!check(doc, policy, &[blocked]));
                assert!(!check(doc, policy, &[fake[0], blocked]));
            }
        }
    }

    #[test]
    fn synthesis_diagnostic_requires_a_complete_eligible_answer() {
        let url = Url::parse("https://api.example.org:443/v1").unwrap();
        let policy = NetGuardPolicy::strict();
        let classify = |ips: &[&str]| {
            let addrs: Vec<_> = ips
                .iter()
                .map(|ip| SocketAddr::new(ip.parse().unwrap(), 443))
                .collect();
            validate_dns_answer(&url, "api.example.org", &addrs, &policy)
        };
        assert!(matches!(
            classify(&["198.18.0.97"]),
            Err(NetGuardError::SyntheticDns)
        ));
        assert!(matches!(
            classify(&[]),
            Err(NetGuardError::NoResolvedAddresses { .. })
        ));
        for mixed in [
            ["198.18.0.97", "10.1.2.3"],
            ["198.18.0.97", "2606:4700:4700::1111"],
            ["::1", "1.1.1.1"],
        ] {
            assert!(matches!(classify(&mixed), Err(NetGuardError::MixedDns)));
        }
        for raw in [
            "https://localhost",
            "https://198.18.0.97",
            "https://example.org.",
            "https://*.example.org",
            "https://test.localhost",
            "https://metadata.google.internal",
        ] {
            assert_eq!(synthetic_dns_domain(&Url::parse(raw).unwrap()), None);
        }
    }

    #[tokio::test]
    async fn validate_and_resolve_fails_closed_for_unresolvable_domain() {
        let policy = NetGuardPolicy::strict().with_connect_timeout(Duration::from_secs(3));
        let err = validate_and_resolve("https://nonexistent.invalid/resource", &policy)
            .await
            .unwrap_err();
        assert!(
            err.to_string().starts_with("SSRF_DENIED: "),
            "expected SSRF_DENIED on DNS failure, got {err}"
        );
    }

    #[tokio::test]
    async fn validate_and_resolve_resolves_and_pins_localhost_when_loopback_allowed() {
        let strict = NetGuardPolicy::strict();
        assert!(
            validate_and_resolve("http://localhost:8080/health", &strict)
                .await
                .is_err()
        );

        let loopback = NetGuardPolicy::strict().with_allow_loopback(true);
        let target = validate_and_resolve("http://localhost:8080/health", &loopback)
            .await
            .unwrap();
        assert_eq!(target.pin_host(), Some("localhost"));
        assert!(!target.addrs().is_empty());
        assert!(target.addrs().iter().all(|a| a.ip().is_loopback()));
    }
}

#[cfg(test)]
mod grants_tests;
