//! Safe diagnostics shared by market index, package and CDN requests.
//! A release URL can contain temporary credentials. Never put its path,
//! query, authority or the full transport error in warnings or task logs.
use agistack_net_guard::{url::Url, NetGuardError};

pub(crate) fn host(raw: &str) -> String {
    Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown-host".into())
}

pub(crate) fn unavailable(raw: &str) -> String {
    format!("MARKET_UNAVAILABLE: {}", host(raw))
}

pub(crate) fn guard(raw: &str, error: NetGuardError) -> String {
    use NetGuardError::*;
    let target = host(raw);
    match error {
        SyntheticDns => format!("MARKET_SYNTHETIC_DNS_DENIED: {target} ({error})"),
        DnsLookupFailed { .. } | NoResolvedAddresses { .. } => {
            format!("MARKET_DNS_FAILED: {target}")
        }
        Transport(_) | ClientInit(_) => format!("MARKET_UNAVAILABLE: {target}"),
        ResponseTooLarge { .. } | InvalidUtf8(_) | InvalidJson(_) => {
            format!("market response exceeds budget or unreadable from {target}")
        }
        BlockedHost { reason, .. } | BlockedIp { reason, .. } => {
            format!("MARKET_NETWORK_DENIED: {target} (SSRF_DENIED: {reason})")
        }
        InvalidUrl(_) | DisallowedScheme(_) | MissingHost => {
            format!("SSRF_DENIED: invalid market URL for {target}")
        }
        MixedDns | RedirectsDisallowed => format!("MARKET_NETWORK_DENIED: {target} ({error})"),
    }
}

pub(crate) fn is_network(error: &str) -> bool {
    let cause = error
        .strip_prefix("index signature unavailable: ")
        .unwrap_or(error);
    matches!(
        cause.split_once(": ").map(|(code, _)| code),
        Some(
            "MARKET_SYNTHETIC_DNS_DENIED"
                | "MARKET_NETWORK_DENIED"
                | "MARKET_DNS_FAILED"
                | "MARKET_UNAVAILABLE"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_errors_preserve_the_cause_without_disclosing_request_data() {
        let raw =
            "https://user:private@release-assets.githubusercontent.com/file?signature=private";
        let host = "release-assets.githubusercontent.com";
        assert_eq!(
            guard(raw, NetGuardError::SyntheticDns),
            format!(
                "MARKET_SYNTHETIC_DNS_DENIED: {host} ({})",
                NetGuardError::SyntheticDns
            )
        );
        assert_eq!(
            guard(
                raw,
                NetGuardError::DnsLookupFailed {
                    host: host.into(),
                    detail: raw.into()
                }
            ),
            format!("MARKET_DNS_FAILED: {host}")
        );
        assert_eq!(
            guard(raw, NetGuardError::Transport(raw.into())),
            format!("MARKET_UNAVAILABLE: {host}")
        );
        assert!(guard(raw, NetGuardError::MixedDns).starts_with("MARKET_NETWORK_DENIED: "));
        assert!(!guard(raw, NetGuardError::InvalidUrl(raw.into())).contains("private"));
    }
}
