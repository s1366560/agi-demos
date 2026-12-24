use super::*;
use agistack_runtime::PluginRuntimeKind;

#[test]
fn official_market_follows_github_rename_without_resetting_user_choices() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let official = default_github_index();
    assert_eq!(
        official.url,
        "https://s1366560.github.io/agi-stack/v2/index.json"
    );
    let legacy = MarketIndexConfig {
        url: "https://s1366560.github.io/agi-demos/index.json".into(),
        enabled: false,
        priority: 4,
        name: "My label".into(),
        ..official.clone()
    };
    let expected = MarketIndexConfig {
        url: official.url,
        ..legacy.clone()
    };
    let save = |entry: &MarketIndexConfig| {
        std::fs::write(
            profile.join("market-indexes.json"),
            serde_json::to_vec(&[entry]).unwrap(),
        )
        .unwrap();
        PluginMarketService::open(profile).list_indexes()
    };
    assert!(save(&legacy).contains(&expected));
    for custom in [
        MarketIndexConfig {
            id: "personal".into(),
            ..legacy.clone()
        },
        MarketIndexConfig {
            url: "https://example.org/index.json".into(),
            ..legacy.clone()
        },
        MarketIndexConfig {
            public_key: None,
            ..legacy.clone()
        },
        MarketIndexConfig {
            public_key: Some("different publisher".into()),
            ..legacy
        },
    ] {
        assert!(save(&custom).contains(&custom));
    }
}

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
            contracts: None,
            visibility: None,
        }],
        install_spec: "acme.demo".into(),
        installed: false,
        installed_version: None,
        update_available: false,
        compatibility: None,
        resolution: None,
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
                contracts: None,
                visibility: None,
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
                contracts: None,
                visibility: None,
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

#[tokio::test]
async fn failed_index_lookup_is_not_an_absent_plugin_or_a_missing_version() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            let dir = tempfile::tempdir().unwrap();
            let market = PluginMarketService::open(dir.path());
            // A URL saved before the current policy was applied.
            let index = MarketIndexConfig {
                url: "https://127.0.0.1/index.json?private=value".into(),
                ..default_github_index()
            };
            *market.indexes.write().unwrap() = vec![index.clone(), default_builtin_index()];
            let error = market
                .resolve_remote_download("demo.unknown@1.0.0")
                .await
                .unwrap_err();
            assert!(
                error.contains("MARKET_NETWORK_DENIED: 127.0.0.1"),
                "{error}"
            );
            assert!(!error.contains("private"));
            assert_eq!(
                market.versions_for("demo.unknown").await.unwrap_err(),
                error
            );
            let refresh = market.refresh_indexes(Some(&index.id)).await;
            assert!(!refresh[0].ok);
            assert!(!refresh[0].error.as_deref().unwrap().contains("private"));

            // A catalog ID with no remote archive still uses the bundled package.
            let bundled = &official_curated_plugins()[0].id;
            assert!(market
                .resolve_remote_download(bundled)
                .await
                .unwrap()
                .is_none());
            market.replace_indexes(vec![]).unwrap();
            assert!(market
                .resolve_remote_download("demo.unknown")
                .await
                .unwrap()
                .is_none());
            assert!(market
                .versions_for("demo.unknown")
                .await
                .unwrap_err()
                .contains("not found in enabled market indexes"));
        },
    )
    .await;
}

#[tokio::test]
async fn stale_market_cache_retains_usable_packages_without_hiding_failed_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let market = PluginMarketService::open(dir.path());
    let index = MarketIndexConfig {
        url: "invalid-index".into(),
        public_key: None,
        ..default_github_index()
    };
    *market.indexes.write().unwrap() = vec![index.clone()];
    let body = serde_json::json!({
        "version":1,"packages":[{"id":"demo.sample","name":"Demo","version":"1.0.0",
        "versions":[{"version":"1.0.0","sha256":"a".repeat(64),"signer_key_id":"b".repeat(32),
            "download_url":"https://example.org/1.0.0.agipkg"}]}]
    });
    let record = CachedIndexFile {
        fetched_at_secs: 0,
        items: parse_dsh_v1_index(&body, &index.id, "https://example.org/catalog.json").unwrap(),
        host_releases: Vec::new(),
    };
    std::fs::create_dir_all(&market.cache_dir).unwrap();
    std::fs::write(
        market.cache_path(&index),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let response = market
        .search(
            &Default::default(),
            &Default::default(),
            &Default::default(),
        )
        .await;
    assert_eq!(response.total, 1);
    assert_eq!(response.warnings.len(), 1);
    assert!(market
        .resolve_remote_download("demo.sample@1.0.0")
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        market
            .resolve_remote_download("demo.sample@2.0.0")
            .await
            .unwrap_err(),
        response.warnings[0]
    );
    assert_eq!(
        market
            .resolve_remote_download("demo.other")
            .await
            .unwrap_err(),
        response.warnings[0]
    );

    // A failed preferred index must not prevent fallback to a healthy index.
    let healthy = MarketIndexConfig {
        id: "mirror".into(),
        url: "https://example.org/catalog.json".into(),
        ..index.clone()
    };
    let available = CachedIndexFile {
        fetched_at_secs: now_epoch_secs(),
        items: parse_dsh_v1_index(&body, &healthy.id, &healthy.url).unwrap(),
        host_releases: Vec::new(),
    };
    std::fs::write(
        market.cache_path(&healthy),
        serde_json::to_vec(&available).unwrap(),
    )
    .unwrap();
    let broken = MarketIndexConfig {
        id: "broken".into(),
        ..index
    };
    *market.indexes.write().unwrap() = vec![broken, healthy];
    let remote = market
        .resolve_remote_download_preferring_index("demo.sample", Some("broken"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote.source_label, "market:mirror");
}
