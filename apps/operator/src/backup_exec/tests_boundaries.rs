//! Synthetic boundary verification tests for backup/restore size limits,
//! retention-safe failure semantics, malformed artifacts, and multi-object recovery.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use agistack_storage_s3::S3Config;
use async_trait::async_trait;

use super::env::{ENV_BACKUP_MAX_DUMP_BYTES, ENV_BACKUP_MAX_OBJECT_BYTES};
use super::s3_sync::test_support::MemoryObjectTransferStore;
use super::tests::{sample_key_hex, test_s3_config, MockPgRunner};
use super::*;

struct LimitAwareConnector {
    stores: BTreeMap<String, Arc<MemoryObjectTransferStore>>,
    calls: Mutex<Vec<(String, bool, TransferLimits)>>,
}

impl LimitAwareConnector {
    fn new(entries: &[(&str, Arc<MemoryObjectTransferStore>)]) -> Self {
        let mut stores = BTreeMap::new();
        for (bucket, store) in entries {
            stores.insert((*bucket).to_string(), Arc::clone(store));
        }
        Self {
            stores,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn take_calls(&self) -> Vec<(String, bool, TransferLimits)> {
        std::mem::take(&mut *self.calls.lock().expect("lock calls"))
    }
}

#[async_trait]
impl ObjectStoreConnector for LimitAwareConnector {
    async fn connect(&self, cfg: &S3Config) -> Result<Arc<dyn ObjectTransferStore>, String> {
        self.connect_with_limits(cfg, TransferLimits::default())
            .await
    }

    async fn connect_with_limits(
        &self,
        cfg: &S3Config,
        limits: TransferLimits,
    ) -> Result<Arc<dyn ObjectTransferStore>, String> {
        self.calls.lock().expect("lock calls").push((
            cfg.bucket.clone(),
            cfg.ensure_bucket,
            limits,
        ));
        let store = self
            .stores
            .get(&cfg.bucket)
            .ok_or_else(|| format!("unexpected bucket '{}'", cfg.bucket))?;
        Ok(Arc::clone(store) as Arc<dyn ObjectTransferStore>)
    }
}

fn make_backup_env(
    tmp: &tempfile::TempDir,
    backup_id: &str,
    vault_key: &str,
    limits: TransferLimits,
) -> BackupExecEnv {
    BackupExecEnv {
        backup_id: backup_id.into(),
        cluster_name: "prod-agi".into(),
        cluster_namespace: "agistack".into(),
        cluster_image: "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
        include_s3_artifacts: true,
        database_url: "postgres://agi:secret-pg@pg.svc:5432/agistack".into(),
        vault_master_key: Some(vault_key.into()),
        source_s3: Some(test_s3_config("artifacts", Some("prod-data"))),
        backup_s3: test_s3_config("backups", Some("nightly")),
        max_dump_bytes: limits.max_dump_bytes,
        max_object_bytes: limits.max_object_bytes,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: tmp.path().join(format!("{backup_id}-term.json")),
    }
}

fn make_restore_env(
    tmp: &tempfile::TempDir,
    restore_name: &str,
    manifest_key: &str,
    vault_key: &str,
    limits: TransferLimits,
) -> RestoreExecEnv {
    RestoreExecEnv {
        restore_name: restore_name.into(),
        cluster_name: "prod-agi".into(),
        cluster_namespace: "agistack".into(),
        manifest_key: manifest_key.into(),
        restore_s3_artifacts: true,
        purge_s3_prefix_before_restore: false,
        ignore_vault_key_mismatch: false,
        validate_only: false,
        database_url: "postgres://agi:secret-pg@pg.svc:5432/agistack".into(),
        vault_master_key: Some(vault_key.into()),
        source_s3: Some(test_s3_config("artifacts", Some("prod-data"))),
        backup_s3: test_s3_config("backups", Some("nightly")),
        max_dump_bytes: limits.max_dump_bytes,
        max_object_bytes: limits.max_object_bytes,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: tmp.path().join(format!("{restore_name}-term.json")),
    }
}

#[tokio::test]
async fn exact_limit_boundary_and_dump_larger_than_object_cap_succeed_end_to_end() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Simulate a PostgreSQL dump larger than max_object_bytes (streaming file path)
    // and hitting exact max_dump_bytes, alongside an S3 artifact hitting exact max_object_bytes.
    let limits = TransferLimits {
        max_object_bytes: 2048,
        max_dump_bytes: 4096,
    };
    let source = Arc::new(MemoryObjectTransferStore::with_limits(limits));
    let backup = Arc::new(MemoryObjectTransferStore::with_limits(limits));
    let exact_obj = vec![0xABu8; 2048];
    let exact_dump: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
    source.seed("prod-data/exact.bin", exact_obj.clone());

    let pg = MockPgRunner::new(&exact_dump);
    let key = sample_key_hex(0x61);
    let connector = LimitAwareConnector::new(&[
        ("artifacts", Arc::clone(&source)),
        ("backups", Arc::clone(&backup)),
    ]);

    let bk_env = make_backup_env(&tmp, "b-exact", &key, limits);
    let bk_summary = run_backup_with_connector(&bk_env, &pg, &connector)
        .await
        .expect("exact-limit backup with dump > max_object_bytes must succeed");
    assert!(bk_summary.ok);
    assert_eq!(bk_summary.postgres_dump_bytes, Some(4096));
    assert_eq!(bk_summary.s3_object_count, Some(1));
    let calls = connector.take_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].2, limits);
    assert_eq!(calls[1].2, limits);

    // Validate-only succeeds without invoking pg_restore or touching source S3.
    let mut val_env = make_restore_env(
        &tmp,
        "r-exact-val",
        "nightly/b-exact/manifest.json",
        &key,
        limits,
    );
    val_env.validate_only = true;
    let val_summary = run_restore_with_connector(&val_env, &pg, &connector)
        .await
        .expect("exact-limit validate-only succeeds");
    assert!(val_summary.ok);
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connector.take_calls().len(), 1);

    // Full restore overwrites mutated artifact and passes exact 4096-byte dump to pg_restore.
    source.seed("prod-data/exact.bin", b"mutated".to_vec());
    let rs_env = make_restore_env(
        &tmp,
        "r-exact",
        "nightly/b-exact/manifest.json",
        &key,
        limits,
    );
    let rs_summary = run_restore_with_connector(&rs_env, &pg, &connector)
        .await
        .expect("exact-limit full restore succeeds");
    assert!(rs_summary.ok);
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        source
            .snapshot()
            .get("prod-data/exact.bin")
            .map(Vec::as_slice),
        Some(exact_obj.as_slice())
    );
}

#[tokio::test]
async fn oversized_dump_fails_before_upload_or_manifest_and_preserves_prior_backups() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let limits = TransferLimits {
        max_object_bytes: 2048,
        max_dump_bytes: 4096,
    };
    let source = Arc::new(MemoryObjectTransferStore::with_limits(limits));
    let backup = Arc::new(MemoryObjectTransferStore::with_limits(limits));
    source.seed("prod-data/doc.txt", b"healthy-doc".to_vec());
    let key = sample_key_hex(0x62);
    let connector = LimitAwareConnector::new(&[
        ("artifacts", Arc::clone(&source)),
        ("backups", Arc::clone(&backup)),
    ]);

    // 1. Seed a healthy prior backup that must remain untouched if the next backup fails.
    let healthy_pg = MockPgRunner::new(&vec![0x11u8; 4096]);
    let bk_ok_env = make_backup_env(&tmp, "b-prev-ok", &key, limits);
    run_backup_with_connector(&bk_ok_env, &healthy_pg, &connector)
        .await
        .expect("prior valid backup succeeds");
    let prior_snapshot = backup.snapshot();
    assert!(prior_snapshot.contains_key("nightly/b-prev-ok/manifest.json"));

    // 2. Oversized PG dump (limit + 1) must fail BEFORE uploading dump or manifest.
    let oversized_pg = MockPgRunner::new(&vec![0x22u8; 4097]);
    let bk_over_env = make_backup_env(&tmp, "b-over-dump", &key, limits);
    let err = run_backup_with_connector(&bk_over_env, &oversized_pg, &connector)
        .await
        .expect_err("oversized dump must fail before publishing backup");
    assert!(
        err.contains("exceeds backup/restore limit") && err.contains("4097"),
        "unexpected error: {err}"
    );
    let after_fail = backup.snapshot();
    assert!(
        !after_fail.contains_key("nightly/b-over-dump/postgres.dump"),
        "oversized dump must not be uploaded"
    );
    assert!(
        !after_fail.contains_key("nightly/b-over-dump/manifest.json"),
        "manifest must not be published for oversized dump"
    );
    assert_eq!(
        after_fail, prior_snapshot,
        "prior valid backups must remain completely untouched"
    );

    let term_raw = std::fs::read_to_string(&bk_over_env.termination_log_path)
        .expect("read redacted failure termination summary");
    assert!(!term_raw.contains("secret-pg"));
    assert!(!term_raw.contains(&key));
    let summary: TerminationSummary = serde_json::from_str(&term_raw).expect("valid summary json");
    assert!(!summary.ok);
    assert_eq!(summary.operation, "backup");
    assert_eq!(summary.backup_id.as_deref(), Some("b-over-dump"));

    // 3. Oversized S3 artifact (max_object_bytes + 1) must fail before publishing manifest.json.
    source.seed("prod-data/too-large.bin", vec![0x33u8; 2049]);
    let bk_over_obj_env = make_backup_env(&tmp, "b-over-obj", &key, limits);
    let err = run_backup_with_connector(&bk_over_obj_env, &healthy_pg, &connector)
        .await
        .expect_err("oversized S3 object must fail before publishing manifest");
    assert!(
        err.contains("max_object_bytes"),
        "unexpected S3 object limit error: {err}"
    );
    assert!(
        !backup
            .snapshot()
            .contains_key("nightly/b-over-obj/manifest.json"),
        "manifest must never be published when an S3 object exceeds limit"
    );
    assert!(
        backup
            .snapshot()
            .contains_key("nightly/b-prev-ok/manifest.json"),
        "prior valid backup remains restorable"
    );
}

#[tokio::test]
async fn restore_rejects_limit_mismatch_empty_dump_missing_artifacts_and_traversal_in_phase_1() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let wide_limits = TransferLimits {
        max_object_bytes: 4096,
        max_dump_bytes: 8192,
    };
    let source = Arc::new(MemoryObjectTransferStore::with_limits(wide_limits));
    let backup = Arc::new(MemoryObjectTransferStore::with_limits(wide_limits));
    source.seed("prod-data/artifact.bin", vec![0x44u8; 2048]);

    let key = sample_key_hex(0x63);
    let pg = MockPgRunner::new(&vec![0x55u8; 4096]);
    let bk_env = make_backup_env(&tmp, "b-wide", &key, wide_limits);
    run_backup_with_deps(&bk_env, &pg, Some(source.as_ref()), backup.as_ref())
        .await
        .expect("wide backup succeeds");

    // 1. Empty 0-byte PG dump rejected on backup before writing any object.
    let empty_pg = MockPgRunner::new(b"");
    let empty_env = make_backup_env(&tmp, "b-empty", &key, wide_limits);
    let err = run_backup_with_deps(
        &empty_env,
        &empty_pg,
        Some(source.as_ref()),
        backup.as_ref(),
    )
    .await
    .expect_err("0-byte dump must fail");
    assert!(err.contains("0-byte"));
    assert!(!backup
        .snapshot()
        .contains_key("nightly/b-empty/manifest.json"));

    let connector = LimitAwareConnector::new(&[
        ("artifacts", Arc::clone(&source)),
        ("backups", Arc::clone(&backup)),
    ]);

    // 2. Restore with tighter max_dump_bytes rejects BEFORE pg_restore or target S3 connect.
    let tight_dump_limits = TransferLimits {
        max_object_bytes: 4096,
        max_dump_bytes: 4095,
    };
    let tight_dump_env = make_restore_env(
        &tmp,
        "r-tight-dump",
        "nightly/b-wide/manifest.json",
        &key,
        tight_dump_limits,
    );
    let err = run_restore_with_connector(&tight_dump_env, &pg, &connector)
        .await
        .expect_err("restore with smaller max_dump_bytes must fail in Phase 1");
    assert!(err.contains("exceeding restore limit") && err.contains("4095"));
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connector.take_calls().len(), 1);

    // 3. Restore with tighter max_object_bytes rejects BEFORE pg_restore or target S3 connect.
    let tight_obj_limits = TransferLimits {
        max_object_bytes: 2047,
        max_dump_bytes: 8192,
    };
    let tight_obj_env = make_restore_env(
        &tmp,
        "r-tight-obj",
        "nightly/b-wide/manifest.json",
        &key,
        tight_obj_limits,
    );
    let err = run_restore_with_connector(&tight_obj_env, &pg, &connector)
        .await
        .expect_err("restore with smaller max_object_bytes must fail in Phase 1");
    assert!(err.contains("exceeding restore limit") && err.contains("2047"));
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 0);
    assert_eq!(connector.take_calls().len(), 1);

    // 4. Missing manifest, missing dump, missing S3 object, and traversal key all fail Phase 1.
    let missing_manifest_env = make_restore_env(
        &tmp,
        "r-missing-manifest",
        "nightly/does-not-exist/manifest.json",
        &key,
        wide_limits,
    );
    assert!(
        run_restore_with_connector(&missing_manifest_env, &pg, &connector)
            .await
            .expect_err("missing manifest must fail")
            .contains("not found")
    );

    let orig_dump = backup
        .get_bytes("nightly/b-wide/postgres.dump")
        .await
        .unwrap()
        .unwrap();
    backup
        .delete_key("nightly/b-wide/postgres.dump")
        .await
        .unwrap();
    let rs_env = make_restore_env(
        &tmp,
        "r-missing-dump",
        "nightly/b-wide/manifest.json",
        &key,
        wide_limits,
    );
    assert!(run_restore_with_connector(&rs_env, &pg, &connector)
        .await
        .expect_err("missing dump must fail")
        .contains("missing"));
    backup.seed("nightly/b-wide/postgres.dump", orig_dump);

    let orig_obj = backup
        .get_bytes("nightly/b-wide/s3/artifact.bin")
        .await
        .unwrap()
        .unwrap();
    backup
        .delete_key("nightly/b-wide/s3/artifact.bin")
        .await
        .unwrap();
    assert!(run_restore_with_connector(&rs_env, &pg, &connector)
        .await
        .expect_err("missing s3 artifact must fail")
        .contains("missing"));
    backup.seed("nightly/b-wide/s3/artifact.bin", orig_obj);

    let orig_manifest = backup
        .get_bytes("nightly/b-wide/manifest.json")
        .await
        .unwrap()
        .unwrap();
    let mut bad_manifest: BackupManifest = serde_json::from_slice(&orig_manifest).unwrap();
    bad_manifest.s3_objects[0].relative_key = "../escape.bin".into();
    backup.seed(
        "nightly/b-wide/manifest.json",
        serde_json::to_vec(&bad_manifest).unwrap(),
    );
    assert!(run_restore_with_connector(&rs_env, &pg, &connector)
        .await
        .is_err());
    backup.seed("nightly/b-wide/manifest.json", orig_manifest);
    assert_eq!(
        pg.restore_calls.load(Ordering::SeqCst),
        0,
        "none of the Phase 1 failure cases may invoke pg_restore"
    );
}

#[tokio::test]
async fn synthetic_multi_object_dataset_roundtrips_through_mutation_and_guarded_purge_restore() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let limits = TransferLimits {
        max_object_bytes: 16 * 1024,
        max_dump_bytes: 64 * 1024,
    };
    let source = MemoryObjectTransferStore::with_limits(limits);
    let backup = MemoryObjectTransferStore::with_limits(limits);

    let mut expected_dataset = BTreeMap::new();
    for idx in 0..20usize {
        let rel = format!("tenants/t-{}/sessions/s-{idx:02}/blob.bin", idx % 4);
        let payload: Vec<u8> = (0..(128 + idx * 37))
            .map(|b| ((b * 13 + idx * 7) % 256) as u8)
            .collect();
        let full_key = format!("prod-data/{rel}");
        source.seed(full_key.clone(), payload.clone());
        expected_dataset.insert(full_key, payload);
    }
    // Sibling prefix must never be backed up or purged.
    source.seed("prod-data-archive/keep.bin", b"do-not-delete".to_vec());

    let synthetic_dump: Vec<u8> = (0..24_576).map(|i| ((i * 29 + 3) % 256) as u8).collect();
    let pg = MockPgRunner::new(&synthetic_dump);
    let key = sample_key_hex(0x64);

    let bk_env = make_backup_env(&tmp, "b-synth-20", &key, limits);
    let bk_summary = run_backup_with_deps(&bk_env, &pg, Some(&source), &backup)
        .await
        .expect("synthetic dataset backup succeeds");
    assert!(bk_summary.ok);
    assert_eq!(bk_summary.s3_object_count, Some(20));
    assert_eq!(bk_summary.postgres_dump_bytes, Some(24_576));

    // Corrupt existing live objects, delete some, and inject stale extra keys.
    source.seed(
        "prod-data/tenants/t-0/sessions/s-00/blob.bin",
        b"corrupted".to_vec(),
    );
    source
        .delete_key("prod-data/tenants/t-3/sessions/s-19/blob.bin")
        .await
        .unwrap();
    source.seed("prod-data/stale/orphan-1.tmp", b"stale-1".to_vec());
    source.seed("prod-data/stale/orphan-2.tmp", b"stale-2".to_vec());

    let mut rs_env = make_restore_env(
        &tmp,
        "r-synth-purge",
        "nightly/b-synth-20/manifest.json",
        &key,
        limits,
    );
    rs_env.purge_s3_prefix_before_restore = true;
    let rs_summary = run_restore_with_deps(&rs_env, &pg, Some(&source), &backup)
        .await
        .expect("synthetic dataset guarded-purge restore succeeds");
    assert!(rs_summary.ok);
    assert_eq!(rs_summary.s3_object_count, Some(20));
    assert_eq!(rs_summary.s3_purged_count, Some(21)); // 19 surviving + 2 orphans
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 1);

    let mut expected_after = expected_dataset;
    expected_after.insert(
        "prod-data-archive/keep.bin".into(),
        b"do-not-delete".to_vec(),
    );
    assert_eq!(source.snapshot(), expected_after);
}

#[test]
fn transfer_limit_env_vars_parse_defaults_custom_overrides_and_reject_invalid_values() {
    let base_backup = || -> BTreeMap<&'static str, String> {
        BTreeMap::from([
            (crate::builders::ENV_BACKUP_ID, "b-limits".into()),
            (crate::builders::ENV_CLUSTER_NAME, "prod-agi".into()),
            (crate::builders::ENV_CLUSTER_NAMESPACE, "agistack".into()),
            (
                crate::builders::ENV_CLUSTER_IMAGE,
                "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
            ),
            (crate::builders::ENV_BACKUP_INCLUDE_S3, "0".into()),
            (
                crate::builders::ENV_DATABASE_URL,
                "postgres://agi:pgpass@pg.svc:5432/agistack".into(),
            ),
            (crate::builders::ENV_BACKUP_S3_BUCKET, "backups".into()),
            (crate::builders::ENV_BACKUP_S3_ACCESS_KEY, "bak-ak".into()),
            (crate::builders::ENV_BACKUP_S3_SECRET_KEY, "bak-sk".into()),
        ])
    };
    let base_restore = || -> BTreeMap<&'static str, String> {
        BTreeMap::from([
            (crate::builders::ENV_RESTORE_NAME, "r-limits".into()),
            (crate::builders::ENV_CLUSTER_NAME, "prod-agi".into()),
            (crate::builders::ENV_CLUSTER_NAMESPACE, "agistack".into()),
            (
                crate::builders::ENV_RESTORE_MANIFEST_KEY,
                "b-limits/manifest.json".into(),
            ),
            (crate::builders::ENV_RESTORE_S3_ARTIFACTS, "0".into()),
            (
                crate::builders::ENV_DATABASE_URL,
                "postgres://agi:pgpass@pg.svc:5432/agistack".into(),
            ),
            (crate::builders::ENV_BACKUP_S3_BUCKET, "backups".into()),
            (crate::builders::ENV_BACKUP_S3_ACCESS_KEY, "bak-ak".into()),
            (crate::builders::ENV_BACKUP_S3_SECRET_KEY, "bak-sk".into()),
        ])
    };

    // 1. Defaults match between BackupExecEnv and RestoreExecEnv.
    let bk_def = BackupExecEnv::from_lookup(|k| base_backup().get(k).cloned()).unwrap();
    let rs_def = RestoreExecEnv::from_lookup(|k| base_restore().get(k).cloned(), false).unwrap();
    assert_eq!(bk_def.max_dump_bytes, DEFAULT_TRANSFER_MAX_DUMP_BYTES);
    assert_eq!(bk_def.max_object_bytes, DEFAULT_TRANSFER_MAX_OBJECT_BYTES);
    assert_eq!(bk_def.transfer_limits(), rs_def.transfer_limits());

    // 2. Valid custom overrides apply identically to both envs.
    let mut bk_custom = base_backup();
    bk_custom.insert(ENV_BACKUP_MAX_DUMP_BYTES, "17179869184".into()); // 16 GiB
    bk_custom.insert(ENV_BACKUP_MAX_OBJECT_BYTES, "134217728".into()); // 128 MiB
    let parsed_bk = BackupExecEnv::from_lookup(|k| bk_custom.get(k).cloned()).unwrap();
    assert_eq!(parsed_bk.max_dump_bytes, 16 * 1024 * 1024 * 1024);
    assert_eq!(parsed_bk.max_object_bytes, 128 * 1024 * 1024);

    let mut rs_custom = base_restore();
    rs_custom.insert(ENV_BACKUP_MAX_DUMP_BYTES, "17179869184".into());
    rs_custom.insert(ENV_BACKUP_MAX_OBJECT_BYTES, "134217728".into());
    let parsed_rs = RestoreExecEnv::from_lookup(|k| rs_custom.get(k).cloned(), false).unwrap();
    assert_eq!(parsed_bk.transfer_limits(), parsed_rs.transfer_limits());

    // 3. Zero, negative, or non-integer values are rejected cleanly.
    for var in [ENV_BACKUP_MAX_DUMP_BYTES, ENV_BACKUP_MAX_OBJECT_BYTES] {
        for bad in ["0", "-1", "512MiB", "abc"] {
            let mut m = base_backup();
            m.insert(var, bad.into());
            let err = BackupExecEnv::from_lookup(|k| m.get(k).cloned())
                .expect_err(&format!("invalid {var}='{bad}' must be rejected"));
            assert!(
                err.contains(var),
                "error for {var}='{bad}' must name var: {err}"
            );
        }
    }
}
