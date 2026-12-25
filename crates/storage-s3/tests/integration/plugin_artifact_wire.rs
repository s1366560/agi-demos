//! Wire-level validation and CRUD contract tests for [`S3PluginArtifactStore`].
//!
//! Captures the AWS SDK's real HTTP traffic over a disposable loopback TCP socket to verify:
//! - `S3Config` legacy default compatibility vs opt-in resilience validation.
//! - Project-qualified & generation-qualified immutable keys:
//!   `[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<gen>.agipkg`.
//! - Conditional `PUT` with `If-None-Match: *`, `412` read-back byte/digest confirmation,
//!   tampered `412` conflict rejection, `409` non-overwrite, `get_verified` SHA-256 tamper
//!   rejection, `NoSuchBucket` fail-closed handling, size caps, listing, and deletion.

use crate::plugin_artifact_support;

use std::sync::atomic::Ordering;

use agistack_storage_s3::{
    plugin_artifact_store::{
        PluginArtifactKey, PutPluginArtifact, S3PluginArtifactStore, MAX_PLUGIN_ARTIFACT_BYTES,
        PLUGIN_ARTIFACT_NAMESPACE,
    },
    S3Config, S3ObjectStore, DEFAULT_PLUGIN_ARTIFACT_ATTEMPT_TIMEOUT_MS,
    DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS,
};
use plugin_artifact_support::{build_store, sha256_hex, spawn_scripted_s3, ScriptedResponse};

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

    let recorded = server.join();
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

    let recorded = server.join();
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

    let recorded = server.join();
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
