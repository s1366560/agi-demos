//! `agistack-net-guard`: shared SSRF-safe HTTP and WebSocket client guard.
//!
//! Enforces strict URL scheme validation, comprehensive IPv4/IPv6/tunneling/mapped-IP
//! and cloud metadata hostname blocking, fail-closed DNS resolution with address pinning
//! (`resolve_to_addrs` + fail-closed fallback resolver), redirect blocking, proxy bypass
//! prevention (`no_proxy`), and bounded streaming response readers.

pub mod http;
pub mod ip;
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
pub use reqwest;
#[cfg(feature = "ws")]
pub use tokio_tungstenite;
pub use url;
pub use ws::connect_tcp_pinned;
#[cfg(feature = "ws")]
pub use ws::connect_ws_pinned;

const DEFAULT_MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 20;
const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;

/// Security and transport bounds applied to every outbound HTTP or WebSocket request.
#[derive(Debug, Clone)]
pub struct NetGuardPolicy {
    pub allow_loopback: bool,
    pub allow_private_ips: bool,
    pub max_response_bytes: usize,
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub follow_redirects: bool,
    pub user_agent: Option<String>,
}

impl Default for NetGuardPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

impl NetGuardPolicy {
    /// Fail-closed default policy: blocks loopback, RFC1918/ULA private networks,
    /// link-local/cloud metadata, CGNAT, tunneling ranges, and HTTP redirects.
    pub fn strict() -> Self {
        Self {
            allow_loopback: false,
            allow_private_ips: false,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            follow_redirects: false,
            user_agent: None,
        }
    }

    pub fn with_allow_loopback(mut self, allow: bool) -> Self {
        self.allow_loopback = allow;
        self
    }

    pub fn with_allow_private_ips(mut self, allow: bool) -> Self {
        self.allow_private_ips = allow;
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
    if policy.follow_redirects {
        return Err(NetGuardError::RedirectsDisallowed);
    }
    let parsed =
        Url::parse(raw_url.trim()).map_err(|e| NetGuardError::InvalidUrl(e.to_string()))?;
    if !allowed_schemes.contains(&parsed.scheme()) {
        return Err(NetGuardError::DisallowedScheme(parsed.scheme().to_string()));
    }
    let host = parsed.host().ok_or(NetGuardError::MissingHost)?;
    match host {
        Host::Ipv4(v4) => validate_ipv4(v4, policy)?,
        Host::Ipv6(v6) => validate_ipv6(v6, policy)?,
        Host::Domain(domain) => validate_hostname(domain, policy)?,
    }
    Ok(parsed)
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
            validate_ipv4(v4, policy)?;
            Ok(ValidatedTarget {
                url,
                pin_host: None,
                addrs: vec![SocketAddr::new(IpAddr::V4(v4), port)],
            })
        }
        Host::Ipv6(v6) => {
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
                validate_ip(addr.ip(), policy)?;
                if !addrs.contains(&addr) {
                    addrs.push(addr);
                }
            }
            if addrs.is_empty() {
                return Err(NetGuardError::NoResolvedAddresses { host: domain_owned });
            }
            Ok(ValidatedTarget {
                url,
                pin_host: Some(domain_owned),
                addrs,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
