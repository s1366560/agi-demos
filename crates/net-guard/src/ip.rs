//! IPv4, IPv6, tunneling/mapped-IP, and hostname SSRF classification rules.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::policy::host_matches_pattern;
use crate::{NetGuardError, NetGuardPolicy};

/// Check `blocked_hosts` (deny takes precedence) and `allowed_hosts` (if non-empty).
pub(crate) fn validate_host_lists(
    host: &str,
    policy: &NetGuardPolicy,
) -> Result<(), NetGuardError> {
    if policy
        .blocked_hosts
        .iter()
        .any(|pat| host_matches_pattern(host, pat))
    {
        return Err(NetGuardError::BlockedHost {
            host: host.to_string(),
            reason: "host matched blocklist",
        });
    }
    if !policy.allowed_hosts.is_empty()
        && !policy
            .allowed_hosts
            .iter()
            .any(|pat| host_matches_pattern(host, pat))
    {
        return Err(NetGuardError::BlockedHost {
            host: host.to_string(),
            reason: "host not in allowlist",
        });
    }
    Ok(())
}

/// Validate a domain hostname before DNS resolution.
///
/// Trailing dots are stripped before matching so `localhost.` or
/// `metadata.google.internal.` cannot bypass string checks.
/// When `policy.allow_loopback` is true, `localhost` and `*.localhost` are
/// permitted through to DNS resolution where every resolved IP is still
/// checked against [`validate_ip`].
pub fn validate_hostname(domain: &str, policy: &NetGuardPolicy) -> Result<(), NetGuardError> {
    let normalized = domain.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(NetGuardError::BlockedHost {
            host: domain.to_string(),
            reason: "empty hostname",
        });
    }

    validate_host_lists(&normalized, policy)?;

    if !policy.allow_special_ips
        && (normalized == "metadata.google.internal"
            || normalized == "metadata.goog"
            || normalized == "instance-data"
            || normalized.ends_with(".internal"))
    {
        return Err(NetGuardError::BlockedHost {
            host: domain.to_string(),
            reason: "cloud metadata or internal hostname",
        });
    }

    if normalized == "localhost" || normalized.ends_with(".localhost") {
        if policy.allow_loopback {
            return Ok(());
        }
        return Err(NetGuardError::BlockedHost {
            host: domain.to_string(),
            reason: "loopback hostname",
        });
    }

    Ok(())
}

/// Validate a single IPv4 or IPv6 address against `policy`.
pub fn validate_ip(ip: IpAddr, policy: &NetGuardPolicy) -> Result<(), NetGuardError> {
    match ip {
        IpAddr::V4(v4) => validate_ipv4(v4, policy),
        IpAddr::V6(v6) => validate_ipv6(v6, policy),
    }
}

/// Validate an IPv4 address against all SSRF-sensitive ranges.
pub fn validate_ipv4(v4: Ipv4Addr, policy: &NetGuardPolicy) -> Result<(), NetGuardError> {
    let ip = IpAddr::V4(v4);
    let [a, b, c, _d] = v4.octets();

    // Loopback 127.0.0.0/8.
    if v4.is_loopback() {
        return if policy.allow_loopback {
            Ok(())
        } else {
            Err(NetGuardError::BlockedIp {
                ip,
                reason: "loopback address (127.0.0.0/8)",
            })
        };
    }

    // RFC 1918 private networks: 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16.
    if v4.is_private() {
        return if policy.allow_private_ips {
            Ok(())
        } else {
            Err(NetGuardError::BlockedIp {
                ip,
                reason: "RFC1918 private address",
            })
        };
    }

    // Benchmarking / synthetic DNS 198.18.0.0/15 (RFC 2544).
    if crate::is_synthetic_ip(ip) {
        return if policy.allow_synthetic_dns {
            Ok(())
        } else {
            Err(NetGuardError::BlockedIp {
                ip,
                reason: "benchmarking address (198.18.0.0/15)",
            })
        };
    }

    if policy.allow_special_ips {
        return Ok(());
    }

    // Unspecified / "This network" 0.0.0.0/8 (RFC 1122 / RFC 6890).
    if a == 0 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "unspecified or current-network address (0.0.0.0/8)",
        });
    }

    // Link-local / Cloud IMDS 169.254.0.0/16 (AWS/GCP/Azure/ECS metadata).
    if v4.is_link_local() {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "link-local or cloud metadata address (169.254.0.0/16)",
        });
    }

    // CGNAT / Shared Address Space 100.64.0.0/10 (RFC 6598; includes Alibaba IMDS 100.100.100.200).
    if a == 100 && (64..=127).contains(&b) {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "CGNAT shared address space (100.64.0.0/10)",
        });
    }

    // IETF Protocol Assignments 192.0.0.0/24 (RFC 6890).
    if a == 192 && b == 0 && c == 0 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IETF protocol assignment (192.0.0.0/24)",
        });
    }

    // Documentation TEST-NET-1/2/3 (RFC 5737): 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24.
    if v4.is_documentation() {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "documentation address",
        });
    }

    // 6to4 Relay Anycast 192.88.99.0/24 (RFC 3068).
    if a == 192 && b == 88 && c == 99 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "6to4 relay anycast address (192.88.99.0/24)",
        });
    }

    // Multicast 224.0.0.0/4 (RFC 5771).
    if v4.is_multicast() {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "multicast address (224.0.0.0/4)",
        });
    }

    // Reserved for future use & limited broadcast 240.0.0.0/4 (includes 255.255.255.255).
    if a >= 240 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "reserved or broadcast address (240.0.0.0/4)",
        });
    }

    Ok(())
}

/// Validate an IPv6 address against all SSRF-sensitive ranges and IPv4 tunneling prefixes.
pub fn validate_ipv6(v6: Ipv6Addr, policy: &NetGuardPolicy) -> Result<(), NetGuardError> {
    let ip = IpAddr::V6(v6);
    let seg = v6.segments();

    // Loopback ::1.
    if v6.is_loopback() {
        return if policy.allow_loopback {
            Ok(())
        } else {
            Err(NetGuardError::BlockedIp {
                ip,
                reason: "IPv6 loopback address (::1)",
            })
        };
    }

    // IPv4-mapped IPv6 ::ffff:0:0/96 -- recursively apply exact IPv4 rules.
    if let Some(v4) = v6.to_ipv4_mapped() {
        return validate_ipv4(v4, policy).map_err(|err| match err {
            NetGuardError::BlockedIp { reason, .. } => NetGuardError::BlockedIp { ip, reason },
            other => other,
        });
    }

    // AWS IPv6 IMDS fd00:ec2::254 (controlled by allow_special_ips, never allow_private_ips).
    if seg == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254] {
        return if policy.allow_special_ips {
            Ok(())
        } else {
            Err(NetGuardError::BlockedIp {
                ip,
                reason: "AWS IPv6 metadata address (fd00:ec2::254)",
            })
        };
    }

    // Unique Local Address (ULA, RFC 4193) fc00::/7.
    if (seg[0] & 0xfe00) == 0xfc00 {
        return if policy.allow_private_ips {
            Ok(())
        } else {
            Err(NetGuardError::BlockedIp {
                ip,
                reason: "IPv6 unique local address (fc00::/7)",
            })
        };
    }

    if policy.allow_special_ips {
        return Ok(());
    }

    // Unspecified ::.
    if v6.is_unspecified() {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv6 unspecified address (::)",
        });
    }

    // Deprecated IPv4-compatible ::/96 (after :: and ::1 are handled above).
    if seg[0..6] == [0, 0, 0, 0, 0, 0] {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "deprecated IPv4-compatible IPv6 address (::/96)",
        });
    }

    // IPv4-translated ::ffff:0:0:0/96 (RFC 2765).
    if seg[0..4] == [0, 0, 0, 0] && seg[4] == 0xffff && seg[5] == 0 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv4-translated IPv6 address (::ffff:0:0:0/96)",
        });
    }

    // NAT64 Well-Known (64:ff9b::/96, RFC 6052) and Local-Use (64:ff9b:1::/48, RFC 8215).
    if seg[0] == 0x0064 && seg[1] == 0xff9b && (seg[2..6] == [0, 0, 0, 0] || seg[2] == 0x0001) {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "NAT64 address",
        });
    }

    // 6to4 2002::/16 (RFC 3056 / RFC 7526).
    if seg[0] == 0x2002 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "6to4 address (2002::/16)",
        });
    }

    // Teredo 2001:0000::/32 (RFC 4380).
    if seg[0] == 0x2001 && seg[1] == 0x0000 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "Teredo address (2001::/32)",
        });
    }

    // Link-Local Unicast fe80::/10 (RFC 4291).
    if (seg[0] & 0xffc0) == 0xfe80 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv6 link-local address (fe80::/10)",
        });
    }

    // Deprecated Site-Local fec0::/10 (RFC 3879).
    if (seg[0] & 0xffc0) == 0xfec0 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv6 deprecated site-local address (fec0::/10)",
        });
    }

    // Multicast ff00::/8 (RFC 4291).
    if v6.is_multicast() {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv6 multicast address (ff00::/8)",
        });
    }

    // Discard-Only 100::/64 (RFC 6666).
    if seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv6 discard-only address (100::/64)",
        });
    }

    // Documentation 2001:db8::/32 (RFC 3849).
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv6 documentation address (2001:db8::/32)",
        });
    }

    // Benchmarking 2001:2::/48 (RFC 5180).
    if seg[0] == 0x2001 && seg[1] == 0x0002 && seg[2] == 0x0000 {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv6 benchmarking address (2001:2::/48)",
        });
    }

    // ORCHID / ORCHIDv2 (RFC 7343): 2001:10::/28 and 2001:20::/28.
    if seg[0] == 0x2001 && ((seg[1] & 0xfff0) == 0x0010 || (seg[1] & 0xfff0) == 0x0020) {
        return Err(NetGuardError::BlockedIp {
            ip,
            reason: "IPv6 ORCHID address",
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate_url_static;

    #[test]
    fn strict_policy_blocks_all_ipv4_ssrf_ranges_and_allows_public_ips() {
        let policy = NetGuardPolicy::strict();
        for blocked in [
            "127.0.0.1",
            "127.255.255.254",
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "100.64.0.1",
            "100.100.100.200",
            "100.127.255.254",
            "169.254.169.254",
            "169.254.170.2",
            "192.0.0.1",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.254",
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            let err = validate_ip(ip, &policy).unwrap_err();
            assert!(
                err.to_string().starts_with("SSRF_DENIED: "),
                "expected SSRF_DENIED for {blocked}, got {err}"
            );
        }

        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "192.0.78.24",
            "172.32.0.1",
            "100.128.0.1",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(
                validate_ip(ip, &policy).is_ok(),
                "expected public IP {allowed} to be allowed"
            );
        }
    }

    #[test]
    fn strict_policy_blocks_all_ipv6_ssrf_and_tunneling_ranges() {
        let policy = NetGuardPolicy::strict();
        for blocked in [
            "::1",
            "::",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.1",
            "::ffff:0.0.0.0",
            "::ffff:100.64.0.1",
            "::127.0.0.1",
            "::ffff:0:127.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b::127.0.0.1",
            "64:ff9b:1::1",
            "2002:a9fe:a9fe::1",
            "2001:0::1",
            "fd00:ec2::254",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "100::1",
            "2001:db8::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            let err = validate_ip(ip, &policy).unwrap_err();
            assert!(
                err.to_string().starts_with("SSRF_DENIED: "),
                "expected SSRF_DENIED for {blocked}, got {err}"
            );
        }

        for allowed in [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "::ffff:1.1.1.1",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(
                validate_ip(ip, &policy).is_ok(),
                "expected public IPv6 {allowed} to be allowed"
            );
        }
    }

    #[test]
    fn allow_loopback_permits_only_loopback_and_still_blocks_private_and_metadata() {
        let policy = NetGuardPolicy::strict().with_allow_loopback(true);
        for allowed in ["127.0.0.1", "127.0.0.2", "::1", "::ffff:127.0.0.1"] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(validate_ip(ip, &policy).is_ok(), "should allow {allowed}");
        }
        assert!(validate_hostname("localhost", &policy).is_ok());
        assert!(validate_hostname("localhost.", &policy).is_ok());

        for still_blocked in [
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "0.1.2.3",
            "::",
            "fe80::1",
            "fc00::1",
            "fd00:ec2::254",
            "64:ff9b::169.254.169.254",
        ] {
            let ip: IpAddr = still_blocked.parse().unwrap();
            assert!(
                validate_ip(ip, &policy).is_err(),
                "allow_loopback must NOT weaken block on {still_blocked}"
            );
        }

        for blocked_host in [
            "metadata.google.internal",
            "metadata.google.internal.",
            "metadata.goog",
            "instance-data",
            "service.internal",
            "service.internal.",
        ] {
            assert!(
                validate_hostname(blocked_host, &policy).is_err(),
                "allow_loopback must NOT weaken block on {blocked_host}"
            );
        }
    }

    #[test]
    fn aws_ipv6_imds_remains_blocked_even_with_allow_private_ips() {
        let policy = NetGuardPolicy::strict().with_allow_private_ips(true);
        assert!(validate_ip("10.0.0.1".parse().unwrap(), &policy).is_ok());
        assert!(validate_ip("fc00::1".parse().unwrap(), &policy).is_ok());
        assert!(validate_ip("fd00:ec2::254".parse().unwrap(), &policy).is_err());
        assert!(validate_ip("169.254.169.254".parse().unwrap(), &policy).is_err());
    }

    #[test]
    fn obfuscated_urls_trailing_dots_and_disallowed_schemes_are_blocked() {
        let policy = NetGuardPolicy::strict();
        for bad_url in [
            "http://2130706433/secret",
            "http://0x7f000001/secret",
            "http://0177.0.0.1/secret",
            "http://localhost./secret",
            "http://sub.localhost./secret",
            "http://metadata.google.internal./computeMetadata/v1/",
            "file:///etc/passwd",
            "gopher://127.0.0.1:6379/",
            "ftp://1.1.1.1/file",
        ] {
            let err = validate_url_static(bad_url, &policy).unwrap_err();
            assert!(
                err.to_string().starts_with("SSRF_DENIED: "),
                "expected SSRF_DENIED for {bad_url}, got {err}"
            );
        }
    }
}
