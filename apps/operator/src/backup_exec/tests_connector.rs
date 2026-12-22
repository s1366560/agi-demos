//! Unit tests for read-only S3 connection enforcement, deferred Phase 2 restore S3 connection,
//! and CLI env parse/validation `TerminationSummary` recording.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use agistack_storage_s3::S3Config;
use async_trait::async_trait;

use super::s3_sync::test_support::MemoryObjectTransferStore;
use super::tests::{sample_key_hex, test_s3_config, MockPgRunner};
use super::*;

struct RecordingConnector {
    stores: BTreeMap<String, Arc<MemoryObjectTransferStore>>,
    calls: Mutex<Vec<(String, bool)>>,
}

impl RecordingConnector {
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

    fn take_calls(&self) -> Vec<(String, bool)> {
        std::mem::take(&mut *self.calls.lock().expect("lock calls"))
    }
}

#[async_trait]
impl ObjectStoreConnector for RecordingConnector {
    async fn connect(&self, cfg: &S3Config) -> Result<Arc<dyn ObjectTransferStore>, String> {
        self.calls
            .lock()
            .expect("lock calls")
            .push((cfg.bucket.clone(), cfg.ensure_bucket));
        let store = self
            .stores
            .get(&cfg.bucket)
            .ok_or_else(|| format!("unexpected bucket '{}'", cfg.bucket))?;
        Ok(Arc::clone(store) as Arc<dyn ObjectTransferStore>)
    }
}

#[tokio::test]
async fn read_only_s3_config_forces_ensure_bucket_false_and_defers_restore_source_connection() {
    let mut cfg = test_s3_config("artifacts", Some("prod-data"));
    cfg.ensure_bucket = true;
    cfg.force_path_style = true;
    let ro = read_only_s3_config(&cfg);
    assert!(
        !ro.ensure_bucket,
        "read_only_s3_config must clear ensure_bucket"
    );
    assert!(ro.force_path_style);
    assert_eq!(ro.bucket, "artifacts");
    assert_eq!(ro.key_prefix.as_deref(), Some("prod-data"));

    let tmp = tempfile::tempdir().expect("tempdir");
    let term_log = tmp.path().join("connector-term.json");
    let source = Arc::new(MemoryObjectTransferStore::default());
    let backup = Arc::new(MemoryObjectTransferStore::default());
    source.seed("prod-data/item.txt", b"payload-1".to_vec());

    let connector = RecordingConnector::new(&[
        ("artifacts", Arc::clone(&source)),
        ("backups", Arc::clone(&backup)),
    ]);
    let pg = MockPgRunner::new(b"PGDMP-CONNECTOR-TEST");
    let key_a = sample_key_hex(0x33);
    let key_b = sample_key_hex(0x44);

    let mut src_cfg = test_s3_config("artifacts", Some("prod-data"));
    src_cfg.ensure_bucket = true;
    let mut bak_cfg = test_s3_config("backups", Some("nightly"));
    bak_cfg.ensure_bucket = true;

    // 1. Backup connects backup_s3 with ensure_bucket=true, but source_s3 strictly read-only (false).
    let backup_env = BackupExecEnv {
        backup_id: "b-conn-1".into(),
        cluster_name: "prod".into(),
        cluster_namespace: "default".into(),
        cluster_image: "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
        include_s3_artifacts: true,
        database_url: "postgres://agi:pw@pg.svc:5432/agistack".into(),
        vault_master_key: Some(key_a.clone()),
        source_s3: Some(src_cfg.clone()),
        backup_s3: bak_cfg.clone(),
        max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        max_object_bytes: DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: term_log.clone(),
    };
    let bk_summary = run_backup_with_connector(&backup_env, &pg, &connector)
        .await
        .expect("backup via connector");
    assert!(bk_summary.ok);
    assert_eq!(
        connector.take_calls(),
        vec![
            ("backups".to_string(), true),
            ("artifacts".to_string(), false)
        ]
    );

    let base_restore = RestoreExecEnv {
        restore_name: "r-conn-1".into(),
        cluster_name: "prod".into(),
        cluster_namespace: "default".into(),
        manifest_key: "nightly/b-conn-1/manifest.json".into(),
        restore_s3_artifacts: true,
        purge_s3_prefix_before_restore: false,
        ignore_vault_key_mismatch: false,
        validate_only: true,
        database_url: "postgres://agi:pw@pg.svc:5432/agistack".into(),
        vault_master_key: Some(key_a.clone()),
        source_s3: Some(src_cfg),
        backup_s3: bak_cfg,
        max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        max_object_bytes: DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
        scratch_dir: tmp.path().to_path_buf(),
        termination_log_path: term_log,
    };

    // 2. --validate-only connects ONLY backup_s3 with ensure_bucket=false; target source_s3 never connected.
    let val_summary = run_restore_with_connector(&base_restore, &pg, &connector)
        .await
        .expect("validate-only via connector");
    assert!(val_summary.ok);
    assert_eq!(
        connector.take_calls(),
        vec![("backups".to_string(), false)],
        "validate-only must read backup_s3 with ensure_bucket=false and never touch source_s3"
    );
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 0);

    // 3. Full restore failing Phase 1 (vault mismatch) never connects target source_s3.
    let mut bad_vault = base_restore.clone();
    bad_vault.validate_only = false;
    bad_vault.vault_master_key = Some(key_b);
    assert!(run_restore_with_connector(&bad_vault, &pg, &connector)
        .await
        .is_err());
    assert_eq!(
        connector.take_calls(),
        vec![("backups".to_string(), false)],
        "Phase 1 vault mismatch must fail before connecting target source_s3"
    );
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 0);

    // 4. Full restore failing Phase 1 (tampered PG dump) never connects target source_s3.
    let mut full_restore = base_restore;
    full_restore.validate_only = false;
    let orig_dump = backup
        .get_bytes("nightly/b-conn-1/postgres.dump")
        .await
        .unwrap()
        .unwrap();
    backup.seed("nightly/b-conn-1/postgres.dump", b"TAMPERED".to_vec());
    assert!(run_restore_with_connector(&full_restore, &pg, &connector)
        .await
        .is_err());
    assert_eq!(
        connector.take_calls(),
        vec![("backups".to_string(), false)],
        "Phase 1 checksum failure must fail before connecting target source_s3"
    );
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 0);
    backup.seed("nightly/b-conn-1/postgres.dump", orig_dump);

    // 5. Full restore passing Phase 1 connects backup_s3 (false) then source_s3 (true) in Phase 2.
    source.seed("prod-data/item.txt", b"dirty".to_vec());
    let ok_summary = run_restore_with_connector(&full_restore, &pg, &connector)
        .await
        .expect("full restore via connector");
    assert!(ok_summary.ok);
    assert_eq!(
        connector.take_calls(),
        vec![
            ("backups".to_string(), false),
            ("artifacts".to_string(), true)
        ]
    );
    assert_eq!(pg.restore_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        source
            .get_bytes("prod-data/item.txt")
            .await
            .unwrap()
            .as_deref(),
        Some(b"payload-1".as_slice())
    );
}

#[test]
fn env_parse_and_validation_failures_write_redacted_termination_summary() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let term_log = tmp.path().join("env-fail.json");
    let term_path = term_log.to_string_lossy().to_string();

    // 1. Recursive self-backup validation failure via load_backup_env_from_lookup writes TerminationSummary.
    let secret_pw = "pg-very-secret-pw-123";
    let vault_key = sample_key_hex(0x55);
    let recursive_map = BTreeMap::from([
        ("AGISTACK_BACKUP_ID", "bk-recursive".to_string()),
        ("AGISTACK_CLUSTER_NAME", "prod".to_string()),
        ("AGISTACK_CLUSTER_NAMESPACE", "default".to_string()),
        (
            "AGISTACK_CLUSTER_IMAGE",
            "ghcr.io/s1366560/agistack-host:v0.3.0".to_string(),
        ),
        ("AGISTACK_BACKUP_INCLUDE_S3", "1".to_string()),
        (
            "DATABASE_URL",
            format!("postgres://agi:{secret_pw}@pg.svc:5432/agistack"),
        ),
        ("AGISTACK_VAULT_MASTER_KEY", vault_key.clone()),
        ("AGISTACK_S3_BUCKET", "shared-b".to_string()),
        ("AGISTACK_S3_KEY_PREFIX", "data".to_string()),
        ("AGISTACK_S3_ACCESS_KEY", "src-ak-secret".to_string()),
        ("AGISTACK_S3_SECRET_KEY", "src-sk-secret".to_string()),
        ("AGISTACK_BACKUP_S3_BUCKET", "shared-b".to_string()),
        ("AGISTACK_BACKUP_S3_PREFIX", "data/backups".to_string()),
        ("AGISTACK_BACKUP_S3_ACCESS_KEY", "bak-ak-secret".to_string()),
        ("AGISTACK_BACKUP_S3_SECRET_KEY", "bak-sk-secret".to_string()),
        ("AGISTACK_TERMINATION_LOG_PATH", term_path),
    ]);
    let err = load_backup_env_from_lookup(|k| recursive_map.get(k).cloned())
        .expect_err("recursive backup env must fail");
    assert!(err.contains("recursive self-backup"));
    let raw = std::fs::read_to_string(&term_log).expect("read backup failure termination log");
    assert!(raw.len() <= MAX_TERMINATION_SUMMARY_BYTES);
    assert!(
        !raw.contains(secret_pw) && !raw.contains(&vault_key) && !raw.contains("src-sk-secret")
    );
    let parsed: TerminationSummary = serde_json::from_str(&raw).expect("parse backup failure json");
    assert!(!parsed.ok);
    assert_eq!(parsed.operation, "backup");
    assert_eq!(parsed.backup_id.as_deref(), Some("bk-recursive"));

    // 2. Restore env failure with --validate-only writes redacted failure TerminationSummary.
    let term_restore = tmp.path().join("restore-env-fail.json");
    let restore_map = BTreeMap::from([
        ("AGISTACK_RESTORE_NAME", "rs-1".to_string()),
        ("AGISTACK_CLUSTER_NAME", "prod".to_string()),
        ("AGISTACK_CLUSTER_NAMESPACE", "default".to_string()),
        (
            "AGISTACK_RESTORE_MANIFEST_KEY",
            "nightly/b1/manifest.json".to_string(),
        ),
        (
            "DATABASE_URL",
            format!("http://agi:{secret_pw}@pg.svc:5432/agistack"),
        ),
        ("AGISTACK_VAULT_MASTER_KEY", vault_key.clone()),
        ("AGISTACK_BACKUP_S3_BUCKET", "backups".to_string()),
        ("AGISTACK_BACKUP_S3_ACCESS_KEY", "bak-ak".to_string()),
        ("AGISTACK_BACKUP_S3_SECRET_KEY", "bak-sk".to_string()),
        ("AGISTACK_S3_BUCKET", "artifacts".to_string()),
        ("AGISTACK_S3_ACCESS_KEY", "src-ak".to_string()),
        ("AGISTACK_S3_SECRET_KEY", "src-sk".to_string()),
        (
            "AGISTACK_TERMINATION_LOG_PATH",
            term_restore.to_string_lossy().to_string(),
        ),
    ]);
    let err = load_restore_env_from_lookup(|k| restore_map.get(k).cloned(), true)
        .expect_err("invalid DATABASE_URL scheme must fail");
    assert!(!err.contains(secret_pw));
    let raw_rs = std::fs::read_to_string(&term_restore).expect("read restore failure log");
    assert!(raw_rs.len() <= MAX_TERMINATION_SUMMARY_BYTES);
    assert!(!raw_rs.contains(secret_pw) && !raw_rs.contains(&vault_key));
    let parsed_rs: TerminationSummary = serde_json::from_str(&raw_rs).expect("parse restore json");
    assert!(!parsed_rs.ok);
    assert_eq!(parsed_rs.operation, "restore-validate");
    assert_eq!(parsed_rs.validate_only, Some(true));
    assert_eq!(
        parsed_rs.manifest_key.as_deref(),
        Some("nightly/b1/manifest.json")
    );

    // 3. Direct redaction check when an error message leaks secret values from env.
    let term_redact = tmp.path().join("redact-fail.json");
    let mut redact_map = restore_map;
    redact_map.insert(
        "AGISTACK_TERMINATION_LOG_PATH",
        term_redact.to_string_lossy().to_string(),
    );
    let leaked_err = format!("failed using {secret_pw} and {vault_key}");
    let redacted = record_env_failure_from_lookup(
        |k| redact_map.get(k).cloned(),
        "restore",
        Some(false),
        &leaked_err,
    );
    assert!(!redacted.contains(secret_pw) && !redacted.contains(&vault_key));
    assert!(redacted.contains("[REDACTED]"));
    let disk_redact = std::fs::read_to_string(&term_redact).expect("read redact log");
    assert!(!disk_redact.contains(secret_pw) && !disk_redact.contains(&vault_key));
}
