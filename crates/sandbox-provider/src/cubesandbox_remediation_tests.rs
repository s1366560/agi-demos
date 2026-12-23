//! M1B Iteration 2 regression tests for `CubeSandboxProvider`:
//! - Defect 2: oversized unary JSON & NDJSON preserving non-zero `exitCode`, truncation flags,
//!   UTF-8 boundaries, and spoof resistance
//! - Defect 3: `reconfigure()` preserving cached `instances` when `api_url` matches and clearing
//!   when `api_url` changes
//! - Defect 6: `cube_exec_connect_timeout` strictly below `exec_timeout_ms` + HTTP 502/503/504
//!   outage classification triggering mid-session fallback across `exec` and all `fs_op` kinds

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_runtime::{SandboxExecRequest, SandboxFsOp, SandboxFsRequest};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value};

use super::*;
use crate::cubesandbox_http::{cube_exec_connect_timeout, parse_envd_process_response_bounded};
use crate::mock_provider::MockCloudSandboxProvider;
use crate::provider::{SandboxCreateSpec, SandboxProviderRegistry};
use crate::session_manager::{SessionSandboxConfig, SessionSandboxManager};

#[test]
fn truncated_unary_json_preserves_nonzero_exit_code_and_marks_unseen_stderr_truncated() {
    let huge_stdout = "X".repeat(200 * 1024);
    let payload = format!(r#"{{"exitCode":42,"stdout":"{huge_stdout}","stderr":""}}"#);
    let wire_cut = &payload.as_bytes()[..77_824];
    let parsed = parse_envd_process_response_bounded(wire_cut, true, 4096);
    assert_eq!(parsed.exit_code, 42);
    assert_eq!(parsed.stdout.len(), 4096);
    assert!(parsed.stdout_truncated);
    assert!(parsed.stderr_truncated);
}

#[test]
fn truncated_unary_json_without_recoverable_exit_code_returns_minus_one() {
    let huge_stdout = "Z".repeat(200 * 1024);
    let payload = format!(r#"{{"stdout":"{huge_stdout}","exitCode":7}}"#);
    let wire_cut = &payload.as_bytes()[..4096];
    let parsed = parse_envd_process_response_bounded(wire_cut, true, 1024);
    assert_eq!(
        parsed.exit_code, -1,
        "truncated unary JSON without parsed exitCode must return -1, never 0"
    );
    assert_eq!(parsed.stdout.len(), 1024);
    assert!(parsed.stdout_truncated);
    assert!(parsed.stderr_truncated);
}

#[test]
fn truncated_unary_json_huge_stderr_before_stdout_marks_stdout_truncated() {
    let huge_stderr = "E".repeat(80 * 1024);
    let payload =
        format!(r#"{{"exitCode":0,"stderr":"{huge_stderr}","stdout":"IMPORTANT_STDOUT_DATA"}}"#);
    let wire_cut = &payload.as_bytes()[..68_608];
    let parsed = parse_envd_process_response_bounded(wire_cut, true, 1024);
    assert_eq!(parsed.exit_code, 0);
    assert_eq!(parsed.stderr.len(), 1024);
    assert!(parsed.stderr_truncated);
    assert!(
        parsed.stdout_truncated,
        "unseen stdout after wire-truncated stderr must be marked stdout_truncated=true"
    );
}

#[test]
fn truncated_unary_json_utf8_boundary_and_spoofed_keys_safe() {
    // 1. Multi-byte UTF-8 boundary (3-byte CJK char at 1024 -> 1023 valid bytes).
    let cjk = "\u{4E2D}".repeat(30_000);
    let payload = format!(r#"{{"exitCode":3,"stdout":"{cjk}","stderr":""}}"#);
    let parsed = parse_envd_process_response_bounded(&payload.as_bytes()[..40_000], true, 1024);
    assert_eq!(parsed.exit_code, 3);
    assert_eq!(parsed.stdout.len(), 1023);
    assert!(parsed.stdout_truncated);

    // 2. Escaped spoofed keys inside stdout must never fool the depth-1 scanner.
    let pad = "a".repeat(20_000);
    let spoofed = format!(
        r#"{{"exitCode":9,"stdout":"prefix \"stderr\":\"spoofed\" \"exitCode\":0 {pad}"}}"#
    );
    let parsed_spoof =
        parse_envd_process_response_bounded(&spoofed.as_bytes()[..10_000], true, 1024);
    assert_eq!(parsed_spoof.exit_code, 9);
    assert!(
        parsed_spoof.stderr.is_empty(),
        "escaped stderr inside stdout must not be extracted"
    );
    assert!(parsed_spoof.stdout_truncated);
    assert!(parsed_spoof.stderr_truncated);
}

#[tokio::test]
async fn oversized_multiline_and_single_line_ndjson_preserve_nonzero_exit_code() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let chunk_b64 =
            base64::engine::general_purpose::STANDARD.encode("M".repeat(2048).as_bytes());
        let single_b64 =
            base64::engine::general_purpose::STANDARD.encode("S".repeat(512 * 1024).as_bytes());

        let app = Router::new()
            .route(
                "/sandboxes",
                post(|| async {
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "sandboxID": "sbx-ndjson-exit",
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
                    let c_b64 = chunk_b64.clone();
                    let s_b64 = single_b64.clone();
                    async move {
                        let cmd = body["process"]["args"][2].as_str().unwrap_or("");
                        if cmd.contains("multiline") {
                            let mut payload = String::new();
                            payload.push_str(&format!(
                                "{}\n",
                                json!({ "event": { "start": { "pid": 1001 } } })
                            ));
                            for _ in 0..200 {
                                payload.push_str(&format!(
                                    "{}\n",
                                    json!({ "event": { "data": { "stdout": c_b64 } } })
                                ));
                            }
                            payload.push_str(&format!(
                                "{}\n",
                                json!({ "event": { "end": { "exitCode": 7 } } })
                            ));
                            (StatusCode::OK, payload).into_response()
                        } else {
                            let payload = format!(
                                "{}\n{}\n{}\n",
                                json!({ "event": { "start": { "pid": 1002 } } }),
                                json!({ "event": { "data": { "stdout": s_b64 } } }),
                                json!({ "event": { "end": { "exitCode": 7 } } }),
                            );
                            (StatusCode::OK, payload).into_response()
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

        let multi = provider
            .exec(
                &inst.sandbox_id,
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["multiline".into()],
                    max_output_bytes: Some(4096),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(multi.exit_code, 7);
        assert_eq!(multi.stdout.len(), 4096);
        assert!(multi.stdout_truncated);
        assert!(!multi.stderr_truncated);

        let single = provider
            .exec(
                &inst.sandbox_id,
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["single".into()],
                    max_output_bytes: Some(4096),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(single.exit_code, 7);
        assert_eq!(single.stdout.len(), 4096);
        assert!(single.stdout_truncated);
        assert!(!single.stderr_truncated);
    })
    .await;
}

#[test]
fn reconfigure_clears_instances_only_when_api_url_changes() {
    let provider = CubeSandboxProvider::new(CubeSandboxConfig {
        api_url: "http://127.0.0.1:3000/".into(),
        ..Default::default()
    })
    .unwrap();
    provider.instances.write().unwrap().insert(
        "sbx-1".into(),
        SandboxInstance {
            sandbox_id: "sbx-1".into(),
            provider_id: "cubesandbox".into(),
            tenant_id: "t1".into(),
            session_id: "s1".into(),
            template_id: "base".into(),
            state: SandboxState::Running,
            workdir: "/workspace".into(),
            access_token: Some("tok-live".into()),
            endpoint: Some("http://127.0.0.1:80".into()),
            created_at_ms: 1,
            last_used_at_ms: 1,
            volume_mounts: Vec::new(),
            backend: None,
            pause_snapshot_id: None,
            pause_remote_status: None,
            metadata: BTreeMap::new(),
        },
    );

    // Same normalized api_url (without trailing slash) preserves live instances & envd token.
    provider
        .reconfigure(CubeSandboxConfig {
            api_url: "http://127.0.0.1:3000".into(),
            default_template_id: "python-3.12".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(provider.cached_instance("sbx-1").is_some());
    assert_eq!(provider.config().default_template_id, "python-3.12");

    // Different api_url clears cached instances so tokens never cross clusters.
    provider
        .reconfigure(CubeSandboxConfig {
            api_url: "http://127.0.0.1:4000".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(provider.cached_instance("sbx-1").is_none());
}

#[tokio::test]
async fn exec_connect_timeout_strictly_below_exec_timeout_returns_transport_not_timed_out() {
    assert!(cube_exec_connect_timeout(500) < Duration::from_millis(500));
    assert!(cube_exec_connect_timeout(1000) < Duration::from_millis(1000));
    assert_eq!(cube_exec_connect_timeout(30_000), Duration::from_secs(3));

    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        // Accept TCP sockets and stall TLS handshake forever so reqwest's Connector hits connect_timeout.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });

        let provider = CubeSandboxProvider::new(CubeSandboxConfig {
            api_url: format!("http://127.0.0.1:{port}"),
            domain: "cube.local".into(),
            proxy_node_ip: Some("127.0.0.1".into()),
            proxy_port: port,
            proxy_scheme: Some("https".into()),
            ..Default::default()
        })
        .unwrap();
        provider.instances.write().unwrap().insert(
            "sbx-stall".into(),
            SandboxInstance {
                sandbox_id: "sbx-stall".into(),
                provider_id: "cubesandbox".into(),
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                template_id: "base".into(),
                state: SandboxState::Running,
                workdir: "/workspace".into(),
                access_token: Some("tok".into()),
                endpoint: Some(format!("https://127.0.0.1:{port}")),
                created_at_ms: 1,
                last_used_at_ms: 1,
                volume_mounts: Vec::new(),
                backend: None,
                pause_snapshot_id: None,
                pause_remote_status: None,
                metadata: BTreeMap::new(),
            },
        );

        let err = provider
            .exec(
                "sbx-stall",
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["hi".into()],
                    timeout_ms: Some(500),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, SandboxProviderError::Transport(_)),
            "stalled TLS connect under timeout_ms=500 must return Transport, got: {err:?}"
        );

        server.abort();
    })
    .await;
}

#[tokio::test]
async fn envd_http_502_503_504_map_to_unavailable_and_trigger_mid_session_fallback() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let next_status = Arc::new(AtomicUsize::new(200));
        let st_exec = Arc::clone(&next_status);
        let st_files = Arc::clone(&next_status);
        let st_fs = Arc::clone(&next_status);

        let app = Router::new()
            .route(
                "/sandboxes",
                post(|| async {
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "sandboxID": "sbx-outage",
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
                post(move || {
                    let st = Arc::clone(&st_exec);
                    async move {
                        let code = st.load(Ordering::SeqCst) as u16;
                        if code == 200 {
                            (
                                StatusCode::OK,
                                Json(json!({ "exitCode": 0, "stdout": "ok", "stderr": "" })),
                            )
                                .into_response()
                        } else {
                            (StatusCode::from_u16(code).unwrap(), "proxy backend down")
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/files",
                get({
                    let st = Arc::clone(&st_files);
                    move || {
                        let st = Arc::clone(&st);
                        async move {
                            let code = st.load(Ordering::SeqCst) as u16;
                            (StatusCode::from_u16(code).unwrap(), "outage")
                        }
                    }
                })
                .post(move || {
                    let st = Arc::clone(&st_files);
                    async move {
                        let code = st.load(Ordering::SeqCst) as u16;
                        (StatusCode::from_u16(code).unwrap(), "outage")
                    }
                }),
            )
            .route(
                "/filesystem.Filesystem/{op}",
                post(move || {
                    let st = Arc::clone(&st_fs);
                    async move {
                        let code = st.load(Ordering::SeqCst) as u16;
                        (StatusCode::from_u16(code).unwrap(), "outage")
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cube = Arc::new(
            CubeSandboxProvider::new(CubeSandboxConfig {
                api_url: format!("http://127.0.0.1:{port}"),
                domain: "cube.local".into(),
                proxy_node_ip: Some("127.0.0.1".into()),
                proxy_port: port,
                proxy_scheme: Some("http".into()),
                ..Default::default()
            })
            .unwrap(),
        );
        let inst = cube
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                ..Default::default()
            })
            .await
            .unwrap();

        // 1. 502 / 503 / 504 map to Unavailable across exec and ALL fs_op kinds (including Stat/Exists!).
        for outage in [502usize, 503, 504] {
            next_status.store(outage, Ordering::SeqCst);
            let exec_err = cube
                .exec(
                    &inst.sandbox_id,
                    SandboxExecRequest {
                        command: "echo".into(),
                        args: vec!["x".into()],
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err();
            assert!(
                matches!(exec_err, SandboxProviderError::Unavailable(_, _)),
                "HTTP {outage} on exec must map to Unavailable, got {exec_err:?}"
            );

            for op in [
                SandboxFsOp::ReadFile,
                SandboxFsOp::WriteFile,
                SandboxFsOp::Stat,
                SandboxFsOp::Exists,
                SandboxFsOp::ListDir,
                SandboxFsOp::Mkdir,
                SandboxFsOp::Delete,
            ] {
                let fs_err = cube
                    .fs_op(
                        &inst.sandbox_id,
                        SandboxFsRequest {
                            op,
                            path: "a.txt".into(),
                            session_id: Some("s1".into()),
                            sandbox_id: None,
                            provider: None,
                            content_base64: Some("YQ==".into()),
                            recursive: false,
                        },
                    )
                    .await
                    .unwrap_err();
                assert!(
                    matches!(fs_err, SandboxProviderError::Unavailable(_, _)),
                    "HTTP {outage} on {op:?} must map to Unavailable, got {fs_err:?}"
                );
            }
        }

        // 2. 400 and 500 remain Execution (never trigger fallback).
        for exec_code in [400usize, 500] {
            next_status.store(exec_code, Ordering::SeqCst);
            let err = cube
                .exec(
                    &inst.sandbox_id,
                    SandboxExecRequest {
                        command: "echo".into(),
                        args: vec!["x".into()],
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, SandboxProviderError::Execution(_)),
                "HTTP {exec_code} must remain Execution, got {err:?}"
            );
        }

        // 3. Mid-session HTTP 503 inside SessionSandboxManager degrades cleanly to fallback.
        next_status.store(200, Ordering::SeqCst);
        let tmp = tempfile::tempdir().unwrap();
        let fb = Arc::new(MockCloudSandboxProvider::with_id(
            "docker",
            "Mock Docker",
            tmp.path().to_path_buf(),
        ));
        let reg = SandboxProviderRegistry::new();
        reg.register(Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>);
        reg.register(Arc::clone(&fb) as Arc<dyn CloudSandboxProvider>);
        let mgr = SessionSandboxManager::new(
            reg,
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig {
                fallback_provider: Some("docker".into()),
                fallback_enabled: true,
                ..Default::default()
            },
        );
        let turn1 = mgr
            .exec_for_session(
                "t1",
                Some("s-mid"),
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["turn1".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(turn1.backend.as_deref(), Some("cubesandbox"));

        next_status.store(503, Ordering::SeqCst);
        let turn2 = mgr
            .exec_for_session(
                "t1",
                Some("s-mid"),
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["turn2-fallback".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(turn2.backend.as_deref(), Some("docker"));
        assert!(mgr.fallback_status().degraded);
    })
    .await;
}

#[test]
fn overflowing_ndjson_with_multibyte_utf8_does_not_panic() {
    use crate::cubesandbox_parse::{consume_ndjson_line, NdjsonStreamState};

    let payload = "\u{4E2D}".repeat(2000);
    let line = format!("{{\"event\":{{\"data\":{{\"stdout\":\"{payload}\"}}}}}}");
    let mut state = NdjsonStreamState::default();
    consume_ndjson_line(line.as_bytes(), true, &mut state, 4096);
    assert!(state.parsed_any);
    assert!(state.stdout_truncated);
    assert!(state.stdout.len() <= 4096);
    assert!(!state.stdout.is_empty());
}

#[test]
fn truncated_unary_json_backslash_before_multibyte_utf8_does_not_panic() {
    use crate::cubesandbox_parse::parse_envd_process_response_bounded;

    let raw = "{\"exitCode\":1,\"stdout\":\"\\\u{4E2D}tail\"}";
    let parsed = parse_envd_process_response_bounded(raw.as_bytes(), true, 4096);
    assert_eq!(parsed.exit_code, 1);
    assert!(parsed.stdout.contains('\u{4E2D}'));
    assert!(parsed.stdout.contains("tail"));

    let mut invalid_bytes = b"{\"exitCode\":2,\"stdout\":\"\\".to_vec();
    invalid_bytes.push(0xFF);
    invalid_bytes.extend_from_slice(b"after\"}");
    let parsed_invalid = parse_envd_process_response_bounded(&invalid_bytes, true, 4096);
    assert_eq!(parsed_invalid.exit_code, 2);
    assert!(parsed_invalid.stdout.contains("after"));
}
