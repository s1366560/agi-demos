//! Timeout, retry-budget, streaming body stall, and legacy backup compatibility tests
//! for [`S3PluginArtifactStore`] and [`S3Config`].

use crate::plugin_artifact_support;

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use agistack_storage_s3::{
    plugin_artifact_store::{PutPluginArtifact, S3PluginArtifactStore},
    S3Config, S3ObjectStore, DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS,
};
use plugin_artifact_support::{build_store, sha256_hex, spawn_scripted_s3, ScriptedResponse};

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
    srv_retry.join();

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
    srv_once.join();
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
    let recorded = server.join();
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
    let recorded = server.join();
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
    server.join();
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
    srv_trunc.join();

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
    srv_dead.join();
}

#[tokio::test]
async fn get_verified_shares_single_attempt_ceiling_and_attempt_deadline_across_http_and_body() {
    let payload = b"shared-budget-plugin-archive-payload-exact-bytes".to_vec();
    let digest = sha256_hex(&payload);

    // Part A: With max_retry_attempts = 3, two 503 responses + one truncated 200 body consume all
    // 3 attempts and MUST fail immediately without sending a 4th sentinel GET.
    let (ep_cap, hits_cap, srv_cap) = spawn_scripted_s3(vec![
        ScriptedResponse::ok(Vec::new()), // HEAD preflight
        ScriptedResponse::xml(
            "503 Service Unavailable",
            "<Error><Code>SlowDown</Code><Message>slow down</Message></Error>",
        ),
        ScriptedResponse::xml(
            "503 Service Unavailable",
            "<Error><Code>ServiceUnavailable</Code><Message>busy</Message></Error>",
        ),
        ScriptedResponse::ok_truncated_body(&payload[..10], payload.len()),
        // Sentinel response: must never be reached when HTTP + body share a 3-attempt ceiling.
        ScriptedResponse::ok(payload.clone()),
    ]);
    let mut cfg_cap = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg_cap.endpoint = Some(ep_cap);
    cfg_cap.force_path_style = true;
    cfg_cap.operation_timeout_ms = 5_000;
    cfg_cap.operation_attempt_timeout_ms = Some(1_000);
    cfg_cap.max_retry_attempts = Some(3);
    let store_cap = S3PluginArtifactStore::connect_with_config(&cfg_cap, "proj-shared-cap")
        .await
        .expect("connect store");

    let err = store_cap
        .get_verified(&digest, 1)
        .await
        .expect_err("2x 503 + 1x truncated body must exhaust shared 3-attempt budget");
    assert!(
        err.to_string().contains("unavailable"),
        "unexpected error: {err}"
    );
    let recorded_cap = srv_cap.stop_and_join();
    assert_eq!(
        hits_cap.load(Ordering::SeqCst),
        4,
        "expected 1 HEAD + exactly 3 GETs, got {}",
        recorded_cap.len()
    );
    assert_eq!(recorded_cap.len(), 4);

    // Part B: 1x 503 + 1x truncated body + 1x valid 200 recovers on the 3rd shared attempt.
    let (ep_mix, hits_mix, srv_mix) = spawn_scripted_s3(vec![
        ScriptedResponse::ok(Vec::new()), // HEAD preflight
        ScriptedResponse::xml(
            "503 Service Unavailable",
            "<Error><Code>SlowDown</Code><Message>slow down</Message></Error>",
        ),
        ScriptedResponse::ok_truncated_body(&payload[..10], payload.len()),
        ScriptedResponse::ok(payload.clone()),
    ]);
    let mut cfg_mix = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg_mix.endpoint = Some(ep_mix);
    cfg_mix.force_path_style = true;
    cfg_mix.operation_timeout_ms = 5_000;
    cfg_mix.operation_attempt_timeout_ms = Some(1_000);
    cfg_mix.max_retry_attempts = Some(3);
    let store_mix = S3PluginArtifactStore::connect_with_config(&cfg_mix, "proj-shared-mix")
        .await
        .expect("connect store");

    let got = store_mix
        .get_verified(&digest, 1)
        .await
        .expect("1x 503 + 1x truncated body should recover on 3rd shared attempt");
    assert_eq!(got, Some(payload.clone()));
    assert_eq!(hits_mix.load(Ordering::SeqCst), 4);
    srv_mix.join();

    // Part C: Headers + body share one single per-attempt deadline (180ms headers + 260ms slow
    // body = 440ms > 300ms attempt timeout, even though each phase alone is < 300ms -> MUST abort
    // attempt 1 near 300ms and retry attempt 2 instead of completing attempt 1 at 440ms).
    let (ep_comb, hits_comb, srv_comb) = spawn_scripted_s3(vec![
        ScriptedResponse::ok(Vec::new()), // HEAD preflight
        ScriptedResponse::ok_delayed_headers_and_slow_body(payload.clone(), 4, 180, 260),
        ScriptedResponse::ok(payload.clone()),
    ]);
    let mut cfg_comb = S3Config::new("plugin-bucket", "us-east-1", "test-ak", "test-sk");
    cfg_comb.endpoint = Some(ep_comb);
    cfg_comb.force_path_style = true;
    cfg_comb.operation_timeout_ms = 3_000;
    cfg_comb.operation_attempt_timeout_ms = Some(300);
    cfg_comb.max_retry_attempts = Some(2);
    let store_comb = S3PluginArtifactStore::connect_with_config(&cfg_comb, "proj-shared-deadline")
        .await
        .expect("connect store");

    let started = Instant::now();
    let got_comb = store_comb
        .get_verified(&digest, 1)
        .await
        .expect("combined header+body stall must time out at shared attempt deadline and retry");
    assert_eq!(got_comb, Some(payload));
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "combined header+body timeout took unexpectedly long: {:?}",
        started.elapsed()
    );
    assert_eq!(hits_comb.load(Ordering::SeqCst), 3);
    srv_comb.join();
}
