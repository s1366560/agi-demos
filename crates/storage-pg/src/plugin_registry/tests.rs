//! Offline invariant tests and `#[ignore]` live PostgreSQL integration tests
//! (`TEST_DATABASE_URL`) for RFC 0001 Phase 1B (`0016_cloud_plugin_registry.sql`).

use serde_json::json;

use super::replicas::summarize_cluster_sync;
use super::tasks::push_bounded_task_log;
use super::*;
use crate::{PgStore, MIGRATION_0016_SQL};

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn migration_0016_is_expand_only_and_enforces_rfc_invariants() {
    let migrator = sqlx::migrate!("./migrations");
    assert!(
        migrator.migrations.len() >= 16,
        "expected >= 16 migrations, got {}",
        migrator.migrations.len()
    );
    assert_eq!(migrator.migrations[15].version, 16);

    for table in [
        "CREATE TABLE IF NOT EXISTS plugin_artifacts",
        "CREATE TABLE IF NOT EXISTS plugin_cluster_head",
        "CREATE TABLE IF NOT EXISTS plugin_desired_packages",
        "CREATE TABLE IF NOT EXISTS plugin_desired_rows",
        "CREATE TABLE IF NOT EXISTS plugin_trusted_publishers",
        "CREATE TABLE IF NOT EXISTS plugin_market_indexes",
        "CREATE TABLE IF NOT EXISTS plugin_compat_exemptions",
        "CREATE TABLE IF NOT EXISTS plugin_tasks",
        "CREATE TABLE IF NOT EXISTS plugin_replica_state",
        "CREATE TABLE IF NOT EXISTS plugin_hub_logs",
        "CREATE TABLE IF NOT EXISTS plugin_artifact_pins",
        "CREATE TABLE IF NOT EXISTS plugin_s3_gc_queue",
    ] {
        assert!(
            MIGRATION_0016_SQL.contains(table),
            "migration 0016 missing expected table: {table}"
        );
    }

    for clause in [
        "UNIQUE (project_id, archive_sha256, gc_state)",
        "ON DELETE RESTRICT ON UPDATE RESTRICT",
        "idx_plugin_artifacts_live_dir",
        "idx_plugin_tasks_active_plugin",
        "idx_plugin_tasks_single_running",
        "idx_plugin_tasks_idempotency",
        "idx_plugin_s3_gc_queue_active_lease",
        "CHECK (gc_state IN ('staging', 'active', 'deleting', 'deleted'))",
        "CHECK (required_gc_state = 'active')",
    ] {
        assert!(
            MIGRATION_0016_SQL.contains(clause),
            "migration 0016 missing invariant clause: {clause}"
        );
    }

    for forbidden in ["DROP TABLE", "ALTER TABLE tenants", "ALTER TABLE users"] {
        assert!(
            !MIGRATION_0016_SQL.contains(forbidden),
            "migration 0016 must be expand-only; found forbidden clause: {forbidden}"
        );
    }
}

#[test]
fn canonical_s3_key_matches_phase1a_contract_and_rejects_traversal() {
    let without_prefix = canonical_plugin_artifact_s3_key(None, "proj-alpha", SHA_A, 1).unwrap();
    assert_eq!(
        without_prefix,
        format!("plugins/v1/projects/proj-alpha/artifacts/{SHA_A}.g1.agipkg")
    );

    let with_prefix =
        canonical_plugin_artifact_s3_key(Some("prod/cluster-1"), "proj_beta", SHA_A, 7).unwrap();
    assert_eq!(
        with_prefix,
        format!("prod/cluster-1/plugins/v1/projects/proj_beta/artifacts/{SHA_A}.g7.agipkg")
    );

    // Invalid project_id / prefix / digest / generation all fail closed.
    assert!(canonical_plugin_artifact_s3_key(None, "../escape", SHA_A, 1).is_err());
    assert!(canonical_plugin_artifact_s3_key(None, "a/b", SHA_A, 1).is_err());
    assert!(canonical_plugin_artifact_s3_key(None, "", SHA_A, 1).is_err());
    assert!(canonical_plugin_artifact_s3_key(Some("/leading"), "proj-a", SHA_A, 1).is_err());
    assert!(
        canonical_plugin_artifact_s3_key(Some("a/b/c/d/e/f/g/h/i"), "proj-a", SHA_A, 1).is_err()
    );
    assert!(canonical_plugin_artifact_s3_key(None, "proj-a", "UPPERCASE", 1).is_err());
    assert!(canonical_plugin_artifact_s3_key(None, "proj-a", SHA_A, 0).is_err());
    assert!(validate_profile_name("../cloud").is_err());
    assert!(validate_profile_name("cloud").is_ok());
}

#[tokio::test]
async fn sync_hint_envelope_enforces_1kib_limit_and_peer_filter() {
    let env = PluginSyncHintEnvelope {
        origin_replica_id: "host-a".into(),
        project_id: "proj-1".into(),
        profile_name: "cloud".into(),
        desired_revision: 42,
        trust_generation: 3,
        kind: PluginSyncHintKind::DesiredRevision,
    };
    let encoded = env.encode_bounded().expect("bounded encode");
    assert!(encoded.len() <= MAX_PLUGIN_SYNC_NOTIFY_BYTES);
    assert_eq!(PluginSyncHintEnvelope::decode(&encoded).unwrap(), env);

    let oversized = PluginSyncHintEnvelope {
        origin_replica_id: "x".repeat(MAX_PLUGIN_SYNC_NOTIFY_BYTES + 16),
        ..env.clone()
    };
    assert!(oversized.encode_bounded().is_err());
    assert!(PluginSyncHintEnvelope::decode(&" ".repeat(MAX_PLUGIN_SYNC_NOTIFY_BYTES + 1)).is_err());

    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://agistack:test@127.0.0.1:5432/offline")
        .unwrap();
    let broker_a = PgPluginSyncBroker::new(pool.clone(), "host-a");
    let broker_b = PgPluginSyncBroker::new(pool, "host-b");
    assert!(!broker_a.is_from_peer(&env));
    assert!(broker_b.is_from_peer(&env));
}

#[test]
fn summarize_cluster_sync_implements_rfc_readiness_semantics() {
    let make = |id: &str, rev: i64, phase: PluginSyncPhase| PluginReplicaStateRecord {
        project_id: "p1".into(),
        profile_name: "cloud".into(),
        replica_id: id.into(),
        boot_id: format!("boot-{id}"),
        host_version: "0.3.0".into(),
        applied_revision: rev,
        applied_trust_generation: 1,
        sync_phase: phase,
        plugins_json: json!([]),
        last_error: None,
        last_sync_ms: 1_000,
        heartbeat_at_ms: 1_000,
        lease_expires_at_ms: 31_000,
    };

    let empty = summarize_cluster_sync(5, vec![make("old", 4, PluginSyncPhase::Draining)]);
    assert_eq!(empty.active_replicas, 0);
    assert_eq!(empty.status, ClusterSyncStatus::Unknown);

    let synced = summarize_cluster_sync(
        5,
        vec![
            make("pod-a", 5, PluginSyncPhase::Synced),
            make("pod-b", 5, PluginSyncPhase::Synced),
            make("pod-old", 4, PluginSyncPhase::Draining),
        ],
    );
    assert_eq!(synced.active_replicas, 2);
    assert_eq!(synced.synced_replicas, 2);
    assert_eq!(synced.status, ClusterSyncStatus::Synced);

    let partial = summarize_cluster_sync(
        5,
        vec![
            make("pod-a", 5, PluginSyncPhase::Synced),
            make("pod-b", 4, PluginSyncPhase::Synced),
        ],
    );
    assert_eq!(partial.active_replicas, 2);
    assert_eq!(partial.synced_replicas, 1);
    assert_eq!(partial.syncing_replicas, 1);
    assert_eq!(partial.status, ClusterSyncStatus::PartiallyReady);

    let degraded = summarize_cluster_sync(
        5,
        vec![
            make("pod-a", 5, PluginSyncPhase::Synced),
            make("pod-b", 4, PluginSyncPhase::Degraded),
        ],
    );
    assert_eq!(degraded.degraded_replicas, 1);
    assert_eq!(degraded.status, ClusterSyncStatus::Degraded);
}

#[test]
fn push_bounded_task_log_caps_at_120_lines() {
    let mut logs = json!([]);
    for i in 0..135 {
        logs = push_bounded_task_log(&logs, format!("line-{i}"));
    }
    let arr = logs.as_array().unwrap();
    assert_eq!(arr.len(), MAX_TASK_LOG_LINES);
    assert_eq!(arr.first().unwrap().as_str(), Some("line-15"));
    assert_eq!(arr.last().unwrap().as_str(), Some("line-134"));
}

#[cfg(test)]
async fn connect_live_test_store() -> Option<PgStore> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let store = PgStore::connect(&url, 8).await.expect("connect test pg");
    store.migrate().await.expect("run migrations 0001..0016");
    // Re-run migrate to prove full idempotency across 0001..0016.
    store.migrate().await.expect("idempotent re-migrate");
    Some(store)
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL PostgreSQL instance"]
async fn pg_live_0016_migrations_cas_composite_fk_tombstone_and_backup_barrier() {
    let Some(store) = connect_live_test_store().await else {
        return;
    };
    let applied = store
        .verify_min_migration_version(MIN_PLUGIN_REGISTRY_MIGRATION_VERSION)
        .await
        .expect("min migration 16 applied");
    assert!(applied >= 16);
    assert!(store.verify_min_migration_version(999_999).await.is_err());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let proj_a = format!("proj_a_{suffix}");
    let proj_b = format!("proj_b_{suffix}");
    let reg_a = store
        .plugin_registry(&proj_a, "cloud", Some("env/test"))
        .expect("reg a");
    let reg_b = store
        .plugin_registry(&proj_b, "cloud", Some("env/test"))
        .expect("reg b");

    // 1. TX0 reserve in proj_a and proj_b with identical archive_sha256 -> distinct S3 prefixes.
    let input_a = ReserveArtifactInput {
        archive_sha256: SHA_A.into(),
        dir_sha256: format!("dir-a-{suffix}"),
        plugin_id: "agistack.demo".into(),
        version: "1.0.0".into(),
        schema_version: "2.1".into(),
        runtime_kind: "wasm_module".into(),
        parallel: true,
        signer_key_id: Some("official-key".into()),
        package_trust_json: json!({"trusted": true}),
        manifest_json: json!({"id": "agistack.demo", "version": "1.0.0"}),
        archive_bytes: 4096,
        now_ms: 1_000,
    };
    let res_a = reg_a
        .reserve_artifact_generation(&input_a)
        .await
        .expect("reserve a");
    let ReserveArtifactOutcome::MustUpload {
        record: rec_a1,
        reallocated_from_tombstone: false,
    } = res_a
    else {
        panic!("expected MustUpload g1, got {res_a:?}");
    };
    assert_eq!(rec_a1.storage_generation, 1);
    assert_eq!(rec_a1.gc_state, PluginArtifactGcState::Staging);
    assert_eq!(
        rec_a1.s3_object_key,
        format!("env/test/plugins/v1/projects/{proj_a}/artifacts/{SHA_A}.g1.agipkg")
    );

    let res_b = reg_b
        .reserve_artifact_generation(&input_a)
        .await
        .expect("reserve b");
    let ReserveArtifactOutcome::MustUpload { record: rec_b1, .. } = res_b else {
        panic!("expected proj_b MustUpload g1");
    };
    assert_ne!(rec_a1.s3_object_key, rec_b1.s3_object_key);
    reg_b.activate_artifact(SHA_A, 1).await.unwrap().unwrap();

    // 2. Composite active-state FK blocks referencing a 'staging' artifact without activation.
    let bad_commit = reg_a
        .commit_desired_mutation(&DesiredStateMutation {
            expected_desired_revision: 0,
            now_ms: 1_100,
            upsert_packages: vec![PluginDesiredPackageRecord {
                plugin_id: "agistack.demo".into(),
                installation_id: "inst-1".into(),
                parallel_revision: 1,
                current_archive_sha256: SHA_A.into(),
                current_dir_sha256: input_a.dir_sha256.clone(),
                current_version: "1.0.0".into(),
                previous_archive_sha256: None,
                previous_dir_sha256: None,
                previous_version: None,
                source: "market".into(),
                unavailable_optional_json: json!([]),
                updated_at_ms: 1_100,
            }],
            ..Default::default()
        })
        .await;
    assert!(
        bad_commit.is_err(),
        "staging artifact must fail composite active-state FK"
    );

    // 3. Atomic activation + desired commit + trusted publisher bumps revision & trust_generation.
    let commit1 = reg_a
        .commit_desired_mutation(&DesiredStateMutation {
            expected_desired_revision: 0,
            now_ms: 1_200,
            updated_by: Some("superadmin".into()),
            activate_artifacts: vec![(SHA_A.into(), 1)],
            upsert_packages: vec![PluginDesiredPackageRecord {
                plugin_id: "agistack.demo".into(),
                installation_id: "inst-1".into(),
                parallel_revision: 1,
                current_archive_sha256: SHA_A.into(),
                current_dir_sha256: input_a.dir_sha256.clone(),
                current_version: "1.0.0".into(),
                previous_archive_sha256: None,
                previous_dir_sha256: None,
                previous_version: None,
                source: "market".into(),
                unavailable_optional_json: json!([]),
                updated_at_ms: 1_200,
            }],
            upsert_rows: vec![PluginDesiredRowRecord {
                row_id: "agistack.demo".into(),
                plugin_id: "agistack.demo".into(),
                instance_key: None,
                source: PluginRowSource::Installed,
                enabled: true,
                config_json: json!({"mode": "strict"}),
                config_revision: 1,
                granted_permissions_json: None,
                updated_at_ms: 1_200,
            }],
            upsert_publishers: vec![PluginTrustedPublisherRecord {
                key_id: "pub-1".into(),
                public_key_ed25519: "ed25519-pub".into(),
                label: "Test Publisher".into(),
                created_at_ms: 1_200,
            }],
            ..Default::default()
        })
        .await
        .expect("commit 1");
    let CommitDesiredOutcome::Committed(head1) = commit1 else {
        panic!("expected committed head1, got {commit1:?}");
    };
    assert_eq!(head1.desired_revision, 1);
    assert_eq!(head1.trust_generation, 2);

    // Stale CAS revision fails cleanly with RevisionConflict.
    let stale = reg_a
        .commit_desired_mutation(&DesiredStateMutation {
            expected_desired_revision: 0,
            now_ms: 1_300,
            ..Default::default()
        })
        .await
        .expect("stale cas");
    assert_eq!(
        stale,
        CommitDesiredOutcome::RevisionConflict {
            current_revision: 1
        }
    );

    // Direct SQL transition from 'active' -> 'deleting' MUST be rejected by composite ON UPDATE RESTRICT.
    let direct_tombstone = sqlx::query(
        "UPDATE plugin_artifacts SET gc_state = 'deleting'
         WHERE project_id = $1 AND archive_sha256 = $2",
    )
    .bind(&proj_a)
    .bind(SHA_A)
    .execute(store.pool())
    .await;
    assert!(
        direct_tombstone.is_err(),
        "ON UPDATE RESTRICT must block transitioning a desired-referenced artifact to deleting"
    );

    // 4. Remove desired reference, acquire backup barrier -> GC MUST stay frozen.
    let commit2 = reg_a
        .commit_desired_mutation(&DesiredStateMutation {
            expected_desired_revision: 1,
            now_ms: 2_000,
            delete_packages: vec!["agistack.demo".into()],
            delete_rows: vec!["agistack.demo".into()],
            ..Default::default()
        })
        .await
        .expect("commit 2 uninstall");
    assert!(matches!(commit2, CommitDesiredOutcome::Committed(_)));
    assert!(reg_a.mark_gc_after(SHA_A, 2_500).await.unwrap());

    reg_a
        .acquire_pin(&AcquirePinInput {
            pin_id: "bak-1".into(),
            pin_kind: PluginPinKind::BackupSnapshot,
            archive_sha256: None,
            holder_id: "backup-job-1".into(),
            expires_at_ms: 10_000,
            now_ms: 2_600,
        })
        .await
        .expect("acquire backup pin");
    assert!(reg_a.has_active_backup_barrier(3_000).await.unwrap());
    let frozen = reg_a
        .stage_unreferenced_for_gc(StageGcOptions {
            now_ms: 3_000,
            staging_orphan_grace_ms: 1_000,
            limit: 10,
        })
        .await
        .unwrap();
    assert!(frozen.is_empty(), "backup barrier must freeze Stage 1 GC");

    // 5. Release backup barrier -> Stage 1 transitions proj_a SHA_A to 'deleting' and enqueues .g1.
    assert!(reg_a.release_pin("bak-1").await.unwrap());
    let queued = reg_a
        .stage_unreferenced_for_gc(StageGcOptions {
            now_ms: 3_000,
            staging_orphan_grace_ms: 1_000,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].storage_generation, 1);
    assert_eq!(queued[0].s3_object_key, rec_a1.s3_object_key);
    assert_eq!(
        reg_b.get_artifact(SHA_A).await.unwrap().unwrap().gc_state,
        PluginArtifactGcState::Active,
        "proj_a GC must never impact proj_b artifact"
    );

    // 6. Stage 2 leased claim blocks backup barrier acknowledgement until drained, and freezes
    // any new claims while the barrier is installed; concurrent re-upload on deleting g1 -> g2
    // and artifact-first Stage 3 confirm_s3_deleted complete without deadlock.
    let claimed_gc = reg_a
        .claim_gc_queue_batch("gc-worker-1", 10_000, 3_050, 10)
        .await
        .unwrap();
    assert_eq!(claimed_gc.len(), 1);
    assert_eq!(claimed_gc[0].lease_owner.as_deref(), Some("gc-worker-1"));

    // acquire_pin(BackupSnapshot) fails closed while an in-flight Stage 2 deletion lease exists.
    assert!(reg_a
        .acquire_pin(&AcquirePinInput {
            pin_id: "bak-unquiesced".into(),
            pin_kind: PluginPinKind::BackupSnapshot,
            archive_sha256: None,
            holder_id: "backup-job-2".into(),
            expires_at_ms: 20_000,
            now_ms: 3_060,
        })
        .await
        .is_err());

    // acquire_backup_barrier installs the freeze pin immediately and reports 1 in-flight deletion.
    let barrier = reg_a
        .acquire_backup_barrier(&AcquirePinInput {
            pin_id: "bak-drain".into(),
            pin_kind: PluginPinKind::BackupSnapshot,
            archive_sha256: None,
            holder_id: "backup-job-2".into(),
            expires_at_ms: 20_000,
            now_ms: 3_070,
        })
        .await
        .unwrap();
    assert!(!barrier.is_quiesced());
    assert_eq!(barrier.in_flight_gc_deletions, 1);
    assert!(reg_a
        .claim_gc_queue_batch("gc-worker-2", 10_000, 3_080, 10)
        .await
        .unwrap()
        .is_empty());

    // Concurrent re-upload while g1 is 'deleting' MUST bump to g2 (never reuse g1).
    let reupload = reg_a
        .reserve_artifact_generation(&ReserveArtifactInput {
            now_ms: 3_100,
            ..input_a.clone()
        })
        .await
        .unwrap();
    let ReserveArtifactOutcome::MustUpload {
        record: rec_a2,
        reallocated_from_tombstone: true,
    } = reupload
    else {
        panic!("expected MustUpload g2 reallocated_from_tombstone, got {reupload:?}");
    };
    assert_eq!(rec_a2.storage_generation, 2);
    assert_eq!(
        rec_a2.s3_object_key,
        format!("env/test/plugins/v1/projects/{proj_a}/artifacts/{SHA_A}.g2.agipkg")
    );
    // Stale g1 activation MUST fail closed; g2 activation succeeds.
    assert!(reg_a.activate_artifact(SHA_A, 1).await.unwrap().is_none());
    let act2 = reg_a.activate_artifact(SHA_A, 2).await.unwrap().unwrap();
    assert_eq!(act2.gc_state, PluginArtifactGcState::Active);

    // Delayed artifact-first Stage 3 confirm_s3_deleted for g1 drains the in-flight deletion
    // and removes the g1 outbox WITHOUT regressing active g2!
    assert!(reg_a.confirm_s3_deleted(SHA_A, 1).await.unwrap());
    assert_eq!(reg_a.has_in_flight_gc_deletions(3_150).await.unwrap(), 0);
    assert!(reg_a.release_pin("bak-drain").await.unwrap());
    assert!(reg_a.list_gc_queue(3_200, 10).await.unwrap().is_empty());
    let after_g1_del = reg_a.get_artifact(SHA_A).await.unwrap().unwrap();
    assert_eq!(after_g1_del.storage_generation, 2);
    assert_eq!(after_g1_del.gc_state, PluginArtifactGcState::Active);

    // 7. Snapshot read confirms clean state.
    let snap = reg_a.get_desired_snapshot().await.unwrap().unwrap();
    assert_eq!(snap.head.desired_revision, 2);
    assert!(snap.packages.is_empty());
    assert_eq!(snap.trusted_publishers.len(), 1);
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL PostgreSQL instance"]
async fn pg_live_0016_tasks_replicas_restore_cleanup_and_notify_broker() {
    let Some(store) = connect_live_test_store().await else {
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let proj = format!("proj_ops_{suffix}");
    let reg = store.plugin_registry(&proj, "cloud", None).unwrap();

    // 1. Task enqueue, idempotency dedup, active-plugin conflict, FIFO claim & lease takeover.
    let t1_id = format!("task-1-{suffix}");
    let enq = reg
        .enqueue_task(&EnqueuePluginTaskInput {
            task_id: t1_id.clone(),
            batch_id: None,
            plugin_id: "agistack.demo".into(),
            operation: PluginTaskOperation::Install,
            idempotency_key: Some(format!("idem-{suffix}")),
            expected_patch_revision: Some(0),
            request_json: json!({"spec": "agistack.demo@1.0.0"}),
            now_ms: 1_000,
        })
        .await
        .unwrap();
    assert!(matches!(enq, EnqueueTaskOutcome::Enqueued(_)));

    let dedup = reg
        .enqueue_task(&EnqueuePluginTaskInput {
            task_id: format!("task-1-dup-{suffix}"),
            batch_id: None,
            plugin_id: "agistack.demo".into(),
            operation: PluginTaskOperation::Install,
            idempotency_key: Some(format!("idem-{suffix}")),
            expected_patch_revision: Some(0),
            request_json: json!({}),
            now_ms: 1_001,
        })
        .await
        .unwrap();
    let EnqueueTaskOutcome::Deduplicated(existing) = dedup else {
        panic!("expected idempotency dedup");
    };
    assert_eq!(existing.task_id, t1_id);

    // Reusing the same idempotency_key for a different plugin/operation fails closed.
    let idem_mismatch = reg
        .enqueue_task(&EnqueuePluginTaskInput {
            task_id: format!("task-1-mismatch-{suffix}"),
            batch_id: None,
            plugin_id: "agistack.other".into(),
            operation: PluginTaskOperation::Install,
            idempotency_key: Some(format!("idem-{suffix}")),
            expected_patch_revision: Some(0),
            request_json: json!({}),
            now_ms: 1_001,
        })
        .await;
    assert!(idem_mismatch.is_err());

    let conflict = reg
        .enqueue_task(&EnqueuePluginTaskInput {
            task_id: format!("task-2-{suffix}"),
            batch_id: None,
            plugin_id: "agistack.demo".into(),
            operation: PluginTaskOperation::Update,
            idempotency_key: None,
            expected_patch_revision: None,
            request_json: json!({}),
            now_ms: 1_002,
        })
        .await
        .unwrap();
    assert_eq!(conflict, EnqueueTaskOutcome::ActivePluginConflict);

    // Pod A claims -> lease expires -> Pod B takes over with lease_epoch = 2; stale Pod A fenced out.
    let claim_a = reg
        .claim_next_task("pod-a", 5_000, 3, 1_100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim_a.lease_epoch, 1);
    assert_eq!(claim_a.claimed_by_replica.as_deref(), Some("pod-a"));

    let claim_b = reg
        .claim_next_task("pod-b", 5_000, 3, 7_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim_b.lease_epoch, 2);
    assert_eq!(claim_b.claimed_by_replica.as_deref(), Some("pod-b"));
    assert!(!reg
        .renew_task_lease(&t1_id, "pod-a", 1, 5_000, 7_100)
        .await
        .unwrap());
    assert!(reg
        .finish_task(&FinishPluginTaskInput {
            task_id: &t1_id,
            replica_id: "pod-a",
            expected_epoch: 1,
            final_status: PluginTaskStatus::Succeeded,
            target_desired_revision: Some(1),
            result_json: None,
            error_message: None,
            now_ms: 7_200,
        })
        .await
        .unwrap()
        .is_none());
    assert!(reg
        .append_task_log(&t1_id, "pod-b", 2, "verified ed25519")
        .await
        .unwrap());

    // Scoped serial FIFO: while task-1 is running with a live lease on pod-b, a second pending
    // task for a different plugin in the same (project, profile) MUST NOT be claimed concurrently.
    let t_second_id = format!("task-second-{suffix}");
    let enq_second = reg
        .enqueue_task(&EnqueuePluginTaskInput {
            task_id: t_second_id.clone(),
            batch_id: None,
            plugin_id: "agistack.second".into(),
            operation: PluginTaskOperation::Install,
            idempotency_key: None,
            expected_patch_revision: None,
            request_json: json!({}),
            now_ms: 7_100,
        })
        .await
        .unwrap();
    assert!(matches!(enq_second, EnqueueTaskOutcome::Enqueued(_)));
    let concurrent_claim = reg.claim_next_task("pod-c", 5_000, 3, 7_200).await.unwrap();
    assert!(
        concurrent_claim.is_none(),
        "scoped serial FIFO must block claiming a second task while head lease is live"
    );

    // 2. Replica telemetry + draining exclusion + post-restore cleanup.
    reg.ensure_head(1_000).await.unwrap();
    reg.upsert_replica_state(&UpsertReplicaStateInput {
        replica_id: "pod-a".into(),
        boot_id: "boot-a".into(),
        host_version: "0.3.0".into(),
        applied_revision: 0,
        applied_trust_generation: 1,
        sync_phase: PluginSyncPhase::Synced,
        plugins_json: json!([{"plugin_id": "agistack.demo", "dir_sha256": "d1"}]),
        last_error: None,
        last_sync_ms: 7_500,
        heartbeat_at_ms: 7_500,
        lease_expires_at_ms: 37_500,
    })
    .await
    .unwrap();
    reg.upsert_replica_state(&UpsertReplicaStateInput {
        replica_id: "pod-old".into(),
        boot_id: "boot-old".into(),
        host_version: "0.2.9".into(),
        applied_revision: 0,
        applied_trust_generation: 1,
        sync_phase: PluginSyncPhase::Synced,
        plugins_json: json!([]),
        last_error: None,
        last_sync_ms: 7_500,
        heartbeat_at_ms: 7_500,
        lease_expires_at_ms: 37_500,
    })
    .await
    .unwrap();
    assert!(reg
        .mark_replica_draining("pod-old", "boot-old", 7_600)
        .await
        .unwrap());

    let summary = reg.aggregate_cluster_sync(8_000).await.unwrap();
    assert_eq!(summary.active_replicas, 1);
    assert_eq!(summary.synced_replicas, 1);
    assert_eq!(summary.status, ClusterSyncStatus::Synced);

    reg.acquire_pin(&AcquirePinInput {
        pin_id: "bak-restore".into(),
        pin_kind: PluginPinKind::BackupSnapshot,
        archive_sha256: None,
        holder_id: "bak-id".into(),
        expires_at_ms: 50_000,
        now_ms: 8_000,
    })
    .await
    .unwrap();

    // Post-restore cleanup clears stale replicas & backup pins and fails interrupted running task.
    let cleanup = reg
        .cleanup_after_restore(9_000, "interrupted by cluster restore")
        .await
        .unwrap();
    assert_eq!(cleanup.cleared_replicas, 2);
    assert_eq!(cleanup.cleared_backup_pins, 1);
    assert_eq!(cleanup.failed_interrupted_tasks, 1);
    assert_eq!(
        reg.get_task(&t1_id).await.unwrap().unwrap().status,
        PluginTaskStatus::Failed
    );

    // Once the interrupted head task is failed, the queued second task becomes claimable in FIFO order.
    let second_claim = reg
        .claim_next_task("pod-c", 5_000, 3, 9_050)
        .await
        .unwrap()
        .expect("second FIFO task becomes claimable once running head terminates");
    assert_eq!(second_claim.task_id, t_second_id);
    assert!(reg
        .finish_task(&FinishPluginTaskInput {
            task_id: &t_second_id,
            replica_id: "pod-c",
            expected_epoch: second_claim.lease_epoch,
            final_status: PluginTaskStatus::Succeeded,
            target_desired_revision: Some(1),
            result_json: None,
            error_message: None,
            now_ms: 9_080,
        })
        .await
        .unwrap()
        .is_some());

    // 3. Hub logs bounded append/read + LISTEN/NOTIFY roundtrip.
    let log = reg
        .append_hub_log(&NewPluginHubLog {
            replica_id: "pod-a".into(),
            plugin_id: Some("agistack.demo".into()),
            action: "install".into(),
            level: "info".into(),
            message: format!("installed {SHA_B}"),
            now_ms: 9_100,
        })
        .await
        .unwrap();
    assert_eq!(reg.list_hub_logs(10).await.unwrap()[0].seq, log.seq);

    let broker_a = store.plugin_sync_broker("pod-a");
    let broker_b = store.plugin_sync_broker("pod-b");
    let mut listener = broker_b.subscribe().await.expect("listen");
    broker_a
        .notify(&proj, "cloud", 3, 2, PluginSyncHintKind::DesiredRevision)
        .await
        .expect("notify");

    let recv = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let n = listener.recv().await.expect("recv notify");
            let decoded = PluginSyncHintEnvelope::decode(n.payload()).expect("decode");
            if decoded.project_id == proj {
                break decoded;
            }
        }
    })
    .await
    .expect("receive plugin sync hint");
    assert!(broker_b.is_from_peer(&recv));
    assert!(!broker_a.is_from_peer(&recv));
    assert_eq!(recv.desired_revision, 3);
    assert_eq!(recv.trust_generation, 2);
    assert_eq!(recv.kind, PluginSyncHintKind::DesiredRevision);
}
