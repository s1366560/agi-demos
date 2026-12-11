//! Unit tests for `secret_store` key encoding, scrub/hydrate round-trip, and Debug redaction.

use super::*;

#[test]
fn key_encoding_is_deterministic_collision_free_and_vault_safe() {
    assert_eq!(bearer_token_key("github"), "mcp.github.bearer_token");
    assert_eq!(
        env_key("agistack_browser", "GITHUB_TOKEN"),
        "mcp.agistack_browser.env.GITHUB_TOKEN"
    );
    assert_eq!(
        header_key("srv-1", "X-Api-Key"),
        "mcp.srv-1.header.X-Api-Key"
    );

    let tricky = [
        "org/srv:1",
        "foo..bar",
        ".leading",
        "trailing.",
        "a:b",
        "a/b",
        "a_b",
        "has space\nctrl",
        &"x".repeat(250),
    ];
    let mut seen = BTreeSet::new();
    for name in tricky {
        let k1 = bearer_token_key(name);
        let k2 = env_key(name, name);
        let k3 = header_key(name, name);
        for k in [&k1, &k2, &k3] {
            validate_mcp_secret_key(k)
                .unwrap_or_else(|e| panic!("key '{k}' failed validation: {e}"));
            assert!(k.len() <= MAX_MCP_SECRET_KEY_LEN);
            assert!(!k.contains(':'));
            assert!(!k.contains(".."));
            assert!(!k.contains('/'));
            assert!(!k.chars().any(char::is_control));
        }
        assert!(seen.insert(k1), "collision detected for {name}");
    }

    for tampered in [
        "",
        "other.key",
        "mcp.",
        "mcp.foo.",
        "mcp.foo..bar",
        "mcp.foo:bar",
        "mcp.foo/bar",
        "mcp.foo\nbar",
    ] {
        assert!(
            validate_mcp_secret_key(tampered).is_err(),
            "expected tampered key '{tampered}' to fail"
        );
    }
}

#[tokio::test]
async fn scrub_and_hydrate_round_trip_all_transports_without_plaintext_on_disk() {
    let store = InMemoryMcpSecretStore::new();
    let configs = vec![
        McpServerConfig {
            name: "stdio-srv".into(),
            transport: McpTransportConfig::Stdio {
                command: "echo".into(),
                args: vec!["ok".into()],
                env: BTreeMap::from([
                    ("API_KEY".into(), "env-secret-abc".into()),
                    ("EMPTY_VAR".into(), String::new()),
                ]),
                cwd: None,
            },
            call_timeout_ms: 15_000,
            enabled: true,
        },
        McpServerConfig {
            name: "http-srv".into(),
            transport: McpTransportConfig::StreamableHttp {
                url: "https://mcp.example.com/rpc".into(),
                bearer_token: Some("tok-http-secret".into()),
                headers: BTreeMap::from([
                    ("X-Custom".into(), "hdr-secret-xyz".into()),
                    ("X-Empty".into(), String::new()),
                ]),
            },
            call_timeout_ms: 20_000,
            enabled: true,
        },
        McpServerConfig {
            name: "ws-srv".into(),
            transport: McpTransportConfig::WebSocket {
                url: "wss://mcp.example.com/ws".into(),
                bearer_token: Some("tok-ws-secret".into()),
            },
            call_timeout_ms: 25_000,
            enabled: false,
        },
    ];

    let mut persisted_list = Vec::new();
    for cfg in &configs {
        let (persisted, secrets) = plan_scrubbed_config(cfg).unwrap();
        for (k, v) in secrets {
            store.set_secret(&k, &v).await.unwrap();
        }
        persisted_list.push(persisted);
    }

    let json = serde_json::to_string_pretty(&persisted_list).unwrap();
    for secret in [
        "env-secret-abc",
        "tok-http-secret",
        "hdr-secret-xyz",
        "tok-ws-secret",
    ] {
        assert!(
            !json.contains(secret),
            "serialized persisted config MUST NOT contain secret {secret}: {json}"
        );
    }
    assert!(json.contains("env_secret_keys"));
    assert!(json.contains("empty_env_keys"));
    assert!(json.contains("bearer_token_secret_key"));
    assert!(json.contains("header_secret_keys"));
    assert!(json.contains("empty_header_keys"));

    // Hydrate back and compare every secret value & empty value.
    for (persisted, orig) in persisted_list.iter().zip(configs.iter()) {
        let hydrated = hydrate_persisted_config(persisted, Some(&store))
            .await
            .unwrap();
        assert_eq!(hydrated.name, orig.name);
        assert_eq!(hydrated.enabled, orig.enabled);
        match (&hydrated.transport, &orig.transport) {
            (
                McpTransportConfig::Stdio { env: got, .. },
                McpTransportConfig::Stdio { env: want, .. },
            ) => assert_eq!(got, want),
            (
                McpTransportConfig::StreamableHttp {
                    bearer_token: gt,
                    headers: gh,
                    ..
                },
                McpTransportConfig::StreamableHttp {
                    bearer_token: wt,
                    headers: wh,
                    ..
                },
            ) => {
                assert_eq!(gt, wt);
                assert_eq!(gh, wh);
            }
            (
                McpTransportConfig::WebSocket {
                    bearer_token: gt, ..
                },
                McpTransportConfig::WebSocket {
                    bearer_token: wt, ..
                },
            ) => assert_eq!(gt, wt),
            _ => panic!("transport variant mismatch"),
        }
    }
}

#[test]
fn custom_debug_never_exposes_mcp_secrets() {
    let cfgs = [
        McpTransportConfig::Stdio {
            command: "node".into(),
            args: vec![],
            env: BTreeMap::from([("SECRET_KEY".into(), "super-secret-env-99".into())]),
            cwd: None,
        },
        McpTransportConfig::StreamableHttp {
            url: "https://example.com/mcp".into(),
            bearer_token: Some("super-secret-bearer-88".into()),
            headers: BTreeMap::from([("X-Auth".into(), "super-secret-hdr-77".into())]),
        },
        McpTransportConfig::WebSocket {
            url: "wss://example.com/mcp".into(),
            bearer_token: Some("super-secret-ws-66".into()),
        },
    ];
    for cfg in cfgs {
        let dbg = format!("{cfg:?}");
        assert!(dbg.contains("[REDACTED]"));
        for secret in [
            "super-secret-env-99",
            "super-secret-bearer-88",
            "super-secret-hdr-77",
            "super-secret-ws-66",
        ] {
            assert!(!dbg.contains(secret), "Debug output leaked {secret}: {dbg}");
        }
    }
}
