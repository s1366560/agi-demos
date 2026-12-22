//! End-to-end orchestration and Job-env parity tests for `backup_exec`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use agistack_storage_s3::S3Config;
use async_trait::async_trait;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

use super::s3_sync::test_support::MemoryObjectTransferStore;
use super::*;
use crate::builders::{
    build_backup_job, build_restore_job, ENV_BACKUP_S3_ACCESS_KEY, ENV_BACKUP_S3_SECRET_KEY,
    ENV_BACKUP_S3_SESSION_TOKEN, ENV_DATABASE_URL, ENV_SOURCE_S3_ACCESS_KEY,
    ENV_SOURCE_S3_SECRET_KEY, ENV_SOURCE_S3_SESSION_TOKEN, ENV_VAULT_MASTER_KEY,
};
use crate::crd::{
    AgiStackBackup, AgiStackBackupSpec, AgiStackCluster, AgiStackClusterSpec, AgiStackRestore,
    AgiStackRestoreSpec, S3BackupDestination, S3CredentialsSecretRef,
};

pub(super) struct MockPgRunner {
    dump_payload: Vec<u8>,
    pub(super) dump_calls: AtomicUsize,
    pub(super) restore_calls: AtomicUsize,
    restored_payload: Mutex<Option<Vec<u8>>>,
}

impl MockPgRunner {
    pub(super) fn new(dump_payload: &[u8]) -> Self {
        Self {
            dump_payload: dump_payload.to_vec(),
            dump_calls: AtomicUsize::new(0),
            restore_calls: AtomicUsize::new(0),
            restored_payload: Mutex::new(None),
        }
    }
}

#[async_trait]
impl PgToolRunner for MockPgRunner {
    async fn dump(
        &self,
        _conn: &PgConnectionConfig,
        dump_path: &Path,
        _scratch_dir: &Path,
    ) -> Result<(), String> {
        self.dump_calls.fetch_add(1, Ordering::SeqCst);
        std::fs::write(dump_path, &self.dump_payload).map_err(|e| e.to_string())
    }

    async fn restore(
        &self,
        _conn: &PgConnectionConfig,
        dump_path: &Path,
        _scratch_dir: &Path,
    ) -> Result<(), String> {
        self.restore_calls.fetch_add(1, Ordering::SeqCst);
        let data = std::fs::read(dump_path).map_err(|e| e.to_string())?;
        *self.restored_payload.lock().expect("lock restored payload") = Some(data);
        Ok(())
    }
}

pub(super) fn test_s3_config(bucket: &str, prefix: Option<&str>) -> S3Config {
    let mut cfg = S3Config::new(bucket, "us-east-1", "test-ak", "test-sk");
    cfg.key_prefix = prefix.map(str::to_string);
    cfg
}

pub(super) fn sample_key_hex(byte: u8) -> String {
    format!("{byte:02x}").repeat(32)
}

#[tokio::test]
async fn verify_manifest_rejects_tampered_sha256_and_mismatched_vault_fingerprint() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let term_log = tmp.path().join("termination.json");
    let source = MemoryObjectTransferStore::default();
    let backup = MemoryObjectTransferStore::default();
    let pg = MockPgRunner::new(b"PGDMP-VALID-DB-CONTENT");

    source.seed("prod-data/doc.txt", b"original-doc".to_vec());

    let key_a = sample_key_hex(0x11);
    let key_b = sample_key_hex(0x22);

    let backup_env = BackupExecEnv {
        backup_id: "b-20261222".into(),
        cluster_name: "prod-agi".into(),
        cluster_namespace: "agistack".into(),
        cluster_image: "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
        include_s3_artifacts: true,
        database_url: "postgres://agi:secretpw@pg.svc:5432/agistack?sslmode=require".into(),
        vault_master_key: Some(key_a.clone()),
        source_s3: Some(test_s3_config("artifacts", Some("prod-data"))),
        backup_s3: test_s3_config("backups", Some("nightly")),
        max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        max_object_bytes: DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: term_log.clone(),
    };

    let backup_summary = run_backup_with_deps(&backup_env, &pg, Some(&source), &backup)
        .await
        .expect("backup succeeds");
    assert!(backup_summary.ok);
    assert_eq!(pg.dump_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        backup_summary.manifest_key.as_deref(),
        Some("nightly/b-20261222/manifest.json")
    );
    let term_text = std::fs::read_to_string(&term_log).expect("read backup term log");
    assert!(term_text.len() <= MAX_TERMINATION_SUMMARY_BYTES);
    assert!(!term_text.contains("secretpw"));
    assert!(!term_text.contains(&key_a));

    let base_restore_env = RestoreExecEnv {
        restore_name: "r-1".into(),
        cluster_name: "prod-agi".into(),
        cluster_namespace: "agistack".into(),
        manifest_key: "nightly/b-20261222/manifest.json".into(),
        restore_s3_artifacts: true,
        purge_s3_prefix_before_restore: false,
        ignore_vault_key_mismatch: false,
        validate_only: false,
        database_url: "postgres://agi:secretpw@pg.svc:5432/agistack?sslmode=require".into(),
        vault_master_key: Some(key_a.clone()),
        source_s3: Some(test_s3_config("artifacts", Some("prod-data"))),
        backup_s3: test_s3_config("backups", Some("nightly")),
        max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        max_object_bytes: DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: term_log.clone(),
    };

    // 1. Tampered PG dump checksum must fail BEFORE invoking pg_restore.
    let orig_dump = backup
        .get_bytes("nightly/b-20261222/postgres.dump")
        .await
        .unwrap()
        .unwrap();
    backup.seed(
        "nightly/b-20261222/postgres.dump",
        b"TAMPERED-DUMP".to_vec(),
    );
    let err = run_restore_with_deps(&base_restore_env, &pg, Some(&source), &backup)
        .await
        .expect_err("tampered dump must fail");
    assert!(err.contains("SHA-256") || err.contains("checksum") || err.contains("size"));
    assert_eq!(
        pg.restore_calls.load(Ordering::SeqCst),
        0,
        "pg_restore must NOT run on tampered dump"
    );
    backup.seed("nightly/b-20261222/postgres.dump", orig_dump);

    // 2. Tampered S3 object checksum must fail BEFORE invoking pg_restore.
    let orig_s3 = backup
        .get_bytes("nightly/b-20261222/s3/doc.txt")
        .await
        .unwrap()
        .unwrap();
    backup.seed("nightly/b-20261222/s3/doc.txt", b"TAMPERED-DOC".to_vec());
    let err = run_restore_with_deps(&base_restore_env, &pg, Some(&source), &backup)
        .await
        .expect_err("tampered s3 object must fail");
    assert!(err.contains("SHA-256") || err.contains("checksum") || err.contains("size"));
    assert_eq!(
        pg.restore_calls.load(Ordering::SeqCst),
        0,
        "pg_restore must NOT run on tampered S3 object"
    );
    backup.seed("nightly/b-20261222/s3/doc.txt", orig_s3);

    // 3. Mismatched vault_key_fingerprint fails when ignore_vault_key_mismatch == false.
    let mut wrong_vault_env = base_restore_env.clone();
    wrong_vault_env.vault_master_key = Some(key_b.clone());
    let err = run_restore_with_deps(&wrong_vault_env, &pg, Some(&source), &backup)
        .await
        .expect_err("vault key mismatch must fail");
    assert!(err.to_ascii_lowercase().contains("vault"));
    assert_eq!(
        pg.restore_calls.load(Ordering::SeqCst),
        0,
        "pg_restore must NOT run on vault key mismatch"
    );

    // 4. Unsafe purge prefix must fail BEFORE invoking pg_restore.
    let mut unsafe_purge = base_restore_env.clone();
    unsafe_purge.purge_s3_prefix_before_restore = true;
    unsafe_purge.source_s3 = Some(test_s3_config("backups", Some("nightly")));
    let err = run_restore_with_deps(&unsafe_purge, &pg, Some(&source), &backup)
        .await
        .expect_err("overlapping purge prefix must fail before pg_restore");
    assert!(err.contains("overlaps"));
    assert_eq!(
        pg.restore_calls.load(Ordering::SeqCst),
        0,
        "pg_restore must NOT run on unsafe purge configuration"
    );

    // 5. --validate-only with ignore_vault_key_mismatch == true succeeds without invoking pg_restore.
    let mut validate_override = wrong_vault_env.clone();
    validate_override.ignore_vault_key_mismatch = true;
    validate_override.validate_only = true;
    let val_summary = run_restore_with_deps(&validate_override, &pg, Some(&source), &backup)
        .await
        .expect("validate-only with ignore mismatch succeeds");
    assert!(val_summary.ok);
    assert_eq!(val_summary.validate_only, Some(true));
    assert_eq!(
        pg.restore_calls.load(Ordering::SeqCst),
        0,
        "validate-only must never invoke pg_restore"
    );

    // 6. Full restore with ignore_vault_key_mismatch == true invokes pg_restore and restores S3.
    source.seed("prod-data/doc.txt", b"dirty-live-doc".to_vec());
    let mut full_override = wrong_vault_env;
    full_override.ignore_vault_key_mismatch = true;
    let res_summary = run_restore_with_deps(&full_override, &pg, Some(&source), &backup)
        .await
        .expect("full restore with ignore mismatch succeeds");
    assert!(res_summary.ok);
    assert_eq!(res_summary.validate_only, Some(false));
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        pg.restored_payload
            .lock()
            .expect("lock restored payload")
            .as_deref(),
        Some(b"PGDMP-VALID-DB-CONTENT".as_slice())
    );
    assert_eq!(
        source
            .get_bytes("prod-data/doc.txt")
            .await
            .unwrap()
            .as_deref(),
        Some(b"original-doc".as_slice())
    );
}

#[tokio::test]
async fn backup_rejects_recursive_self_backup_before_running_pg_dump() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let term_log = tmp.path().join("termination.json");
    let shared = MemoryObjectTransferStore::default();
    let pg = MockPgRunner::new(b"PGDMP");

    let recursive_env = BackupExecEnv {
        backup_id: "b-loop".into(),
        cluster_name: "prod".into(),
        cluster_namespace: "default".into(),
        cluster_image: "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
        include_s3_artifacts: true,
        database_url: "postgres://agi:pw@pg.svc:5432/agistack".into(),
        vault_master_key: None,
        source_s3: Some(test_s3_config("shared-bucket", Some("data"))),
        backup_s3: test_s3_config("shared-bucket", Some("data/backups")),
        max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        max_object_bytes: DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: term_log.clone(),
    };

    let err = run_backup_with_deps(&recursive_env, &pg, Some(&shared), &shared)
        .await
        .expect_err("overlapping shared bucket backup must fail");
    assert!(err.contains("recursive self-backup"));
    assert_eq!(
        pg.dump_calls.load(Ordering::SeqCst),
        0,
        "pg_dump must not execute when recursive self-backup guard fails"
    );
    let term: TerminationSummary =
        serde_json::from_str(&std::fs::read_to_string(&term_log).expect("failure term log"))
            .expect("valid json failure summary");
    assert!(!term.ok);
    assert_eq!(term.operation, "backup");
}

#[test]
fn env_parsing_matches_job_builders_exactly() {
    let spec: AgiStackClusterSpec = serde_json::from_value(serde_json::json!({
        "image": { "repository": "ghcr.io/s1366560/agistack-host", "tag": "v0.3.0" },
        "auth": {
            "secretKeyRef": { "name": "agistack-auth", "key": "secretKey" },
            "vaultMasterKeyRef": { "name": "agistack-auth", "key": "vaultMasterKey" }
        },
        "storage": {
            "postgres": { "urlSecretRef": { "name": "agistack-pg", "key": "databaseUrl" } },
            "s3": {
                "bucket": "agistack-artifacts",
                "endpoint": "https://s3.internal:9000",
                "region": "us-west-2",
                "keyPrefix": "prod-data",
                "forcePathStyle": true,
                "ensureBucket": false,
                "credentialsSecretRef": {
                    "name": "agistack-s3",
                    "sessionTokenKey": "sessionToken"
                }
            }
        }
    }))
    .expect("cluster spec");

    let cluster = AgiStackCluster {
        metadata: ObjectMeta {
            name: Some("prod-agi".into()),
            namespace: Some("agistack-prod".into()),
            uid: Some("cluster-uid".into()),
            ..Default::default()
        },
        spec,
        status: None,
    };
    let dest = S3BackupDestination {
        bucket: "agistack-backups".into(),
        endpoint: Some("https://minio.backup.svc:9000".into()),
        region: Some("eu-central-1".into()),
        prefix: Some("nightly".into()),
        force_path_style: true,
        ensure_bucket: true,
        credentials_secret_ref: S3CredentialsSecretRef {
            name: "backup-s3".into(),
            access_key_id_key: "ak".into(),
            secret_access_key_key: "sk".into(),
            session_token_key: Some("st".into()),
        },
    };
    let backup = AgiStackBackup {
        metadata: ObjectMeta {
            name: Some("daily-001".into()),
            namespace: Some("agistack-prod".into()),
            uid: Some("bk-uid".into()),
            ..Default::default()
        },
        spec: AgiStackBackupSpec {
            cluster_ref: "prod-agi".into(),
            destination: Some(dest.clone()),
            tools_image: None,
            include_s3_artifacts: true,
            delete_remote_on_delete: false,
            active_deadline_seconds: 1800,
        },
        status: None,
    };
    let restore = AgiStackRestore {
        metadata: ObjectMeta {
            name: Some("restore-001".into()),
            namespace: Some("agistack-prod".into()),
            uid: Some("rs-uid".into()),
            ..Default::default()
        },
        spec: AgiStackRestoreSpec {
            cluster_ref: "prod-agi".into(),
            backup_ref: Some("daily-001".into()),
            external_source: None,
            restore_s3_artifacts: true,
            purge_s3_prefix_before_restore: true,
            ignore_vault_key_mismatch: true,
            suspend_cluster_during_restore: true,
            run_post_restore_migration: true,
            tools_image: None,
            active_deadline_seconds: 2400,
        },
        status: None,
    };

    let secret_values = BTreeMap::from([
        (
            ENV_DATABASE_URL,
            "postgres://agi:pgpass@pg.svc:5432/agistack?sslmode=require",
        ),
        (
            ENV_VAULT_MASTER_KEY,
            "1111111111111111111111111111111111111111111111111111111111111111",
        ),
        (ENV_SOURCE_S3_ACCESS_KEY, "src-ak"),
        (ENV_SOURCE_S3_SECRET_KEY, "src-sk"),
        (ENV_SOURCE_S3_SESSION_TOKEN, "src-st"),
        (ENV_BACKUP_S3_ACCESS_KEY, "bak-ak"),
        (ENV_BACKUP_S3_SECRET_KEY, "bak-sk"),
        (ENV_BACKUP_S3_SESSION_TOKEN, "bak-st"),
    ]);

    let extract_env = |job: &k8s_openapi::api::batch::v1::Job| -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        let env_vars = job
            .spec
            .as_ref()
            .unwrap()
            .template
            .spec
            .as_ref()
            .unwrap()
            .containers[0]
            .env
            .as_deref()
            .unwrap_or_default();
        for var in env_vars {
            if let Some(ref val) = var.value {
                map.insert(var.name.clone(), val.clone());
            } else if let Some(&secret) = secret_values.get(var.name.as_str()) {
                map.insert(var.name.clone(), secret.to_string());
            }
        }
        map
    };

    let bk_job = build_backup_job(&cluster, &backup, &dest, "img:v1", "bk-job");
    let bk_map = extract_env(&bk_job);
    let parsed_bk =
        BackupExecEnv::from_lookup(|k| bk_map.get(k).cloned()).expect("parse backup job env");
    assert_eq!(parsed_bk.backup_id, "daily-001");
    assert_eq!(parsed_bk.cluster_name, "prod-agi");
    assert_eq!(parsed_bk.cluster_namespace, "agistack-prod");
    assert_eq!(
        parsed_bk.cluster_image,
        "ghcr.io/s1366560/agistack-host:v0.3.0"
    );
    assert!(parsed_bk.include_s3_artifacts);
    assert_eq!(
        parsed_bk.source_s3.as_ref().unwrap().bucket,
        "agistack-artifacts"
    );
    assert_eq!(
        parsed_bk.source_s3.as_ref().unwrap().key_prefix.as_deref(),
        Some("prod-data")
    );
    assert_eq!(parsed_bk.backup_s3.bucket, "agistack-backups");
    assert_eq!(parsed_bk.backup_s3.key_prefix.as_deref(), Some("nightly"));
    assert!(parsed_bk.backup_s3.ensure_bucket);
    assert!(parsed_bk.backup_s3.force_path_style);

    let dbg_bk = format!("{parsed_bk:?}");
    assert!(!dbg_bk.contains("pgpass"));
    assert!(!dbg_bk.contains("1111111111111111"));

    let rs_job = build_restore_job(
        &cluster,
        &restore,
        &dest,
        "nightly/daily-001/manifest.json",
        "img:v1",
        true,
        "rs-val-job",
    );
    let rs_map = extract_env(&rs_job);
    let parsed_rs = RestoreExecEnv::from_lookup(|k| rs_map.get(k).cloned(), false)
        .expect("parse restore validate job env");
    assert_eq!(parsed_rs.restore_name, "restore-001");
    assert_eq!(parsed_rs.manifest_key, "nightly/daily-001/manifest.json");
    assert!(parsed_rs.restore_s3_artifacts);
    assert!(parsed_rs.purge_s3_prefix_before_restore);
    assert!(parsed_rs.ignore_vault_key_mismatch);
    assert!(parsed_rs.validate_only);
    assert_eq!(parsed_rs.backup_s3.operation_timeout_ms, 300_000);
    assert_eq!(
        parsed_rs.source_s3.as_ref().unwrap().operation_timeout_ms,
        300_000
    );

    let dbg_rs = format!("{parsed_rs:?}");
    assert!(!dbg_rs.contains("pgpass"));
    assert!(!dbg_rs.contains("1111111111111111"));
}

#[tokio::test]
async fn cross_bucket_dr_restore_remaps_target_prefix_and_purges_stale_objects() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let term_log = tmp.path().join("dr-termination.json");
    let source_a = MemoryObjectTransferStore::default();
    let dr_backup = MemoryObjectTransferStore::default();
    let target_b = MemoryObjectTransferStore::default();
    let pg = MockPgRunner::new(b"PGDMP-DR-SNAPSHOT");

    source_a.seed("prod-a/files/report.txt", b"dr-report".to_vec());
    target_b.seed("prod-b/files/stale.txt", b"old-stale".to_vec());
    target_b.seed("prod-b-other/keep.txt", b"untouched".to_vec());

    let key = sample_key_hex(0x7a);
    let backup_env = BackupExecEnv {
        backup_id: "dr-20261222".into(),
        cluster_name: "cluster-a".into(),
        cluster_namespace: "ns-a".into(),
        cluster_image: "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
        include_s3_artifacts: true,
        database_url: "postgres://agi:pw@pg-a.svc:5432/agistack".into(),
        vault_master_key: Some(key.clone()),
        source_s3: Some(test_s3_config("bucket-a", Some("prod-a"))),
        backup_s3: test_s3_config("bucket-dr", None),
        max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        max_object_bytes: DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: term_log.clone(),
    };
    let bk_summary = run_backup_with_deps(&backup_env, &pg, Some(&source_a), &dr_backup)
        .await
        .expect("DR backup succeeds");
    assert_eq!(
        bk_summary.manifest_key.as_deref(),
        Some("dr-20261222/manifest.json")
    );

    let restore_env = RestoreExecEnv {
        restore_name: "dr-restore".into(),
        cluster_name: "cluster-b".into(),
        cluster_namespace: "ns-b".into(),
        manifest_key: "dr-20261222/manifest.json".into(),
        restore_s3_artifacts: true,
        purge_s3_prefix_before_restore: true,
        ignore_vault_key_mismatch: false,
        validate_only: false,
        database_url: "postgres://agi:pw@pg-b.svc:5432/agistack".into(),
        vault_master_key: Some(key),
        source_s3: Some(test_s3_config("bucket-b", Some("prod-b"))),
        backup_s3: test_s3_config("bucket-dr", None),
        max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        max_object_bytes: DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: term_log,
    };
    let rs_summary = run_restore_with_deps(&restore_env, &pg, Some(&target_b), &dr_backup)
        .await
        .expect("DR restore succeeds");
    assert!(rs_summary.ok);
    assert_eq!(rs_summary.s3_object_count, Some(1));
    assert_eq!(rs_summary.s3_purged_count, Some(1));

    let snap = target_b.snapshot();
    assert!(!snap.contains_key("prod-b/files/stale.txt"));
    assert_eq!(
        snap.get("prod-b/files/report.txt").map(Vec::as_slice),
        Some(b"dr-report".as_slice())
    );
    assert_eq!(
        snap.get("prod-b-other/keep.txt").map(Vec::as_slice),
        Some(b"untouched".as_slice())
    );
}

#[test]
fn s3_operation_timeout_defaults_to_300s_and_validates_env_override() {
    let base_backup_env = || -> BTreeMap<&'static str, String> {
        BTreeMap::from([
            (crate::builders::ENV_BACKUP_ID, "b-timeout".into()),
            (crate::builders::ENV_CLUSTER_NAME, "prod-agi".into()),
            (crate::builders::ENV_CLUSTER_NAMESPACE, "agistack".into()),
            (
                crate::builders::ENV_CLUSTER_IMAGE,
                "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
            ),
            (crate::builders::ENV_BACKUP_INCLUDE_S3, "1".into()),
            (
                ENV_DATABASE_URL,
                "postgres://agi:pgpass@pg.svc:5432/agistack".into(),
            ),
            (crate::builders::ENV_SOURCE_S3_BUCKET, "artifacts".into()),
            (crate::builders::ENV_SOURCE_S3_KEY_PREFIX, "data".into()),
            (ENV_SOURCE_S3_ACCESS_KEY, "src-ak".into()),
            (ENV_SOURCE_S3_SECRET_KEY, "src-sk".into()),
            (crate::builders::ENV_BACKUP_S3_BUCKET, "backups".into()),
            (crate::builders::ENV_BACKUP_S3_PREFIX, "nightly".into()),
            (ENV_BACKUP_S3_ACCESS_KEY, "bak-ak".into()),
            (ENV_BACKUP_S3_SECRET_KEY, "bak-sk".into()),
        ])
    };

    // 1. Default without AGISTACK_S3_OPERATION_TIMEOUT_MS -> 300_000 ms (5 minutes).
    let default_map = base_backup_env();
    let parsed_default =
        BackupExecEnv::from_lookup(|k| default_map.get(k).cloned()).expect("default backup env");
    assert_eq!(parsed_default.backup_s3.operation_timeout_ms, 300_000);
    assert_eq!(
        parsed_default
            .source_s3
            .as_ref()
            .unwrap()
            .operation_timeout_ms,
        300_000
    );

    // 2. Valid custom override -> applied to both backup_s3 and source_s3 (and boundary 1000ms).
    let mut custom_map = base_backup_env();
    custom_map.insert("AGISTACK_S3_OPERATION_TIMEOUT_MS", "600000".into());
    let parsed_custom =
        BackupExecEnv::from_lookup(|k| custom_map.get(k).cloned()).expect("custom timeout env");
    assert_eq!(parsed_custom.backup_s3.operation_timeout_ms, 600_000);
    assert_eq!(
        parsed_custom
            .source_s3
            .as_ref()
            .unwrap()
            .operation_timeout_ms,
        600_000
    );

    let mut min_map = base_backup_env();
    min_map.insert("AGISTACK_S3_OPERATION_TIMEOUT_MS", "1000".into());
    let parsed_min =
        BackupExecEnv::from_lookup(|k| min_map.get(k).cloned()).expect("minimum 1000ms timeout");
    assert_eq!(parsed_min.backup_s3.operation_timeout_ms, 1_000);

    // 3. Invalid or too-small overrides must fail with a clear error.
    for bad in ["999", "0", "-5000", "abc", "12.5"] {
        let mut bad_map = base_backup_env();
        bad_map.insert("AGISTACK_S3_OPERATION_TIMEOUT_MS", bad.into());
        let err = BackupExecEnv::from_lookup(|k| bad_map.get(k).cloned())
            .expect_err(&format!("invalid timeout '{bad}' must be rejected"));
        assert!(
            err.contains("AGISTACK_S3_OPERATION_TIMEOUT_MS"),
            "error for '{bad}' must mention env var name, got: {err}"
        );
    }
}
