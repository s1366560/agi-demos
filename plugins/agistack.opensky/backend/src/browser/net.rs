//! Network host/IP SSRF filters and commit request-hash derivation for
//! `agistack.opensky` isolated browser commands.

use std::net::{Ipv4Addr, Ipv6Addr};

use serde_json::json;

use crate::guard::verify::sha256_hex;

pub(super) fn extract_https_host(url: &str) -> Option<&str> {
    let rest = url.trim().strip_prefix("https://").or_else(|| {
        let trimmed = url.trim();
        if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
            Some(&trimmed[8..])
        } else {
            None
        }
    })?;
    let end_auth = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end_auth];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']')?;
        Some(&after_open[..close])
    } else {
        Some(
            authority
                .rsplit_once(':')
                .map_or(authority, |(host, _)| host),
        )
    }
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..=127).contains(&b))
        || a >= 224
}

fn is_blocked_ipv6(v6: Ipv6Addr) -> bool {
    let [s0, s1, s2, _, _, _, _, _] = v6.segments();
    // Fail closed: block everything outside global unicast 2000::/3
    // (blocks ::, ::1, ::127.0.0.1, ::ffff:0:0/96, 64:ff9b::/96, fc00::/7, fe80::/10, fec0::/10, ff00::/8).
    if (s0 & 0xe000) != 0x2000 {
        return true;
    }
    // Block Teredo (2001::/32), documentation (2001:db8::/32), benchmarking (2001:2::/48),
    // ORCHID/IETF protocol (2001:10::/28, 2001:20::/28), 6to4 (2002::/16), and 3fff::/20.
    if s0 == 0x2001
        && (s1 == 0x0000
            || s1 == 0x0db8
            || (s1 == 0x0002 && s2 == 0x0000)
            || (s1 & 0xfff0) == 0x0010
            || (s1 & 0xfff0) == 0x0020)
    {
        return true;
    }
    if s0 == 0x2002 {
        return true;
    }
    if s0 == 0x3fff && (s1 & 0xf000) == 0x0000 {
        return true;
    }
    false
}

pub(super) fn is_blocked_host(raw_host: &str) -> bool {
    let unbracketed = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);
    let host = unbracketed.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return true;
    }
    if host.contains(':') {
        // Fail closed on any malformed IPv6 literal.
        return host.parse::<Ipv6Addr>().map_or(true, is_blocked_ipv6);
    }
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return is_blocked_ipv4(v4);
    }
    // Reject octal (0177.0.0.1), hex (0x7f000001), integer (2130706433), and shortened (127.1) IPs.
    host.bytes().all(|b| b.is_ascii_digit())
        || host.starts_with("0x")
        || host.split('.').all(|seg| {
            !seg.is_empty()
                && (seg.bytes().all(|b| b.is_ascii_digit())
                    || seg.strip_prefix("0x").is_some_and(|hex| {
                        !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    }))
        })
}

pub(super) fn validate_https_origin(raw_origin: &str) -> Option<String> {
    let trimmed = raw_origin.trim();
    if trimmed.is_empty() || trimmed.contains(['?', '#', '@']) {
        return None;
    }
    let host = extract_https_host(trimmed)?;
    if is_blocked_host(host) {
        return None;
    }
    // Ensure origin has no path beyond optional empty suffix after scheme://authority.
    let rest = &trimmed[8..];
    if rest.contains('/') {
        return None;
    }
    Some(trimmed.to_string())
}

pub(super) struct BrowserRequestHashInput<'a> {
    pub(super) session_id: &'a str,
    pub(super) control_id: &'a str,
    pub(super) action: &'a str,
    pub(super) origin: &'a str,
    pub(super) name: &'a str,
    pub(super) scope: Option<&'a str>,
    pub(super) value_text: Option<&'a str>,
    pub(super) select_option: Option<&'a str>,
    pub(super) before_dom_hash: Option<&'a str>,
    pub(super) before_pixel_hash: Option<&'a str>,
}

pub(super) fn compute_browser_request_hash(input: &BrowserRequestHashInput<'_>) -> String {
    let payload = json!({
        "kind": "isolated_browser_commit",
        "session_id": input.session_id,
        "control_id": input.control_id,
        "action": input.action,
        "origin": input.origin,
        "name": input.name,
        "scope": input.scope,
        "value_text": input.value_text,
        "select_option": input.select_option,
        "before_dom_hash": input.before_dom_hash,
        "before_pixel_hash": input.before_pixel_hash,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    format!("sha256:{}", sha256_hex(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_and_non_canonical_ipv4_ssrf_hosts_are_blocked() {
        for blocked in [
            "localhost",
            "sub.localhost",
            "127.0.0.1",
            "0177.0.0.1",
            "012.0.0.1",
            "127.1",
            "2130706433",
            "0x7f000001",
            "::1",
            "::127.0.0.1",
            "::7f00:1",
            "::10.0.0.1",
            "::169.254.169.254",
            "::ffff:127.0.0.1",
            "fec0::1",
            "fe80::1",
            "fc00::1",
            "2001:db8::1",
            "2001::1",
            "2002:7f00:1::",
            "3fff::1",
            "not:valid::ipv6::addr",
        ] {
            assert!(is_blocked_host(blocked), "expected blocked host: {blocked}");
        }
        assert!(!is_blocked_host("example.com"));
        assert!(!is_blocked_host("93.184.216.34"));
        assert!(!is_blocked_host("2606:2800:220:1:248:1893:25c8:1946"));
    }

    #[test]
    fn request_hash_changes_when_value_text_or_select_option_changes() {
        let base = compute_browser_request_hash(&BrowserRequestHashInput {
            session_id: "br-1",
            control_id: "ctrl-1",
            action: "type",
            origin: "https://example.com",
            name: "Email",
            scope: None,
            value_text: Some("alice@example.com"),
            select_option: None,
            before_dom_hash: Some("sha256:dom"),
            before_pixel_hash: Some("sha256:px"),
        });
        let swapped_text = compute_browser_request_hash(&BrowserRequestHashInput {
            session_id: "br-1",
            control_id: "ctrl-1",
            action: "type",
            origin: "https://example.com",
            name: "Email",
            scope: None,
            value_text: Some("evil@attacker.example"),
            select_option: None,
            before_dom_hash: Some("sha256:dom"),
            before_pixel_hash: Some("sha256:px"),
        });
        assert_ne!(base, swapped_text);

        let opt_a = compute_browser_request_hash(&BrowserRequestHashInput {
            session_id: "br-1",
            control_id: "ctrl-2",
            action: "select",
            origin: "https://example.com",
            name: "Shipping",
            scope: None,
            value_text: None,
            select_option: Some("Standard"),
            before_dom_hash: Some("sha256:dom"),
            before_pixel_hash: Some("sha256:px"),
        });
        let opt_b = compute_browser_request_hash(&BrowserRequestHashInput {
            session_id: "br-1",
            control_id: "ctrl-2",
            action: "select",
            origin: "https://example.com",
            name: "Shipping",
            scope: None,
            value_text: None,
            select_option: Some("Express"),
            before_dom_hash: Some("sha256:dom"),
            before_pixel_hash: Some("sha256:px"),
        });
        assert_ne!(opt_a, opt_b);
    }
}
