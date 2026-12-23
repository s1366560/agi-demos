use std::sync::Arc;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_runtime::HostKernel;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::agipkg;
use crate::manager::PluginManager;
use crate::market::{MarketIndexConfig, MarketIndexKind};
use crate::TrustedPublisherStore;

#[tokio::test]
async fn inspect_spec_prefers_newer_remote_market_release_over_curated_fallback() {
    let mut net_policy = GlobalNetworkPolicyConfig::unrestricted();
    net_policy.allow_loopback = true;
    net_policy.allow_private_ips = true;
    net_policy.allow_redirects = true;

    with_global_policy_async(net_policy, || async {
        let dir = tempfile::tempdir().unwrap();
        let pkg_src = dir.path().join("text-metrics-2.0.1");
        std::fs::create_dir_all(pkg_src.join("backend")).unwrap();
        let manifest = json!({
            "schema_version": "2.1",
            "id": "agistack-plugin-text-metrics",
            "name": "Text Metrics & Token Estimator",
            "version": "2.0.1",
            "description": "Signed v2.0.1 market release",
            "category": "productivity",
            "compatibility": { "host_api": "^0.2.0", "platforms": ["*"] },
            "runtime": { "kind": "wasm_js", "entry": "backend/index.js" },
            "permissions": { "required": [], "optional": [] }
        });
        std::fs::write(
            pkg_src.join("agistack-plugin.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(
            pkg_src.join("backend/index.js"),
            "export default { activate() {} };\n",
        )
        .unwrap();

        let key_path = dir.path().join("publisher.key");
        agipkg::keygen(&key_path).unwrap();
        let pub_text = std::fs::read_to_string(key_path.with_extension("pub")).unwrap();
        let pkg_file = dir.path().join("agistack-plugin-text-metrics-2.0.1.agipkg");
        agipkg::pack(&pkg_src, &pkg_file).unwrap();
        agipkg::sign(&pkg_file, &key_path).unwrap();
        let signed_pkg = std::fs::read(&pkg_file).unwrap();
        let pkg_sha = agipkg::sha256(&signed_pkg);

        let data_dir = dir.path().join("data");
        let kernel = HostKernel::new("cloud");
        let pm = PluginManager::new(
            "cloud",
            &data_dir,
            kernel,
            Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new()),
        );
        let pub_record = TrustedPublisherStore::for_profile(&pm.profile_dir)
            .add(&pub_text, Some("Test Publisher".to_string()))
            .unwrap();

        let pkg_route = "/agistack-plugin-text-metrics-2.0.1.agipkg".to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bound_addr = listener.local_addr().unwrap();
        let pkg_url = format!("http://{bound_addr}{pkg_route}");
        let index_json = json!({
            "version": 1,
            "packages": [{
                "id": "agistack-plugin-text-metrics",
                "name": "Text Metrics & Token Estimator",
                "version": "2.0.1",
                "description": "Signed v2.0.1 market release",
                "author": "AGI Stack Official",
                "category": "productivity",
                "kind": "wasm_js",
                "engine_range": "^0.2.0",
                "platforms": ["*"],
                "versions": [{
                    "version": "2.0.1",
                    "signer_key_id": pub_record.key_id,
                    "download_url": pkg_url,
                    "sha256": pkg_sha,
                }]
            }]
        });
        let index_body = serde_json::to_vec(&index_json).unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let idx = index_body.clone();
                let p_path = pkg_route.clone();
                let pkg = signed_pkg.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let target = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    let (status, content_type, body): (&str, &str, &[u8]) =
                        if target == "/index.json" {
                            ("200 OK", "application/json", &idx)
                        } else if target == p_path {
                            ("200 OK", "application/octet-stream", &pkg)
                        } else {
                            ("404 Not Found", "text/plain", b"not found")
                        };
                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        pm.replace_indexes(vec![MarketIndexConfig {
            id: "test-remote".into(),
            name: "Test Remote".into(),
            url: format!("http://{bound_addr}/index.json"),
            kind: MarketIndexKind::DshV1,
            enabled: true,
            priority: 10,
            public_key: None,
        }])
        .unwrap();
        let refreshed = pm.refresh_indexes(Some("test-remote")).await;
        assert!(refreshed.iter().all(|r| r.ok), "refresh failed: {refreshed:?}");

        let report = pm
            .inspect_spec("agistack-plugin-text-metrics")
            .await
            .expect("inspect_spec must succeed");
        assert_eq!(
            report.version, "2.0.1",
            "inspect_spec must inspect the remote market v2.0.1 package (matching install), not builtin v2.0.0"
        );
        assert!(report.package_sha256.is_some());
        assert_eq!(
            report.signer_key_id.as_deref(),
            Some(pub_record.key_id.as_str())
        );
        assert!(report.trusted);

        server.abort();
    })
    .await;
}
