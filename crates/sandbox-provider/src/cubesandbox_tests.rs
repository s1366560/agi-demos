use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_runtime::SandboxExecRequest;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::*;
use crate::mock_provider::MockCloudSandboxProvider;
use crate::provider::{SandboxCreateSpec, SandboxProviderRegistry};
use crate::session_manager::{SessionSandboxConfig, SessionSandboxManager};

#[test]
fn cubesandbox_rejects_metadata_and_disallowed_schemes_ssrf() {
    for bad_url in [
        "http://169.254.169.254/latest/meta-data",
        "http://metadata.google.internal/",
        "file:///etc/passwd",
        "ftp://example.com/file",
    ] {
        let err = match CubeSandboxProvider::new(CubeSandboxConfig {
            api_url: bad_url.into(),
            ..Default::default()
        }) {
            Ok(_) => panic!("expected '{bad_url}' to be rejected"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("SSRF_DENIED"),
            "expected SSRF_DENIED for '{bad_url}', got: {err}"
        );
    }

    let proxy_err = match CubeSandboxProvider::new(CubeSandboxConfig {
        api_url: "http://127.0.0.1:3000".into(),
        proxy_node_ip: Some("169.254.169.254".into()),
        proxy_port: 80,
        ..Default::default()
    }) {
        Ok(_) => panic!("expected metadata proxy_node_ip to be rejected"),
        Err(err) => err,
    };
    assert!(proxy_err.to_string().contains("SSRF_DENIED"));
}

#[tokio::test]
async fn cubesandbox_blocks_http_redirect_ssrf() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let target_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&target_hits);
        let target_app = Router::new().route(
            "/secret",
            get(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, "leaked")
                }
            }),
        );
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(target_listener, target_app).await;
        });

        let redirect_url = format!("http://127.0.0.1:{target_port}/secret");
        let redirect_app = Router::new().route(
            "/sandboxes",
            post(move || {
                let dest = redirect_url.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, dest)]) }
            }),
        );
        let redir_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_port = redir_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(redir_listener, redirect_app).await;
        });

        let provider = CubeSandboxProvider::new(CubeSandboxConfig {
            api_url: format!("http://127.0.0.1:{redir_port}"),
            ..Default::default()
        })
        .unwrap();

        let err = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(err, SandboxProviderError::Unavailable(_, _)));
        assert_eq!(
            target_hits.load(Ordering::SeqCst),
            0,
            "redirect target must receive zero hits"
        );
    })
    .await;
}

#[tokio::test]
async fn cubesandbox_fails_fast_on_unreachable_endpoint_and_triggers_fallback() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        // Bind and immediately drop a TCP listener to obtain a guaranteed-closed loopback port.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);

        let cube = Arc::new(
            CubeSandboxProvider::new(CubeSandboxConfig {
                api_url: format!("http://127.0.0.1:{closed_port}"),
                ..Default::default()
            })
            .unwrap(),
        );
        let err = cube
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, SandboxProviderError::Transport(_)),
            "expected Transport error on closed port, got: {err:?}"
        );

        let tmp = tempfile::tempdir().unwrap();
        let fallback = Arc::new(MockCloudSandboxProvider::with_id(
            "docker",
            "Mock Docker Fallback",
            tmp.path().to_path_buf(),
        ));
        let registry = SandboxProviderRegistry::new();
        registry.register(Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>);
        registry.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

        let manager = SessionSandboxManager::new(
            registry,
            cube,
            SessionSandboxConfig {
                fallback_provider: Some("docker".into()),
                fallback_enabled: true,
                ..Default::default()
            },
        );
        let res = manager
            .exec_for_session(
                "t1",
                Some("s1"),
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["fallback-ok".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(res.backend.as_deref(), Some("docker"));
        assert_eq!(res.stdout.trim(), "fallback-ok");
        assert!(manager.fallback_status().degraded);
    })
    .await;
}

#[tokio::test]
async fn cubesandbox_bounds_oversized_stdout_and_sets_truncated() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let big_stdout = "A".repeat(512 * 1024);
        let big_b64 = base64::engine::general_purpose::STANDARD.encode(big_stdout.as_bytes());
        let app = Router::new()
            .route(
                "/sandboxes",
                post(|| async {
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "sandboxID": "sbx-big",
                            "templateID": "base",
                            "envdAccessToken": "tok",
                            "domain": "cube.local"
                        })),
                    )
                }),
            )
            .route("/health", get(|| async { StatusCode::NO_CONTENT }))
            .route(
                "/process.Process/Start",
                post(move |Json(body): Json<Value>| {
                    let unary = big_stdout.clone();
                    let ndjson_b64 = big_b64.clone();
                    async move {
                        let cmd = body["process"]["args"][2].as_str().unwrap_or("");
                        if cmd.contains("ndjson") {
                            let payload = format!(
                                "{}\n{}\n{}\n",
                                json!({ "event": { "start": { "pid": 4242 } } }),
                                json!({ "event": { "data": { "stdout": ndjson_b64 } } }),
                                json!({ "event": { "end": { "exitCode": 0 } } }),
                            );
                            (StatusCode::OK, payload).into_response()
                        } else {
                            Json(json!({
                                "exitCode": 0,
                                "stdout": unary,
                                "stderr": ""
                            }))
                            .into_response()
                        }
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let provider = CubeSandboxProvider::new(CubeSandboxConfig {
            api_url: format!("http://127.0.0.1:{port}"),
            domain: "cube.local".into(),
            proxy_node_ip: Some("127.0.0.1".into()),
            proxy_port: port,
            proxy_scheme: Some("http".into()),
            ..Default::default()
        })
        .unwrap();

        let inst = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                ..Default::default()
            })
            .await
            .unwrap();

        // 1. Unary JSON oversized response
        let unary_res = provider
            .exec(
                &inst.sandbox_id,
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["unary".into()],
                    max_output_bytes: Some(4096),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(unary_res.stdout.len() <= 4096);
        assert!(unary_res.stdout_truncated);

        // 2. NDJSON oversized response
        let ndjson_res = provider
            .exec(
                &inst.sandbox_id,
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["ndjson".into()],
                    max_output_bytes: Some(4096),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(ndjson_res.stdout.len() <= 4096);
        assert!(ndjson_res.stdout_truncated);
    })
    .await;
}

#[tokio::test]
async fn cubesandbox_sends_remote_kill_signal_on_timeout() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        #[derive(Clone, Default)]
        struct KillMockState {
            kills: Arc<Mutex<Vec<Value>>>,
            tags: Arc<Mutex<Vec<String>>>,
        }

        let mock_state = KillMockState::default();
        let recorded_kills = Arc::clone(&mock_state.kills);
        let recorded_tags = Arc::clone(&mock_state.tags);

        let app = Router::new()
            .route(
                "/sandboxes",
                post(|| async {
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "sandboxID": "sbx-slow",
                            "templateID": "base",
                            "envdAccessToken": "tok",
                            "domain": "cube.local"
                        })),
                    )
                }),
            )
            .route("/health", get(|| async { StatusCode::NO_CONTENT }))
            .route(
                "/process.Process/Start",
                post(
                    |State(st): State<KillMockState>, Json(body): Json<Value>| async move {
                        if let Some(tag) = body.get("tag").and_then(Value::as_str) {
                            st.tags.lock().await.push(tag.to_string());
                        }
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        Json(json!({ "exitCode": 0, "stdout": "", "stderr": "" }))
                    },
                ),
            )
            .route(
                "/process.Process/SendSignal",
                post(
                    |State(st): State<KillMockState>, Json(body): Json<Value>| async move {
                        st.kills.lock().await.push(body);
                        StatusCode::OK
                    },
                ),
            )
            .with_state(mock_state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let provider = CubeSandboxProvider::new(CubeSandboxConfig {
            api_url: format!("http://127.0.0.1:{port}"),
            domain: "cube.local".into(),
            proxy_node_ip: Some("127.0.0.1".into()),
            proxy_port: port,
            proxy_scheme: Some("http".into()),
            ..Default::default()
        })
        .unwrap();

        let inst = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                ..Default::default()
            })
            .await
            .unwrap();

        let res = provider
            .exec(
                &inst.sandbox_id,
                SandboxExecRequest {
                    command: "sleep".into(),
                    args: vec!["5".into()],
                    timeout_ms: Some(500),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(res.timed_out);
        assert_eq!(res.exit_code, 124);

        let kills = recorded_kills.lock().await;
        let tags = recorded_tags.lock().await;
        assert_eq!(kills.len(), 1, "expected SendSignal call on timeout");
        assert_eq!(kills[0]["signal"], "SIGNAL_SIGKILL");
        assert_eq!(
            kills[0]["process"]["tag"].as_str(),
            tags.first().map(String::as_str)
        );
    })
    .await;
}
