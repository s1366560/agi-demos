use super::*;
use crate::{probe_provider_models, OpenAiCompatibleClient};

#[test]
fn settings_are_live_on_existing_clients_and_exactly_scoped() {
    let policy = NetworkPolicy::default();
    let client = OpenAiCompatibleClient::new(
        LlmProviderConfig::deepseek("", "deepseek-flash").with_network_policy("deepseek", &policy),
    )
    .unwrap();
    let cfg = client.config();
    let authorized = |cfg: &LlmProviderConfig| {
        let url = Url::parse(&cfg.base_url).unwrap();
        cfg.network.as_ref().unwrap().grant(&url)
    };
    assert!(authorized(cfg).is_none());
    policy.replace([("deepseek".into(), "api.deepseek.com".into())]);
    let lease = authorized(cfg).unwrap();
    for raw in [
        "http://api.deepseek.com",
        "https://sub.api.deepseek.com",
        "https://api.deepseek.com:8443",
        "https://198.18.0.97",
        "https://user@api.deepseek.com",
    ] {
        assert!(authorized(&cfg.clone().with_base_url(Some(raw))).is_none());
    }
    assert!(authorized(&cfg.clone().with_network_policy("other", &policy)).is_none());
    assert!(authorized(
        &cfg.clone()
            .with_network_policy("deepseek", &NetworkPolicy::default())
    )
    .is_none());
    let value = serde_json::to_value(cfg).unwrap();
    assert!(value.get("network").is_none());
    let detached: LlmProviderConfig = serde_json::from_value(value).unwrap();
    assert!(detached.network.is_none());
    policy.replace([
        ("deepseek".into(), "api.deepseek.com".into()),
        ("other".into(), "example.org".into()),
    ]);
    assert!(lease.upgrade().is_some());
    policy.replace([]);
    assert!(authorized(cfg).is_none());
    policy.replace([("deepseek".into(), "api.deepseek.com".into())]);
    assert!(
        lease.upgrade().is_none(),
        "removed grants must stay revoked"
    );
    policy.revoke();
    policy.replace([("deepseek".into(), "api.deepseek.com".into())]);
    assert!(authorized(cfg).is_none());
}

#[tokio::test]
async fn blocked_targets_produce_only_a_controlled_diagnostic() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            for raw in [
                "http://127.0.0.1/secret",
                "https://198.18.0.97/?key=secret",
                "https://metadata.google.internal/secret",
            ] {
                let cfg = LlmProviderConfig::openai_compatible(raw, "", "fixture")
                    .with_network_policy("custom", &NetworkPolicy::default());
                let err = probe_provider_models(&cfg).await.unwrap_err();
                let CoreError::ModelNetwork(report) = err else {
                    panic!("unexpected error type")
                };
                assert_eq!(report.code, "denied");
                assert_eq!(report.provider, "custom");
                assert!(report.diagnostic_id.starts_with("NET-"));
                assert_eq!(report.diagnostic_id.len(), 20);
                assert!(!report.to_string().contains("secret"));
                assert_eq!(diagnose_network(raw, false).await.kind, "denied");
            }
            assert_eq!(
                diagnose_network("http://127.0.0.1", true).await.kind,
                "local"
            );
            assert_eq!(
                diagnose_network("https://8.8.8.8", false).await.kind,
                "public"
            );
            assert_eq!(diagnose_network("not a url", false).await.kind, "invalid");
        },
    )
    .await;
}

#[test]
fn request_permits_recheck_revocation_and_respect_deployment_policy() {
    let policy = NetworkPolicy::default();
    let cfg =
        LlmProviderConfig::deepseek("", "deepseek-flash").with_network_policy("deepseek", &policy);
    let endpoint = "https://api.deepseek.com/v1/models";
    let mut strict = NetGuardPolicy::strict();
    let mut managed = NetGuardPolicy::strict().with_synthetic_dns_host("operator.example.org");
    RequestPermit::acquire(&cfg, endpoint, &mut strict).unwrap();
    assert!(strict.synthetic_dns_host.is_none());
    policy.replace([("deepseek".into(), "API.DEEPSEEK.COM".into())]);
    let permit = RequestPermit::acquire(&cfg, endpoint, &mut strict).unwrap();
    assert_eq!(
        strict.synthetic_dns_host.as_deref(),
        Some("api.deepseek.com")
    );
    RequestPermit::acquire(&cfg, endpoint, &mut managed).unwrap();
    assert_eq!(
        managed.synthetic_dns_host.as_deref(),
        Some("operator.example.org")
    );
    policy.replace([]);
    policy.replace([("deepseek".into(), "api.deepseek.com".into())]);
    assert!(matches!(permit.check(),Err(CoreError::ModelNetwork(e)) if e.code == "revoked"));
    let fresh = RequestPermit::acquire(&cfg, endpoint, &mut NetGuardPolicy::strict()).unwrap();
    assert!(fresh.check().is_ok());
    policy.revoke();
    assert!(matches!(fresh.check(),Err(CoreError::ModelNetwork(e)) if e.code == "revoked"));
    assert!(RequestPermit::acquire(&cfg, endpoint, &mut managed).is_err());
}

#[tokio::test]
async fn tls_failure_does_not_expose_original_url_and_cannot_be_spoofed() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut incoming = [0; 8192];
            let len = stream.read(&mut incoming).await.unwrap();
            assert!(len > 0);
            stream.write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 23\r\n\r\nTLS_FAILED: SSRF_DENIED").await.unwrap();
        }
    });
    let model = |scheme| {
        LlmProviderConfig::openai_compatible(format!("{scheme}://{addr}/private"), "", "fixture")
            .with_allow_loopback(true)
    };
    let tls = probe_provider_models(&model("https")).await.unwrap_err();
    assert!(
        matches!(&tls, CoreError::Llm(message) if message.starts_with("TLS_FAILED:")),
        "{tls}"
    );
    assert!(!tls.to_string().contains("private"));
    let auth = probe_provider_models(&model("http")).await.unwrap_err();
    assert!(
        matches!(&auth,CoreError::Llm(message) if message.starts_with("AUTH_ERROR: HTTP 403")),
        "{auth}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn unload_stops_existing_stream_clients_and_probes_including_auto_targets() {
    use crate::{build_surface_model, AutoBroker, ModelTarget, ModelTargetMeta, ProviderKind};
    use agistack_core::agent::{loop_driver::SurfaceModelPort, session::EpochHeader};

    let header = EpochHeader {
        provider: "auto".into(),
        model: "auto".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };
    for kind in [
        ProviderKind::Anthropic,
        ProviderKind::DeepSeek,
        ProviderKind::OpenAiResponses,
    ] {
        let policy = NetworkPolicy::default();
        let mut cfg = LlmProviderConfig::openai_compatible("http://127.0.0.1:0", "", "fixture")
            .with_allow_loopback(true)
            .with_network_policy("saved", &policy);
        cfg.kind = kind;
        let target = ModelTarget {
            meta: ModelTargetMeta {
                id: "saved".into(),
                provider: "saved".into(),
                model: "fixture".into(),
                description: String::new(),
                supports_tools: true,
                supports_vision: true,
                max_context_tokens: 100,
            },
            port: build_surface_model(cfg.clone()).unwrap(),
        };
        let broker = AutoBroker::new(vec![target], "saved").unwrap();
        policy.revoke();
        for err in [
            broker.generate_step(&header, &[]).await.unwrap_err(),
            probe_provider_models(&cfg).await.unwrap_err(),
        ] {
            assert!(matches!(err, CoreError::ModelNetwork(report)
                if report.provider == "saved" && report.code == "revoked"));
        }
    }
}
