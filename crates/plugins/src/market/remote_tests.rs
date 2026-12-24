use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

#[test]
fn official_market_defaults_to_v2_and_migrates_legacy_configs_without_resetting_user_choices() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();

    // 1. Brand-new profile defaults to official signed v2 URL.
    let fresh = PluginMarketService::open(profile).list_indexes();
    let official = default_github_index();
    assert_eq!(
        official.url,
        "https://s1366560.github.io/agi-stack/v2/index.json"
    );
    assert!(official.enabled);
    assert_eq!(official.priority, 0);
    assert!(official.public_key.is_some());
    assert_eq!(fresh[0], official);
    assert_eq!(
        official_v1_fallback_url(&official),
        Some("https://s1366560.github.io/agi-stack/index.json")
    );

    // 2. Real Desktop 0.2.0 persisted market-indexes.json (agi-stack/index.json + pinned official key)
    //    migrates cleanly to v2 while preserving custom name, priority, and opt-out (enabled=false).
    let real_020_json = serde_json::json!([
        {
            "id": "agistack-github",
            "name": "My 0.2.0 Label",
            "url": "https://s1366560.github.io/agi-stack/index.json",
            "kind": "dsh_v1",
            "enabled": false,
            "priority": 7,
            "public_key": official.public_key.as_deref().unwrap()
        },
        {
            "id": "agistack-official",
            "name": "AGI Stack Official Curated",
            "url": "builtin://agistack-official",
            "kind": "builtin",
            "enabled": true,
            "priority": 10
        }
    ]);
    std::fs::write(
        profile.join("market-indexes.json"),
        serde_json::to_vec_pretty(&real_020_json).unwrap(),
    )
    .unwrap();
    let migrated_020 = PluginMarketService::open(profile).list_indexes();
    assert!(migrated_020.contains(&MarketIndexConfig {
        id: "agistack-github".into(),
        name: "My 0.2.0 Label".into(),
        url: official.url.clone(),
        kind: MarketIndexKind::DshV1,
        enabled: false,
        priority: 7,
        public_key: official.public_key.clone(),
    }));

    // 3. Explicit opt-out by removing agistack-github from persisted config stays removed.
    let opted_out_removed = serde_json::json!([
        {
            "id": "agistack-official",
            "name": "AGI Stack Official Curated",
            "url": "builtin://agistack-official",
            "kind": "builtin",
            "enabled": true,
            "priority": 10
        }
    ]);
    std::fs::write(
        profile.join("market-indexes.json"),
        serde_json::to_vec_pretty(&opted_out_removed).unwrap(),
    )
    .unwrap();
    let after_removal = PluginMarketService::open(profile).list_indexes();
    assert!(!after_removal.iter().any(|i| i.id == "agistack-github"));

    // 4. Legacy repo path (agi-demos/index.json) migrates directly to v2, preserving user settings.
    let legacy_demos = MarketIndexConfig {
        url: "https://s1366560.github.io/agi-demos/index.json".into(),
        enabled: false,
        priority: 4,
        name: "My label".into(),
        ..official.clone()
    };
    let expected = MarketIndexConfig {
        url: official.url.clone(),
        ..legacy_demos.clone()
    };
    let save = |entry: &MarketIndexConfig| {
        std::fs::write(
            profile.join("market-indexes.json"),
            serde_json::to_vec(&[entry]).unwrap(),
        )
        .unwrap();
        PluginMarketService::open(profile).list_indexes()
    };
    assert!(save(&legacy_demos).contains(&expected));

    // 5. Disk cache isolation: migrated v2 URL never collides with stale 0.2.0 v1 cache.
    let service = PluginMarketService::open(profile);
    let legacy_v1_entry = MarketIndexConfig {
        url: "https://s1366560.github.io/agi-stack/index.json".into(),
        ..official.clone()
    };
    assert_ne!(
        service.cache_path(&legacy_v1_entry),
        service.cache_path(&official)
    );

    // 6. Custom id, URL, key, missing key, or different kind are NEVER migrated and NEVER get v1 fallback.
    for custom in [
        MarketIndexConfig {
            id: "personal".into(),
            ..legacy_demos.clone()
        },
        MarketIndexConfig {
            url: "https://example.org/index.json".into(),
            ..legacy_demos.clone()
        },
        MarketIndexConfig {
            url: "https://example.org/v2/index.json".into(),
            ..official.clone()
        },
        MarketIndexConfig {
            public_key: None,
            ..legacy_demos.clone()
        },
        MarketIndexConfig {
            public_key: Some("different publisher".into()),
            ..legacy_demos.clone()
        },
        MarketIndexConfig {
            kind: MarketIndexKind::DshHubApi,
            ..legacy_demos
        },
        MarketIndexConfig {
            id: "custom-v2".into(),
            ..official.clone()
        },
        MarketIndexConfig {
            public_key: Some("different publisher".into()),
            ..official.clone()
        },
        MarketIndexConfig {
            public_key: None,
            ..official
        },
    ] {
        assert!(save(&custom).contains(&custom));
        assert_eq!(official_v1_fallback_url(&custom), None);
    }
}

async fn spawn_market_http_server(
    routes: HashMap<String, (u16, Vec<u8>)>,
) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let hits_clone = hits.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut req_buf = [0u8; 4096];
            let Ok(n) = sock.read(&mut req_buf).await else {
                continue;
            };
            if n == 0 {
                continue;
            }
            let req_line = String::from_utf8_lossy(&req_buf[..n]);
            let path = req_line
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            hits_clone.lock().unwrap().push(path.clone());
            let (status, body) = routes
                .get(&path)
                .cloned()
                .unwrap_or_else(|| (404, b"not found".to_vec()));
            let reason = match status {
                200 => "OK",
                403 => "Forbidden",
                404 => "Not Found",
                410 => "Gone",
                500 => "Internal Server Error",
                503 => "Service Unavailable",
                _ => "Error",
            };
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(header.as_bytes()).await;
            let _ = sock.write_all(&body).await;
            let _ = sock.shutdown().await;
        }
    });
    (format!("http://127.0.0.1:{}", addr.port()), hits, handle)
}

fn signed_test_index_fixture(key_path: &Path, payload: &serde_json::Value) -> (Vec<u8>, Vec<u8>) {
    let body = serde_json::to_vec(payload).unwrap();
    let (_, sig) = crate::agipkg::sign_detached(&body, key_path).unwrap();
    (body, sig)
}

#[tokio::test]
async fn official_v2_fetch_falls_back_to_signed_v1_strictly_on_404_or_410_and_fails_closed_otherwise(
) {
    let dir = tempfile::tempdir().unwrap();
    let market = PluginMarketService::open(dir.path());
    let key_path = dir.path().join("official.key");
    let _key_id = crate::agipkg::keygen(&key_path).unwrap();
    let pubkey_b64 = std::fs::read_to_string(key_path.with_extension("pub")).unwrap();
    let other_key_path = dir.path().join("other.key");
    let _other_id = crate::agipkg::keygen(&other_key_path).unwrap();
    let policy = NetGuardPolicy::strict().with_allow_loopback(true);

    let v2_doc = serde_json::json!({
        "schema_version": 2,
        "version": 2,
        "title": "AGI Stack Test",
        "generated_at": "2026-12-24T00:00:00Z",
        "host_releases": [{
            "id": "desktop-0.2.0",
            "host_version": "0.2.0",
            "client_version": "0.2.0",
            "host_api": "0.2.0",
            "max_schema_version": "2.2",
            "channel": "stable",
            "capabilities": ["execution:process"],
            "service_contracts": {"bot": ["2.0.0"]}
        }],
        "packages": [{
            "id": "agistack.bot",
            "name": "Bot",
            "version": "0.4.0",
            "versions": [{
                "version": "0.4.0",
                "sha256": "a".repeat(64),
                "signer_key_id": "b".repeat(32),
                "download_url": "https://example.org/agistack.bot-0.4.0.agipkg"
            }]
        }]
    });
    let v1_doc = serde_json::json!({
        "version": 1,
        "title": "AGI Stack Test",
        "generated_at": "2026-12-24T00:00:00Z",
        "packages": [{
            "id": "agistack.bot",
            "name": "Bot",
            "version": "0.3.7",
            "versions": [{
                "version": "0.3.7",
                "sha256": "c".repeat(64),
                "signer_key_id": "b".repeat(32),
                "download_url": "packages/agistack.bot-0.3.7.agipkg"
            }]
        }]
    });

    let (v2_body, v2_sig) = signed_test_index_fixture(&key_path, &v2_doc);
    let (v1_body, v1_sig) = signed_test_index_fixture(&key_path, &v1_doc);
    let (_, forged_v2_sig) = signed_test_index_fixture(&other_key_path, &v2_doc);
    let (_, forged_v1_sig) = signed_test_index_fixture(&other_key_path, &v1_doc);

    // Case 1: v2 200 + valid sig succeeds and never requests v1.
    {
        let mut routes = HashMap::new();
        routes.insert("/v2/index.json".into(), (200, v2_body.clone()));
        routes.insert("/v2/index.json.sig".into(), (200, v2_sig.clone()));
        routes.insert("/index.json".into(), (200, v1_body.clone()));
        routes.insert("/index.json.sig".into(), (200, v1_sig.clone()));
        let (base, hits, server) = spawn_market_http_server(routes).await;
        let idx = MarketIndexConfig {
            url: format!("{base}/v2/index.json"),
            public_key: Some(pubkey_b64.clone()),
            ..default_github_index()
        };
        let (items, releases) = market
            .fetch_remote_index_with_fallback(
                &idx,
                policy.clone(),
                Some(&format!("{base}/index.json")),
            )
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].version, "0.4.0");
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].id, "desktop-0.2.0");
        assert_eq!(
            *hits.lock().unwrap(),
            vec!["/v2/index.json", "/v2/index.json.sig"]
        );
        server.abort();
    }

    // Case 2 & 3: v2 404 or 410 falls back to signed official v1 and resolves relative URLs against v1 base.
    for status in [404u16, 410u16] {
        let mut routes = HashMap::new();
        routes.insert("/v2/index.json".into(), (status, b"gone".to_vec()));
        routes.insert("/index.json".into(), (200, v1_body.clone()));
        routes.insert("/index.json.sig".into(), (200, v1_sig.clone()));
        let (base, hits, server) = spawn_market_http_server(routes).await;
        let idx = MarketIndexConfig {
            url: format!("{base}/v2/index.json"),
            public_key: Some(pubkey_b64.clone()),
            ..default_github_index()
        };
        let (items, releases) = market
            .fetch_remote_index_with_fallback(
                &idx,
                policy.clone(),
                Some(&format!("{base}/index.json")),
            )
            .await
            .unwrap();
        assert_eq!(items[0].version, "0.3.7");
        assert_eq!(
            items[0].versions[0].download_url.as_deref(),
            Some(format!("{base}/packages/agistack.bot-0.3.7.agipkg").as_str())
        );
        assert!(releases.is_empty());
        assert_eq!(
            *hits.lock().unwrap(),
            vec!["/v2/index.json", "/index.json", "/index.json.sig"]
        );
        server.abort();
    }

    // Case 4: v2 404 with missing OR forged v1 .sig fails closed.
    for bad_v1_sig in [None, Some(forged_v1_sig.clone())] {
        let mut routes = HashMap::new();
        routes.insert("/v2/index.json".into(), (404, b"missing".to_vec()));
        routes.insert("/index.json".into(), (200, v1_body.clone()));
        if let Some(sig) = bad_v1_sig {
            routes.insert("/index.json.sig".into(), (200, sig));
        }
        let (base, _, server) = spawn_market_http_server(routes).await;
        let idx = MarketIndexConfig {
            url: format!("{base}/v2/index.json"),
            public_key: Some(pubkey_b64.clone()),
            ..default_github_index()
        };
        let err = market
            .fetch_remote_index_with_fallback(
                &idx,
                policy.clone(),
                Some(&format!("{base}/index.json")),
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("signature"),
            "expected signature failure, got: {err}"
        );
        server.abort();
    }

    // Case 5: Custom/non-official source (fallback=None) on 404 NEVER falls back.
    {
        let mut routes = HashMap::new();
        routes.insert("/v2/index.json".into(), (404, b"missing".to_vec()));
        routes.insert("/index.json".into(), (200, v1_body.clone()));
        routes.insert("/index.json.sig".into(), (200, v1_sig.clone()));
        let (base, hits, server) = spawn_market_http_server(routes).await;
        let idx = MarketIndexConfig {
            id: "custom-market".into(),
            url: format!("{base}/v2/index.json"),
            public_key: Some(pubkey_b64.clone()),
            ..default_github_index()
        };
        let err = market
            .fetch_remote_index_with_fallback(&idx, policy.clone(), None)
            .await
            .unwrap_err();
        assert!(err.contains("HTTP 404"), "{err}");
        assert_eq!(*hits.lock().unwrap(), vec!["/v2/index.json"]);
        server.abort();
    }

    // Case 6 & 7: v2 200 with missing or forged v2 .sig MUST NOT fall back to v1.
    for bad_v2_sig in [None, Some(forged_v2_sig)] {
        let mut routes = HashMap::new();
        routes.insert("/v2/index.json".into(), (200, v2_body.clone()));
        if let Some(sig) = bad_v2_sig {
            routes.insert("/v2/index.json.sig".into(), (200, sig));
        }
        routes.insert("/index.json".into(), (200, v1_body.clone()));
        routes.insert("/index.json.sig".into(), (200, v1_sig.clone()));
        let (base, hits, server) = spawn_market_http_server(routes).await;
        let idx = MarketIndexConfig {
            url: format!("{base}/v2/index.json"),
            public_key: Some(pubkey_b64.clone()),
            ..default_github_index()
        };
        let err = market
            .fetch_remote_index_with_fallback(
                &idx,
                policy.clone(),
                Some(&format!("{base}/index.json")),
            )
            .await
            .unwrap_err();
        assert!(err.contains("signature"), "{err}");
        assert!(!hits.lock().unwrap().iter().any(|p| p == "/index.json"));
        server.abort();
    }

    // Case 8: v2 200 with valid sig but unknown schema_version (even if version==1) or version==3
    //         MUST fail closed and NEVER fall back to v1.
    for unknown_doc in [
        serde_json::json!({ "schema_version": 99, "version": 1, "packages": [] }),
        serde_json::json!({ "schema_version": 3, "version": 3, "packages": [] }),
        serde_json::json!({ "schema_version": 2, "version": 99, "packages": [] }),
        serde_json::json!({ "schema_version": "future", "version": 1, "packages": [] }),
    ] {
        let (body, sig) = signed_test_index_fixture(&key_path, &unknown_doc);
        let mut routes = HashMap::new();
        routes.insert("/v2/index.json".into(), (200, body));
        routes.insert("/v2/index.json.sig".into(), (200, sig));
        routes.insert("/index.json".into(), (200, v1_body.clone()));
        routes.insert("/index.json.sig".into(), (200, v1_sig.clone()));
        let (base, hits, server) = spawn_market_http_server(routes).await;
        let idx = MarketIndexConfig {
            url: format!("{base}/v2/index.json"),
            public_key: Some(pubkey_b64.clone()),
            ..default_github_index()
        };
        let err = market
            .fetch_remote_index_with_fallback(
                &idx,
                policy.clone(),
                Some(&format!("{base}/index.json")),
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("schema_version") || err.contains("unsupported"),
            "expected schema/version rejection, got: {err}"
        );
        assert!(!hits.lock().unwrap().iter().any(|p| p == "/index.json"));
        server.abort();
    }

    // Case 9: v2 200 with valid sig but malformed JSON MUST fail closed and NEVER fall back to v1.
    {
        let raw_bad_json = b"{not-valid-json".to_vec();
        let (_, bad_json_sig) = crate::agipkg::sign_detached(&raw_bad_json, &key_path).unwrap();
        let mut routes = HashMap::new();
        routes.insert("/v2/index.json".into(), (200, raw_bad_json));
        routes.insert("/v2/index.json.sig".into(), (200, bad_json_sig));
        routes.insert("/index.json".into(), (200, v1_body.clone()));
        routes.insert("/index.json.sig".into(), (200, v1_sig.clone()));
        let (base, hits, server) = spawn_market_http_server(routes).await;
        let idx = MarketIndexConfig {
            url: format!("{base}/v2/index.json"),
            public_key: Some(pubkey_b64.clone()),
            ..default_github_index()
        };
        let err = market
            .fetch_remote_index_with_fallback(
                &idx,
                policy.clone(),
                Some(&format!("{base}/index.json")),
            )
            .await
            .unwrap_err();
        assert!(err.contains("decode JSON"), "{err}");
        assert!(!hits.lock().unwrap().iter().any(|p| p == "/index.json"));
        server.abort();
    }

    // Case 10: v2 500/503/403 MUST NOT fall back to v1.
    for status in [403u16, 500u16, 503u16] {
        let mut routes = HashMap::new();
        routes.insert("/v2/index.json".into(), (status, b"err".to_vec()));
        routes.insert("/index.json".into(), (200, v1_body.clone()));
        routes.insert("/index.json.sig".into(), (200, v1_sig.clone()));
        let (base, hits, server) = spawn_market_http_server(routes).await;
        let idx = MarketIndexConfig {
            url: format!("{base}/v2/index.json"),
            public_key: Some(pubkey_b64.clone()),
            ..default_github_index()
        };
        let err = market
            .fetch_remote_index_with_fallback(
                &idx,
                policy.clone(),
                Some(&format!("{base}/index.json")),
            )
            .await
            .unwrap_err();
        assert!(err.contains(&format!("HTTP {status}")), "{err}");
        assert_eq!(*hits.lock().unwrap(), vec!["/v2/index.json"]);
        server.abort();
    }
}

#[tokio::test]
async fn stale_cache_never_masks_signature_or_unknown_schema_errors() {
    assert!(!cache::allows_stale_fallback(
        "index signature verification failed: bad sig"
    ));
    assert!(!cache::allows_stale_fallback(
        "$.schema_version: unsupported index schema_version 99, expected 1 or 2"
    ));
    assert!(!cache::allows_stale_fallback(
        "$.version: unsupported index format 3, expected 1"
    ));
    assert!(cache::allows_stale_fallback(
        "MARKET_UNAVAILABLE: example.org HTTP 503"
    ));

    // End-to-end cached_index verification: stale on-disk cache MUST NOT mask
    // forged signatures or unknown schema versions, while HTTP 503 retains stale cache with warning.
    let policy = NetGuardPolicy::strict().with_allow_loopback(true);
    let dir = tempfile::tempdir().unwrap();
    let market = PluginMarketService::open(dir.path());
    let key_path = dir.path().join("official.key");
    let _ = crate::agipkg::keygen(&key_path).unwrap();
    let pubkey_b64 = std::fs::read_to_string(key_path.with_extension("pub")).unwrap();
    let other_key = dir.path().join("other.key");
    let _ = crate::agipkg::keygen(&other_key).unwrap();

    let valid_v1 = serde_json::json!({
        "version": 1,
        "packages": [{
            "id": "demo.cached",
            "name": "Cached",
            "version": "1.0.0",
            "versions": [{
                "version": "1.0.0",
                "sha256": "a".repeat(64),
                "signer_key_id": "b".repeat(32),
                "download_url": "https://example.org/demo.cached-1.0.0.agipkg"
            }]
        }]
    });
    let unknown_schema = serde_json::json!({
        "schema_version": 99,
        "version": 1,
        "packages": []
    });
    let (v1_body, _) = signed_test_index_fixture(&key_path, &valid_v1);
    let (_, forged_sig) = signed_test_index_fixture(&other_key, &valid_v1);
    let (unknown_body, unknown_sig) = signed_test_index_fixture(&key_path, &unknown_schema);

    let mut routes = HashMap::new();
    routes.insert("/forged/index.json".into(), (200, v1_body));
    routes.insert("/forged/index.json.sig".into(), (200, forged_sig));
    routes.insert("/unknown/index.json".into(), (200, unknown_body));
    routes.insert("/unknown/index.json.sig".into(), (200, unknown_sig));
    routes.insert("/down/index.json".into(), (503, b"unavailable".to_vec()));
    let (base, _, server) = spawn_market_http_server(routes).await;

    let seed_stale_cache = |idx: &MarketIndexConfig| {
        let record = CachedIndexFile {
            fetched_at_secs: 0,
            items: parse_dsh_v1_index(&valid_v1, &idx.id, &idx.url).unwrap(),
            host_releases: Vec::new(),
        };
        std::fs::create_dir_all(&market.cache_dir).unwrap();
        std::fs::write(market.cache_path(idx), serde_json::to_vec(&record).unwrap()).unwrap();
    };

    let forged_idx = MarketIndexConfig {
        id: "forged".into(),
        url: format!("{base}/forged/index.json"),
        public_key: Some(pubkey_b64.clone()),
        ..default_github_index()
    };
    let unknown_idx = MarketIndexConfig {
        id: "unknown".into(),
        url: format!("{base}/unknown/index.json"),
        public_key: Some(pubkey_b64.clone()),
        ..default_github_index()
    };
    let down_idx = MarketIndexConfig {
        id: "down".into(),
        url: format!("{base}/down/index.json"),
        public_key: Some(pubkey_b64),
        ..default_github_index()
    };
    *market.indexes.write().unwrap() =
        vec![forged_idx.clone(), unknown_idx.clone(), down_idx.clone()];
    seed_stale_cache(&forged_idx);
    seed_stale_cache(&unknown_idx);
    seed_stale_cache(&down_idx);

    let forged_err = market
        .cached_index_with_policy(&forged_idx, false, policy.clone())
        .await
        .unwrap_err();
    assert!(forged_err.contains("signature"), "{forged_err}");

    let unknown_err = market
        .cached_index_with_policy(&unknown_idx, false, policy.clone())
        .await
        .unwrap_err();
    assert!(unknown_err.contains("schema_version"), "{unknown_err}");

    let (stale_items, _, warnings) = market
        .cached_index_with_policy(&down_idx, false, policy)
        .await
        .unwrap();
    assert_eq!(stale_items.len(), 1);
    assert_eq!(warnings.len(), 1);
    server.abort();
}
