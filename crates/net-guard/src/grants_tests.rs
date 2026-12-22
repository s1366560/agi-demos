use super::*;
use serde_json::json;

fn config(hosts: serde_json::Value) -> GlobalNetworkPolicyConfig {
    let mut value = serde_json::to_value(GlobalNetworkPolicyConfig::strict()).unwrap();
    value["mode"] = json!("custom");
    value["synthetic_dns_grants"] = hosts;
    serde_json::from_value(value).unwrap()
}

#[test]
fn scoped_grants_round_trip_and_reject_patterns_and_non_domains() {
    let mut cfg = config(json!({"market":["GitHub.com","github.com"]}));
    cfg.normalize_and_validate().unwrap();
    assert_eq!(
        serde_json::to_value(cfg).unwrap()["synthetic_dns_grants"]["market"],
        json!(["github.com"])
    );
    for invalid in [
        "*.example.org",
        "https://example.org",
        "docs.example:443",
        "foo/bar",
        "foo@github.com",
        "10.0.0.1",
        "198.18.0.1",
        "localhost",
        "foo.localhost",
        "metadata.google.internal",
        "ab..example",
        "github.com.",
        "[::1]",
        "",
    ] {
        let mut cfg = config(json!({"market":[invalid]}));
        assert!(cfg.normalize_and_validate().is_err(), "accepted {invalid}");
    }
}

fn permits(policy: &NetGuardPolicy, raw: &str, ips: &[&str]) -> bool {
    let Ok(url) = validate_url_static_schemes(raw, &["http", "https", "ws", "wss"], policy) else {
        return false;
    };
    let Some(domain) = url.domain() else {
        return false;
    };
    let addrs: Vec<_> = ips
        .iter()
        .map(|ip| SocketAddr::new(ip.parse().unwrap(), 443))
        .collect();
    validate_dns_answer(&url, domain, &addrs, policy).is_ok()
}

#[test]
fn only_the_selected_purpose_can_accept_a_complete_synthetic_answer() {
    use NetworkPurpose::*;
    let mut cfg = config(
        json!({"market":["github.com"],"web_fetch":["docs.example.org"],"mcp":["tools.example.org"]}),
    );
    cfg.normalize_and_validate().unwrap();
    let fake = ["198.18.0.1", "198.19.0.2"];
    for (owner, domain) in [
        (Market, "github.com"),
        (WebFetch, "docs.example.org"),
        (Mcp, "tools.example.org"),
    ] {
        let url = format!("https://{domain}/path");
        for purpose in [Market, WebFetch, Mcp, General] {
            let guard = cfg.scoped_policy(purpose, false);
            assert_eq!(permits(&guard, &url, &fake), owner == purpose);
            assert_eq!(
                permits(&guard, &format!("wss://{domain}"), &fake),
                owner == Mcp && purpose == Mcp
            );
            for raw in [
                format!("http://{domain}"),
                format!("https://{domain}:444"),
                format!("https://other.{domain}"),
                format!("https://u@{domain}"),
                format!("ws://{domain}"),
            ] {
                assert!(!permits(&guard, &raw, &fake));
            }
            assert!(permits(&guard, &url, &["1.1.1.1"]));
            for ips in [
                vec![],
                vec!["198.18.0.1", "1.1.1.1"],
                vec!["198.19.1.1", "::1"],
                vec!["10.1.1.1"],
                vec!["169.254.169.254"],
            ] {
                assert!(!permits(&guard, &url, &ips));
            }
            assert!(!guard.allow_synthetic_dns);
            assert!(validate_url_static("https://198.18.0.1", &guard).is_err());
        }
    }
    assert!(!permits(
        &cfg.to_net_guard_policy(),
        "https://github.com",
        &fake
    ));
}

#[test]
fn dev_overlay_is_temporary_and_existing_host_restrictions_take_precedence() {
    use NetworkPurpose::*;
    let mut cfg = GlobalNetworkPolicyConfig::strict();
    let allowed = |cfg: &GlobalNetworkPolicyConfig, purpose, dev, url: &str| {
        permits(&cfg.scoped_policy(purpose, dev), url, &["198.18.1.2"])
    };
    let url = "https://github.com";
    for host in [
        url,
        "https://s1366560.github.io",
        "https://release-assets.githubusercontent.com",
    ] {
        assert!(allowed(&cfg, Market, true, host));
        assert!(!allowed(&cfg, Market, false, host));
        for purpose in [WebFetch, Mcp, General] {
            assert!(!allowed(&cfg, purpose, true, host));
        }
    }
    assert!(!allowed(&cfg, Market, true, "https://api.github.com"));
    assert_eq!(cfg, GlobalNetworkPolicyConfig::strict());
    cfg.mode = NetworkPolicyMode::Custom;
    cfg.allowed_hosts = vec!["example.org".into()];
    assert!(!allowed(&cfg, Market, true, url));
    cfg.allowed_hosts.clear();
    cfg.blocked_hosts = vec!["github.com".into()];
    assert!(!allowed(&cfg, Market, true, url));
}

#[test]
fn conflicting_options_cannot_silently_expand_access() {
    for flag in [
        "allow_synthetic_dns",
        "allow_system_proxy",
        "allow_redirects",
    ] {
        let mut data =
            serde_json::to_value(config(json!({"web_fetch":["docs.example.org"]}))).unwrap();
        data[flag] = json!(true);
        let mut cfg: GlobalNetworkPolicyConfig = serde_json::from_value(data).unwrap();
        assert!(cfg.normalize_and_validate().is_err());
    }
    let mut cfg = config(json!({"market":vec!["example.org";65]}));
    assert!(cfg.normalize_and_validate().is_err());
}

#[tokio::test]
async fn diagnostic_uses_the_transport_of_the_selected_client() {
    use NetworkPurpose::*;
    let cfg = GlobalNetworkPolicyConfig::strict();
    for purpose in [General, Market, WebFetch, Mcp] {
        let guard = cfg.scoped_policy(purpose, false);
        assert_eq!(
            evaluate_url_policy("wss://1.1.1.1/", &guard).await.allowed,
            matches!(purpose, General | Mcp)
        );
        assert!(
            evaluate_url_policy("https://1.1.1.1/", &guard)
                .await
                .allowed
        );
    }
}
