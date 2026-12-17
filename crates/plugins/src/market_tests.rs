use super::*;

#[tokio::test]
async fn market_replace_and_fetch_block_ssrf_targets() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            let dir =
                std::env::temp_dir().join(format!("agistack-market-ssrf-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let market = PluginMarketService::open(&dir);

            for bad in [
                "http://127.0.0.1:8000/index.json",
                "http://localhost./index.json",
                "http://[::1]:8000/index.json",
                "http://[::ffff:127.0.0.1]:8000/index.json",
                "http://169.254.169.254/latest/meta-data/",
                "http://10.0.0.1/index.json",
                "http://100.64.0.1/index.json",
                "http://metadata.google.internal/index.json",
                "file:///etc/passwd",
            ] {
                let idx = MarketIndexConfig {
                    id: "evil".into(),
                    name: "Evil Index".into(),
                    url: bad.into(),
                    kind: MarketIndexKind::DshV1,
                    enabled: true,
                    priority: 10,
                    public_key: None,
                };
                let err = market.replace_indexes(vec![idx.clone()]).unwrap_err();
                assert!(
                    err.contains("SSRF_DENIED"),
                    "replace_indexes must reject {bad} with SSRF_DENIED, got {err}"
                );
                let fetch_err = market.fetch_remote_index(&idx).await.unwrap_err();
                assert!(
                    fetch_err.contains("SSRF_DENIED"),
                    "fetch_remote_index must reject {bad} with SSRF_DENIED, got {fetch_err}"
                );
            }

            let _ = std::fs::remove_dir_all(&dir);
        },
    )
    .await;
}

#[test]
fn merge_market_summary_combines_versions_and_promotes_newer_semver() {
    let mut merged = BTreeMap::new();
    let base = MarketPluginSummary {
        locales: BTreeMap::new(),
        id: "acme.demo".into(),
        name: "Demo".into(),
        version: "1.0.0".into(),
        description: "Old".into(),
        author: "acme".into(),
        category: "tools".into(),
        kind: PluginRuntimeKind::Declarative,
        keywords: vec![],
        index_id: "idx-a".into(),
        engine_range: None,
        platforms: vec![],
        stars: 10,
        forks: 1,
        homepage: None,
        repository: None,
        icon_url: None,
        updated_at: Some("2026-01-01T00:00:00Z".into()),
        versions: vec![MarketVersionEntry {
            install_spec: None,
            signer_key_id: None,
            version: "1.0.0".into(),
            prerelease: false,
            engine_range: None,
            published_at: Some("2026-01-01T00:00:00Z".into()),
            download_url: Some("https://a.example/1.0.0.agipkg".into()),
            sha256: None,
        }],
        install_spec: "acme.demo".into(),
        installed: false,
        installed_version: None,
        update_available: false,
        compatibility: None,
    };
    let newer = MarketPluginSummary {
        version: "1.2.0".into(),
        description: "New".into(),
        index_id: "idx-b".into(),
        stars: 25,
        updated_at: Some("2026-02-01T00:00:00Z".into()),
        versions: vec![
            MarketVersionEntry {
                install_spec: None,
                signer_key_id: None,
                version: "1.2.0".into(),
                prerelease: false,
                engine_range: None,
                published_at: Some("2026-02-01T00:00:00Z".into()),
                download_url: Some("https://b.example/1.2.0.agipkg".into()),
                sha256: None,
            },
            MarketVersionEntry {
                install_spec: None,
                signer_key_id: None,
                version: "1.0.0".into(),
                prerelease: false,
                engine_range: None,
                published_at: None,
                download_url: Some("https://b.example/1.0.0.agipkg".into()),
                sha256: None,
            },
        ],
        ..base.clone()
    };

    merge_market_summary(&mut merged, base);
    merge_market_summary(&mut merged, newer);
    let item = &merged["acme.demo"];
    assert_eq!(item.version, "1.2.0");
    assert_eq!(item.index_id, "idx-b");
    assert_eq!(item.stars, 25);
    assert_eq!(item.versions.len(), 2);
    assert_eq!(item.versions[0].version, "1.2.0");
    assert_eq!(item.versions[1].version, "1.0.0");
    // Tie on 1.0.0 preserves higher-priority idx-a download URL.
    assert_eq!(
        item.versions[1].download_url.as_deref(),
        Some("https://a.example/1.0.0.agipkg")
    );
}
