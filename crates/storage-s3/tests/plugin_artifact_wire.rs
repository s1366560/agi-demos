//! Wire-level and validation tests for [`S3PluginArtifactStore`] and bounded S3 retry config.
//!
//! Captures the AWS SDK's real HTTP traffic over a disposable loopback TCP socket to verify:
//! - `S3Config` bounded retry (`max_retry_attempts`) and `operation_attempt_timeout_ms` validation
//!   and real transient-503 recovery vs single-attempt fail-fast.
//! - Project-qualified & generation-qualified immutable keys:
//!   `[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<gen>.agipkg`.
//! - Conditional `PUT` with `If-None-Match: *`, `412` read-back byte/digest confirmation,
//!   tampered `412` conflict rejection, `409` non-overwrite, `get_verified` SHA-256 tamper
//!   rejection, `NoSuchBucket` fail-closed handling, size caps, listing, and deletion.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use agistack_storage_s3::{
    plugin_artifact_store::{
        PluginArtifactKey, PutPluginArtifact, S3PluginArtifactStore, MAX_PLUGIN_ARTIFACT_BYTES,
        PLUGIN_ARTIFACT_NAMESPACE,
    },
    S3Config, S3ObjectStore, DEFAULT_PLUGIN_ARTIFACT_ATTEMPT_TIMEOUT_MS,
    DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS,
};
use sha2::{Digest, Sha256};

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

struct RecordedRequest {
    method: String,
    target: String,
    if_none_match: Option<String>,
    content_type: Option<String>,
    body: Vec<u8>,
}

struct ScriptedResponse {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
    content_length_override: Option<usize>,
    delay_ms: u64,
    split_body_at: Option<usize>,
    body_delay_ms: u64,
}

impl ScriptedResponse {
    fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: "200 OK",
            content_type: "application/octet-stream",
            body: body.into(),
            content_length_override: None,
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        }
    }

    fn ok_delayed(body: impl Into<Vec<u8>>, delay_ms: u64) -> Self {
        Self {
            delay_ms,
            ..Self::ok(body)
        }
    }

    fn ok_stalled_body(
        prefix: impl Into<Vec<u8>>,
        declared_len: usize,
        body_delay_ms: u64,
    ) -> Self {
        let prefix = prefix.into();
        let split = prefix.len();
        Self {
            status: "200 OK",
            content_type: "application/octet-stream",
            body: prefix,
            content_length_override: Some(declared_len),
            delay_ms: 0,
            split_body_at: Some(split),
            body_delay_ms,
        }
    }

    fn ok_truncated_body(partial: impl Into<Vec<u8>>, declared_len: usize) -> Self {
        Self {
            status: "200 OK",
            content_type: "application/octet-stream",
            body: partial.into(),
            content_length_override: Some(declared_len),
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        }
    }

    fn xml(status: &'static str, xml: &'static str) -> Self {
        Self {
            status,
            content_type: "application/xml",
            body: xml.as_bytes().to_vec(),
            content_length_override: None,
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        }
    }
}

fn spawn_scripted_s3(
    responses: Vec<ScriptedResponse>,
) -> (
    String,
    Arc<AtomicUsize>,
    thread::JoinHandle<Vec<RecordedRequest>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback s3");
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);

    let handle = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let mut recorded = Vec::with_capacity(responses.len());
        let mut delayed_responders = Vec::new();
        for resp in responses {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!(
                        "scripted S3 accept failed after {} reqs: {e}",
                        recorded.len()
                    ),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap().to_string();
            let target = parts.next().unwrap().to_string();

            let mut content_length = 0usize;
            let mut if_none_match = None;
            let mut content_type = None;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    let v = value.trim();
                    if name.eq_ignore_ascii_case("Content-Length") {
                        content_length = v.parse().unwrap_or(0);
                    } else if name.eq_ignore_ascii_case("If-None-Match") {
                        if_none_match = Some(v.to_string());
                    } else if name.eq_ignore_ascii_case("Content-Type") {
                        content_type = Some(v.to_string());
                    } else if name.eq_ignore_ascii_case("Expect")
                        && v.eq_ignore_ascii_case("100-continue")
                    {
                        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
                    }
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            hits_bg.fetch_add(1, Ordering::SeqCst);
            recorded.push(RecordedRequest {
                method,
                target,
                if_none_match,
                content_type,
                body,
            });

            let declared_len = resp.content_length_override.unwrap_or(resp.body.len());
            let async_delay = resp.delay_ms > 0 || resp.body_delay_ms > 0;
            let respond = move |mut s: std::net::TcpStream| {
                if resp.delay_ms > 0 {
                    thread::sleep(Duration::from_millis(resp.delay_ms));
                }
                let _ = write!(
                    s,
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nContent-Type: {}\r\nConnection: close\r\n\r\n",
                    resp.status, declared_len, resp.content_type
                );
                let _ = s.flush();
                if let Some(split) = resp.split_body_at {
                    let head = &resp.body[..split.min(resp.body.len())];
                    let tail = &resp.body[split.min(resp.body.len())..];
                    if !head.is_empty() {
                        let _ = s.write_all(head);
                        let _ = s.flush();
                    }
                    if resp.body_delay_ms > 0 {
                        thread::sleep(Duration::from_millis(resp.body_delay_ms));
                    }
                    if !tail.is_empty() {
                        let _ = s.write_all(tail);
                    }
                } else if !resp.body.is_empty() {
                    let _ = s.write_all(&resp.body);
                }
            };
            if async_delay {
                delayed_responders.push(thread::spawn(move || respond(stream)));
            } else {
                respond(stream);
            }
        }
        for responder in delayed_responders {
            let _ = responder.join();
        }
        recorded
    });

    (endpoint, hits, handle)
}

fn build_store(
    endpoint: &str,
    prefix: Option<&str>,
    project_id: &str,
    max_retry_attempts: u32,
) -> S3PluginArtifactStore {
    let mut cfg = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg.endpoint = Some(endpoint.to_string());
    cfg.force_path_style = true;
    cfg.max_retry_attempts = Some(max_retry_attempts);
    cfg.operation_timeout_ms = 10_000;
    cfg.operation_attempt_timeout_ms = Some(5_000);
    let client = cfg.build_sdk_client().expect("build sdk client");
    S3PluginArtifactStore::new(
        S3ObjectStore::new(client, "plugin-bucket"),
        prefix,
        project_id,
    )
    .expect("build plugin artifact store")
    .with_s3_config(&cfg)
    .expect("apply s3 transfer policy")
}

#[test]
fn s3_config_defaults_stay_legacy_compatible_and_resilience_is_opt_in() {
    let mut cfg = S3Config::new("plugin-bucket", "us-east-1", "ak", "sk");
    // Default S3Config leaves per-attempt timeout & retry unset to preserve legacy/backup budgets.
    assert_eq!(cfg.max_retry_attempts, None);
    assert_eq!(cfg.operation_attempt_timeout_ms, None);
    assert!(cfg.validate().is_ok());

    // Opt-in plugin artifact resilience sets bounded retry and per-attempt timeout.
    let resilient = cfg.clone().with_plugin_artifact_resilience();
    assert_eq!(
        resilient.max_retry_attempts,
        Some(DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS)
    );
    assert_eq!(DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS, 3);
    assert_eq!(
        resilient.operation_attempt_timeout_ms,
        Some(DEFAULT_PLUGIN_ARTIFACT_ATTEMPT_TIMEOUT_MS)
    );
    assert!(resilient.validate().is_ok());

    // Opt-in resilience clamps attempt timeout when caller uses a shorter operation_timeout_ms.
    let mut short_cfg = S3Config::new("plugin-bucket", "us-east-1", "ak", "sk");
    short_cfg.operation_timeout_ms = 1_000;
    let short_resilient = short_cfg.with_plugin_artifact_resilience();
    assert!(short_resilient.validate().is_ok());
    assert_eq!(short_resilient.operation_attempt_timeout_ms, Some(1_000));

    cfg.max_retry_attempts = Some(0);
    assert!(cfg.validate().is_err());

    cfg.max_retry_attempts = Some(6);
    assert!(cfg.validate().is_err());

    cfg.max_retry_attempts = Some(3);
    cfg.operation_attempt_timeout_ms = Some(50);
    assert!(cfg.validate().is_err());

    cfg.operation_attempt_timeout_ms = Some(cfg.operation_timeout_ms + 1);
    assert!(cfg.validate().is_err());

    cfg.operation_attempt_timeout_ms = Some(cfg.operation_timeout_ms);
    assert!(cfg.validate().is_ok());
}

#[test]
fn object_key_strictly_binds_project_generation_sha256_and_key_prefix() {
    let cfg = S3Config::new("plugin-bucket", "us-east-1", "ak", "sk");
    let client = cfg.build_sdk_client().unwrap();
    let backend = S3ObjectStore::new(client, "plugin-bucket");

    let store_proj_a = S3PluginArtifactStore::new(backend.clone(), None, "proj-a").unwrap();
    let store_proj_b = S3PluginArtifactStore::new(backend.clone(), None, "proj-b").unwrap();
    let store_prefixed =
        S3PluginArtifactStore::new(backend.clone(), Some("tenant-a/prod"), "proj-a").unwrap();

    assert_eq!(store_proj_a.project_id(), "proj-a");
    assert_eq!(
        store_proj_a.scope_prefix(),
        format!("{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-a/artifacts")
    );
    assert_eq!(
        store_prefixed.scope_prefix(),
        format!("tenant-a/prod/{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-a/artifacts")
    );
    assert!(S3PluginArtifactStore::new(backend.clone(), Some("../escape"), "proj-a").is_err());
    for bad_project in [
        "",
        "../escape",
        "proj/nested",
        "proj with space",
        "proj.dot",
    ] {
        assert!(
            S3PluginArtifactStore::new(backend.clone(), None, bad_project).is_err(),
            "expected invalid project_id rejection for {bad_project:?}"
        );
    }

    let valid = "a".repeat(64);
    let key_a_g1 = store_proj_a.object_key(&valid, 1).unwrap();
    let key_a_g2 = store_proj_a.object_key(&valid, 2).unwrap();
    let key_b_g1 = store_proj_b.object_key(&valid, 1).unwrap();
    assert_eq!(
        key_a_g1,
        format!("{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-a/artifacts/{valid}.g1.agipkg")
    );
    assert_eq!(
        key_a_g2,
        format!("{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-a/artifacts/{valid}.g2.agipkg")
    );
    assert_ne!(key_a_g1, key_b_g1);
    assert_ne!(key_a_g1, key_a_g2);
    assert_eq!(
        store_prefixed.object_key(&valid, 7).unwrap(),
        format!(
            "tenant-a/prod/{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-a/artifacts/{valid}.g7.agipkg"
        )
    );
    assert!(store_proj_a.object_key(&valid, 0).is_err());

    for bad in [
        "",
        "abc",
        &"A".repeat(64),
        &"g".repeat(64),
        &"a".repeat(63),
        &"a".repeat(65),
        &format!("../{}", "a".repeat(61)),
        &format!("a/{}", "a".repeat(62)),
    ] {
        assert!(
            store_proj_a.object_key(bad, 1).is_err(),
            "expected invalid digest rejection for {bad:?}"
        );
    }
}

#[tokio::test]
async fn put_once_sends_if_none_match_and_verifies_412_readback_and_rejects_conflicts() {
    let payload = b"synthetic-signed-agipkg-archive-bytes-v1".to_vec();
    let digest = sha256_hex(&payload);
    let expected_g1 = format!(
        "/plugin-bucket/cluster-1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-1/artifacts/{digest}.g1.agipkg"
    );
    let expected_g2 = format!(
        "/plugin-bucket/cluster-1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-1/artifacts/{digest}.g2.agipkg"
    );

    let (endpoint, _hits, server) = spawn_scripted_s3(vec![
        // 1. Fresh conditional PUT (gen 1) -> 200 OK -> Created
        ScriptedResponse::ok(Vec::new()),
        // 2. Duplicate conditional PUT (gen 1) -> 412 -> GET returns identical bytes -> Identical
        ScriptedResponse::xml(
            "412 Precondition Failed",
            "<Error><Code>PreconditionFailed</Code></Error>",
        ),
        ScriptedResponse::ok(payload.clone()),
        // 3. Re-upload after GC tombstone using next generation (gen 2) -> 200 OK -> Created at distinct key
        ScriptedResponse::ok(Vec::new()),
        // 4. Duplicate conditional PUT (gen 1) -> 412 -> GET returns tampered bytes -> conflict error
        ScriptedResponse::xml(
            "412 Precondition Failed",
            "<Error><Code>PreconditionFailed</Code></Error>",
        ),
        ScriptedResponse::ok(b"tampered-bytes-different-length".to_vec()),
        // 5. Duplicate conditional PUT (gen 1) -> 412 -> GET returns 404 NoSuchKey -> conflict error
        ScriptedResponse::xml(
            "412 Precondition Failed",
            "<Error><Code>PreconditionFailed</Code></Error>",
        ),
        ScriptedResponse::xml("404 Not Found", "<Error><Code>NoSuchKey</Code></Error>"),
        // 6. Conditional PUT (gen 1) -> 409 Conflict -> fail closed without overwrite
        ScriptedResponse::xml(
            "409 Conflict",
            "<Error><Code>ConditionalRequestConflict</Code></Error>",
        ),
    ]);

    let store = build_store(&endpoint, Some("cluster-1"), "proj-1", 1);

    let created = store.put_once(1, &payload).await.expect("fresh put g1");
    assert_eq!(created.outcome, PutPluginArtifact::Created);
    assert_eq!(created.project_id, "proj-1");
    assert_eq!(created.archive_sha256, digest);
    assert_eq!(created.storage_generation, 1);
    assert_eq!(created.byte_len, payload.len() as u64);
    assert_eq!(
        created.object_key,
        format!(
            "cluster-1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-1/artifacts/{digest}.g1.agipkg"
        )
    );

    let identical = store
        .put_once_expected(&digest, 1, &payload)
        .await
        .expect("idempotent 412");
    assert_eq!(identical.outcome, PutPluginArtifact::Identical);
    assert_eq!(identical.storage_generation, 1);

    let recreated_g2 = store
        .put_once_expected(&digest, 2, &payload)
        .await
        .expect("fresh put g2");
    assert_eq!(recreated_g2.outcome, PutPluginArtifact::Created);
    assert_eq!(recreated_g2.storage_generation, 2);
    assert_eq!(
        recreated_g2.object_key,
        format!(
            "cluster-1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/proj-1/artifacts/{digest}.g2.agipkg"
        )
    );

    let conflict_err = store
        .put_once(1, &payload)
        .await
        .expect_err("tampered 412 must fail");
    assert!(
        conflict_err
            .to_string()
            .contains("immutable plugin artifact conflict"),
        "unexpected error: {conflict_err}"
    );

    let vanished_err = store
        .put_once(1, &payload)
        .await
        .expect_err("412 followed by 404 must fail");
    assert!(
        vanished_err
            .to_string()
            .contains("immutable plugin artifact conflict"),
        "unexpected error: {vanished_err}"
    );

    let err_409 = store
        .put_once(1, &payload)
        .await
        .expect_err("409 must fail closed");
    assert!(
        err_409
            .to_string()
            .contains("conditional plugin artifact write unavailable"),
        "unexpected error: {err_409}"
    );

    let recorded = server.join().unwrap();
    assert_eq!(recorded.len(), 9);
    for (idx, req) in recorded.iter().enumerate() {
        let path = req.target.split('?').next().unwrap();
        let expected_path = if idx == 3 {
            expected_g2.as_str()
        } else {
            expected_g1.as_str()
        };
        assert_eq!(path, expected_path, "request #{idx} target mismatch");
        if req.method == "PUT" {
            assert_eq!(req.if_none_match.as_deref(), Some("*"));
            assert_eq!(
                req.content_type.as_deref(),
                Some("application/octet-stream")
            );
            assert_eq!(req.body, payload);
        } else {
            assert_eq!(req.method, "GET");
            assert!(req.if_none_match.is_none());
        }
    }
}

#[tokio::test]
async fn put_once_rejects_empty_zero_gen_oversized_and_digest_mismatch_without_network_io() {
    let (endpoint, hits, _server) = spawn_scripted_s3(vec![]);
    let store = build_store(&endpoint, None, "proj-1", 1).with_max_bytes(16);

    assert!(store.put_once(1, &[]).await.is_err());
    assert!(store.put_once(0, b"hello").await.is_err());
    assert!(store.put_once(1, &[0x42u8; 17]).await.is_err());
    let wrong_digest = "0".repeat(64);
    assert!(store
        .put_once_expected(&wrong_digest, 1, b"hello")
        .await
        .is_err());
    assert!(store.get_verified(&wrong_digest, 0).await.is_err());
    assert!(store.exists(&wrong_digest, 0).await.is_err());
    assert!(store.delete_unreferenced(&wrong_digest, 0).await.is_err());
    assert_eq!(MAX_PLUGIN_ARTIFACT_BYTES, 64 * 1024 * 1024);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn get_verified_checks_digest_bounds_not_found_and_no_such_bucket() {
    let payload = b"verified-archive-payload".to_vec();
    let digest = sha256_hex(&payload);

    let (endpoint, _hits, server) = spawn_scripted_s3(vec![
        // 1. Valid read
        ScriptedResponse::ok(payload.clone()),
        // 2. Tampered read -> digest mismatch
        ScriptedResponse::ok(b"corrupted-archive-payload".to_vec()),
        // 3. 404 NoSuchKey -> Ok(None)
        ScriptedResponse::xml("404 Not Found", "<Error><Code>NoSuchKey</Code></Error>"),
        // 4. 404 NoSuchBucket -> Err
        ScriptedResponse::xml("404 Not Found", "<Error><Code>NoSuchBucket</Code></Error>"),
        // 5. Oversized Content-Length -> Err
        ScriptedResponse {
            status: "200 OK",
            content_type: "application/octet-stream",
            body: Vec::new(),
            content_length_override: Some(128),
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        },
    ]);

    let store = build_store(&endpoint, None, "proj-1", 1).with_max_bytes(64);

    assert_eq!(store.get_verified(&digest, 1).await.unwrap(), Some(payload));

    let tamper_err = store
        .get_verified(&digest, 1)
        .await
        .expect_err("tampered payload must fail");
    assert!(
        tamper_err
            .to_string()
            .contains("plugin artifact digest mismatch"),
        "unexpected error: {tamper_err}"
    );

    assert_eq!(store.get_verified(&digest, 1).await.unwrap(), None);

    let bucket_err = store
        .get_verified(&digest, 1)
        .await
        .expect_err("NoSuchBucket must not be treated as missing key");
    assert!(
        bucket_err.to_string().contains("NoSuchBucket"),
        "unexpected error: {bucket_err}"
    );

    let size_err = store
        .get_verified(&digest, 1)
        .await
        .expect_err("oversized object must fail");
    assert!(
        size_err.to_string().contains("exceeds"),
        "unexpected error: {size_err}"
    );

    let recorded = server.join().unwrap();
    assert_eq!(recorded.len(), 5);
}

#[tokio::test]
async fn exists_list_and_delete_unreferenced_enforce_strict_project_and_generation_scope() {
    let d1 = "1".repeat(64);
    let d2 = "2".repeat(64);
    let list_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult>
  <IsTruncated>false</IsTruncated>
  <Contents><Key>env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d2}.g1.agipkg</Key></Contents>
  <Contents><Key>env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d1}.g2.agipkg</Key></Contents>
  <Contents><Key>env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d1}.g1.agipkg</Key></Contents>
  <Contents><Key>env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d1}.g0.agipkg</Key></Contents>
  <Contents><Key>env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d1}.g01.agipkg</Key></Contents>
  <Contents><Key>env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d1}.agipkg</Key></Contents>
  <Contents><Key>env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/nested/{d1}.g1.agipkg</Key></Contents>
  <Contents><Key>env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p10/artifacts/{d1}.g1.agipkg</Key></Contents>
  <Contents><Key>env1-other/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d1}.g1.agipkg</Key></Contents>
</ListBucketResult>"#
    );

    let (endpoint, _hits, server) = spawn_scripted_s3(vec![
        // 1. HEAD (g1) -> 200 OK
        ScriptedResponse::ok(Vec::new()),
        // 2. HEAD (g2) -> 404 NotFound (NoSuchKey)
        ScriptedResponse::xml("404 Not Found", ""),
        // 3. LIST
        ScriptedResponse {
            status: "200 OK",
            content_type: "application/xml",
            body: list_xml.into_bytes(),
            content_length_override: None,
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        },
        // 4. DELETE (g1 only)
        ScriptedResponse {
            status: "204 No Content",
            content_type: "application/octet-stream",
            body: Vec::new(),
            content_length_override: None,
            delay_ms: 0,
            split_body_at: None,
            body_delay_ms: 0,
        },
    ]);

    let store = build_store(&endpoint, Some("env1"), "p1", 1);

    assert!(store.exists(&d1, 1).await.unwrap());
    assert!(!store.exists(&d2, 2).await.unwrap());
    assert_eq!(
        store.list_artifacts().await.unwrap(),
        vec![
            PluginArtifactKey {
                archive_sha256: d1.clone(),
                storage_generation: 1,
            },
            PluginArtifactKey {
                archive_sha256: d1.clone(),
                storage_generation: 2,
            },
            PluginArtifactKey {
                archive_sha256: d2,
                storage_generation: 1,
            },
        ]
    );
    store.delete_unreferenced(&d1, 1).await.unwrap();

    let recorded = server.join().unwrap();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[0].method, "HEAD");
    assert_eq!(
        recorded[0].target.split('?').next().unwrap(),
        format!(
            "/plugin-bucket/env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d1}.g1.agipkg"
        )
    );
    assert_eq!(recorded[1].method, "HEAD");
    assert_eq!(recorded[2].method, "GET");
    assert_eq!(recorded[3].method, "DELETE");
    assert_eq!(
        recorded[3].target.split('?').next().unwrap(),
        format!(
            "/plugin-bucket/env1/{PLUGIN_ARTIFACT_NAMESPACE}/projects/p1/artifacts/{d1}.g1.agipkg"
        )
    );
}

#[tokio::test]
async fn s3_config_bounded_retry_recovers_transient_503_and_respects_single_attempt() {
    let payload = b"retry-recovered-plugin-archive".to_vec();
    let digest = sha256_hex(&payload);

    // Default max_retry_attempts = 3 recovers after 2 transient 503s.
    let (ep_retry, hits_retry, srv_retry) = spawn_scripted_s3(vec![
        ScriptedResponse::xml(
            "503 Service Unavailable",
            "<Error><Code>SlowDown</Code><Message>try again</Message></Error>",
        ),
        ScriptedResponse::xml(
            "503 Service Unavailable",
            "<Error><Code>ServiceUnavailable</Code><Message>try again</Message></Error>",
        ),
        ScriptedResponse::ok(payload.clone()),
    ]);
    let store_retry = build_store(
        &ep_retry,
        None,
        "proj-1",
        DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS,
    );
    let got = store_retry
        .get_verified(&digest, 1)
        .await
        .expect("should recover on 3rd attempt");
    assert_eq!(got, Some(payload));
    assert_eq!(hits_retry.load(Ordering::SeqCst), 3);
    srv_retry.join().unwrap();

    // max_retry_attempts = 1 fails immediately on the first 503 without retrying.
    let (ep_once, hits_once, srv_once) = spawn_scripted_s3(vec![ScriptedResponse::xml(
        "503 Service Unavailable",
        "<Error><Code>ServiceUnavailable</Code><Message>down</Message></Error>",
    )]);
    let store_once = build_store(&ep_once, None, "proj-1", 1);
    let err = store_once
        .get_verified(&digest, 1)
        .await
        .expect_err("single-attempt config must not retry");
    assert!(err.to_string().contains("503"), "unexpected error: {err}");
    assert_eq!(hits_once.load(Ordering::SeqCst), 1);
    srv_once.join().unwrap();
}

#[tokio::test]
async fn legacy_default_s3_config_preserves_full_operation_timeout_for_slow_backup_transfer() {
    let payload = b"synthetic-backup-dump-payload-slow-first-response".to_vec();
    let (endpoint, hits, server) = spawn_scripted_s3(vec![
        // 1. Slow PUT first response (950ms > 50% of 1500ms operation_timeout_ms)
        ScriptedResponse::ok_delayed(Vec::new(), 950),
        // 2. Slow GET first response (950ms > 50% of 1500ms operation_timeout_ms)
        ScriptedResponse::ok_delayed(payload.clone(), 950),
    ]);

    // Legacy / Operator backup_exec style S3Config: customizes only operation_timeout_ms,
    // never opts into per-attempt timeouts.
    let mut cfg = S3Config::new("backup-bucket", "us-east-1", "test-ak", "test-sk");
    cfg.endpoint = Some(endpoint);
    cfg.force_path_style = true;
    cfg.operation_timeout_ms = 1_500;
    let client = cfg.build_sdk_client().expect("build legacy sdk client");
    let store = S3ObjectStore::new(client, "backup-bucket");

    let dir = std::env::temp_dir().join(format!("agistack-s3-slow-backup-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let src_path = dir.join("postgres.dump");
    let dst_path = dir.join("restored.dump");
    std::fs::write(&src_path, &payload).unwrap();

    let put_bytes = store
        .put_file_bounded("backups/b1/postgres.dump", &src_path, None, 1024)
        .await
        .expect("legacy default S3Config must not prematurely cut off slow backup PUT at 50%");
    assert_eq!(put_bytes, payload.len() as u64);

    let got_bytes = store
        .get_to_file_bounded("backups/b1/postgres.dump", &dst_path, 1024)
        .await
        .expect("legacy default S3Config must not prematurely cut off slow backup GET at 50%");
    assert_eq!(got_bytes, Some(payload.len() as u64));
    assert_eq!(std::fs::read(&dst_path).unwrap(), payload);

    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let recorded = server.join().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].method, "PUT");
    assert_eq!(recorded[1].method, "GET");
}

#[tokio::test]
async fn plugin_artifact_resilience_recovers_from_hung_attempt_timeout_and_connect_preflight() {
    let payload = b"plugin-artifact-recovered-after-attempt-timeout".to_vec();
    let digest = sha256_hex(&payload);

    let (endpoint, hits, server) = spawn_scripted_s3(vec![
        // 1. connect_with_config HEAD bucket preflight -> 200 OK
        ScriptedResponse::ok(Vec::new()),
        // 2. First GET hangs 900ms (> 250ms opt-in attempt timeout) -> aborts & retries
        ScriptedResponse::ok_delayed(payload.clone(), 900),
        // 3. Retry GET succeeds immediately
        ScriptedResponse::ok(payload.clone()),
    ]);

    let mut cfg = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg.endpoint = Some(endpoint);
    cfg.force_path_style = true;
    cfg.operation_timeout_ms = 4_000;
    cfg.operation_attempt_timeout_ms = Some(250);
    let store = S3PluginArtifactStore::connect_with_config(&cfg, "proj-resilient")
        .await
        .expect("connect dedicated plugin artifact store");

    let got = store
        .get_verified(&digest, 1)
        .await
        .expect("opt-in attempt timeout should abort hung attempt 1 and succeed on retry");
    assert_eq!(got, Some(payload));
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    let recorded = server.join().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].method, "HEAD");
    assert_eq!(recorded[1].method, "GET");
    assert_eq!(recorded[2].method, "GET");
}

#[tokio::test]
async fn get_verified_aborts_stalled_body_discards_partial_bytes_and_retries() {
    let payload = b"complete-plugin-archive-bytes-after-body-stall-retry".to_vec();
    let digest = sha256_hex(&payload);

    let (endpoint, hits, server) = spawn_scripted_s3(vec![
        // 1. connect_with_config HEAD preflight
        ScriptedResponse::ok(Vec::new()),
        // 2. First GET returns headers promptly + stale prefix, then stalls 1500ms (> 250ms attempt timeout)
        ScriptedResponse::ok_stalled_body(b"stale-prefix".to_vec(), payload.len(), 1_500),
        // 3. Retry GET returns the complete verified payload immediately
        ScriptedResponse::ok(payload.clone()),
    ]);

    let mut cfg = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg.endpoint = Some(endpoint);
    cfg.force_path_style = true;
    cfg.operation_timeout_ms = 3_000;
    cfg.operation_attempt_timeout_ms = Some(250);
    let store = S3PluginArtifactStore::connect_with_config(&cfg, "proj-body-stall")
        .await
        .expect("connect store");

    let started = Instant::now();
    let got = store
        .get_verified(&digest, 1)
        .await
        .expect("stalled body must time out at attempt budget, discard partial bytes, and retry");
    assert_eq!(got, Some(payload));
    assert!(
        started.elapsed() < Duration::from_millis(1_200),
        "body stall should abort near 250ms attempt timeout, elapsed {:?}",
        started.elapsed()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    server.join().unwrap();
}

#[tokio::test]
async fn get_verified_and_put_412_readback_retry_truncated_body_and_bound_total_deadline() {
    let payload = b"complete-plugin-archive-bytes-for-truncation-and-deadline".to_vec();
    let digest = sha256_hex(&payload);

    // Part A: PUT 412 read-back encounters a truncated TCP stream mid-body, discards partial bytes,
    // and succeeds on retry.
    let (ep_trunc, hits_trunc, srv_trunc) = spawn_scripted_s3(vec![
        ScriptedResponse::ok(Vec::new()), // HEAD preflight
        ScriptedResponse::xml(
            "412 Precondition Failed",
            "<Error><Code>PreconditionFailed</Code></Error>",
        ),
        ScriptedResponse::ok_truncated_body(&payload[..12], payload.len()),
        ScriptedResponse::ok(payload.clone()),
    ]);
    let mut cfg_trunc = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg_trunc.endpoint = Some(ep_trunc);
    cfg_trunc.force_path_style = true;
    cfg_trunc.operation_timeout_ms = 3_000;
    cfg_trunc.operation_attempt_timeout_ms = Some(500);
    let store_trunc = S3PluginArtifactStore::connect_with_config(&cfg_trunc, "proj-trunc")
        .await
        .expect("connect store");
    let put_res = store_trunc
        .put_once_expected(&digest, 1, &payload)
        .await
        .expect("PUT 412 read-back must retry truncated body and verify identical payload");
    assert_eq!(put_res.outcome, PutPluginArtifact::Identical);
    assert_eq!(hits_trunc.load(Ordering::SeqCst), 4);
    srv_trunc.join().unwrap();

    // Part B: Persistent mid-body stalls must fail within operation_timeout_ms rather than hanging
    // (clamping attempt 2 and cutting off attempt 3 once the overall deadline expires).
    let (ep_dead, hits_dead, srv_dead) = spawn_scripted_s3(vec![
        ScriptedResponse::ok(Vec::new()), // HEAD preflight
        ScriptedResponse::ok_stalled_body(b"part1".to_vec(), payload.len(), 1_200),
        ScriptedResponse::ok_stalled_body(b"part2".to_vec(), payload.len(), 1_200),
    ]);
    let mut cfg_dead = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg_dead.endpoint = Some(ep_dead);
    cfg_dead.force_path_style = true;
    cfg_dead.operation_timeout_ms = 550;
    cfg_dead.operation_attempt_timeout_ms = Some(300);
    cfg_dead.max_retry_attempts = Some(3);
    let store_dead = S3PluginArtifactStore::connect_with_config(&cfg_dead, "proj-deadline")
        .await
        .expect("connect store");

    let started = Instant::now();
    let err = store_dead
        .get_verified(&digest, 1)
        .await
        .expect_err("persistent stalled body must fail within operation_timeout_ms");
    let elapsed = started.elapsed();
    assert!(
        err.to_string().contains("timed out"),
        "expected timeout error, got: {err}"
    );
    assert!(
        elapsed < Duration::from_millis(1_000),
        "read exceeded overall operation_timeout_ms (550ms): elapsed {elapsed:?}"
    );
    assert_eq!(hits_dead.load(Ordering::SeqCst), 3);
    srv_dead.join().unwrap();
}
