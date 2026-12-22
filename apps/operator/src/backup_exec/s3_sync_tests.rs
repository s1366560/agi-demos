//! Unit tests for S3 prefix validation and backup/restore object synchronization.

use super::test_support::MemoryObjectTransferStore;
use super::*;
use crate::backup_exec::manifest::sha256_bytes_hex;

#[test]
fn disjoint_prefix_validation_rejects_empty_or_overlapping_purge() {
    assert!(validate_disjoint_s3_prefixes("b", None, "b", Some("backups"), true).is_err());
    assert!(validate_disjoint_s3_prefixes("b", Some(""), "b", Some("backups"), true).is_err());
    assert!(validate_disjoint_s3_prefixes("b", Some("data"), "b", Some("data"), true).is_err());
    assert!(
        validate_disjoint_s3_prefixes("b", Some("data"), "b", Some("data/backups"), true).is_err()
    );
    assert!(validate_disjoint_s3_prefixes("b", Some("data/app"), "b", Some("data"), true).is_err());
    assert!(validate_disjoint_s3_prefixes("b", Some("data"), "b", None, true).is_err());
    assert!(validate_disjoint_s3_prefixes("src", None, "bak", Some("backups"), true).is_err());

    // Safe disjoint or cross-bucket non-empty source prefix:
    assert!(validate_disjoint_s3_prefixes("b", Some("data"), "b", Some("backups"), true).is_ok());
    assert!(validate_disjoint_s3_prefixes("src", Some("data"), "bak", Some("data"), true).is_ok());
    assert!(validate_disjoint_s3_prefixes("src", Some("data"), "bak", None, true).is_ok());

    // Merge mode (purge = false) always allowed:
    assert!(validate_disjoint_s3_prefixes("b", None, "b", None, false).is_ok());

    // Recursive self-backup guard when include_s3_artifacts = true:
    assert!(validate_backup_s3_prefixes("shared", None, "shared", Some("backups"), true).is_err());
    assert!(validate_backup_s3_prefixes("shared", Some("app"), "shared", None, true).is_err());
    assert!(validate_backup_s3_prefixes(
        "shared",
        Some("app"),
        "shared",
        Some("app/backups"),
        true
    )
    .is_err());
    assert!(
        validate_backup_s3_prefixes("shared", Some("app/data"), "shared", Some("app"), true)
            .is_err()
    );
    assert!(
        validate_backup_s3_prefixes("shared", Some("app"), "shared", Some("backups"), true).is_ok()
    );
    assert!(validate_backup_s3_prefixes("src-b", None, "bak-b", None, true).is_ok());
    assert!(validate_backup_s3_prefixes("shared", None, "shared", None, false).is_ok());
}

#[tokio::test]
async fn backup_and_restore_s3_transfer_preserves_checksums_and_merge_semantics() {
    let source = MemoryObjectTransferStore::default();
    let backup = MemoryObjectTransferStore::default();

    source.seed("prod-data/attachments/a.txt", b"alpha".to_vec());
    source.seed("prod-data/spills/b.bin", b"beta-payload".to_vec());
    source.seed("prod-data-sibling/keep.txt", b"sibling-safe".to_vec());
    source.seed("other-prefix/untouched.txt", b"do-not-touch".to_vec());

    let backup_root = backup_root_prefix(Some("nightly"), "b-001").expect("backup root prefix");
    assert_eq!(backup_root, "nightly/b-001");

    let copied = backup_s3_objects(&source, &backup, Some("prod-data"), &backup_root)
        .await
        .expect("backup s3 objects");
    assert_eq!(copied.len(), 2);
    assert_eq!(copied[0].relative_key, "attachments/a.txt");
    assert_eq!(copied[0].backup_key, "nightly/b-001/s3/attachments/a.txt");
    assert_eq!(copied[0].sha256, sha256_bytes_hex(b"alpha"));
    assert_eq!(copied[0].bytes, 5);
    assert_eq!(copied[1].relative_key, "spills/b.bin");

    verify_backup_s3_objects(&backup, &copied)
        .await
        .expect("verify copied s3 objects");

    let manifest = BackupManifest {
        backup_id: "b-001".into(),
        cluster_name: "prod".into(),
        cluster_namespace: "default".into(),
        agistack_image: "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
        created_at: "2026-12-22T05:00:00Z".into(),
        postgres_dump_key: "nightly/b-001/postgres.dump".into(),
        postgres_dump_sha256: sha256_bytes_hex(b"dump"),
        postgres_dump_bytes: 4,
        s3_source_prefix: Some("prod-data".into()),
        s3_objects: copied,
        vault_key_fingerprint: None,
    };

    // Mutate target bucket: overwrite a.txt and add an unrelated extra key under prod-data/.
    source.seed("prod-data/attachments/a.txt", b"corrupted".to_vec());
    source.seed("prod-data/extra/keep-in-merge.txt", b"extra".to_vec());

    // 1. Default upsert/merge mode restores backed-up keys while keeping unrelated keys intact.
    let merge_outcome = restore_s3_objects(
        &source,
        &backup,
        &S3RestoreParams {
            source_bucket: "shared",
            source_prefix: Some("prod-data"),
            backup_bucket: "shared",
            backup_prefix: Some("nightly"),
            manifest_key: "nightly/b-001/manifest.json",
            manifest: &manifest,
            purge_before_restore: false,
        },
    )
    .await
    .expect("merge restore");
    assert_eq!(merge_outcome.restored_count, 2);
    assert_eq!(merge_outcome.purged_count, 0);
    let after_merge = source.snapshot();
    assert_eq!(
        after_merge
            .get("prod-data/attachments/a.txt")
            .map(Vec::as_slice),
        Some(b"alpha".as_slice())
    );
    assert_eq!(
        after_merge
            .get("prod-data/extra/keep-in-merge.txt")
            .map(Vec::as_slice),
        Some(b"extra".as_slice()),
        "merge restore must leave unrelated keys intact"
    );
    assert_eq!(
        after_merge
            .get("other-prefix/untouched.txt")
            .map(Vec::as_slice),
        Some(b"do-not-touch".as_slice())
    );

    // 2. Guarded purge mode deletes stale keys strictly under target prefix, never outside it.
    let purge_outcome = restore_s3_objects(
        &source,
        &backup,
        &S3RestoreParams {
            source_bucket: "shared",
            source_prefix: Some("prod-data"),
            backup_bucket: "shared",
            backup_prefix: Some("nightly"),
            manifest_key: "nightly/b-001/manifest.json",
            manifest: &manifest,
            purge_before_restore: true,
        },
    )
    .await
    .expect("guarded purge restore");
    assert_eq!(purge_outcome.restored_count, 2);
    assert_eq!(purge_outcome.purged_count, 3);
    let after_purge = source.snapshot();
    assert!(!after_purge.contains_key("prod-data/extra/keep-in-merge.txt"));
    assert_eq!(
        after_purge
            .get("prod-data/attachments/a.txt")
            .map(Vec::as_slice),
        Some(b"alpha".as_slice())
    );
    assert_eq!(
        after_purge
            .get("other-prefix/untouched.txt")
            .map(Vec::as_slice),
        Some(b"do-not-touch".as_slice()),
        "guarded purge must never delete outside target prefix"
    );
    assert_eq!(
        after_purge
            .get("prod-data-sibling/keep.txt")
            .map(Vec::as_slice),
        Some(b"sibling-safe".as_slice()),
        "guarded purge must respect '/' segment boundary"
    );

    // 3. Manifest referencing a backup object inside target prefix on shared bucket is rejected on purge.
    let mut malicious = manifest;
    malicious.s3_objects[0].backup_key = "prod-data/stolen.txt".into();
    let err = validate_restore_purge_safety(
        "shared",
        Some("prod-data"),
        "shared",
        Some("nightly"),
        "nightly/b-001/manifest.json",
        &malicious,
        true,
    )
    .expect_err("purge must reject manifest referencing target prefix on shared bucket");
    assert!(err.contains("resides inside target prefix"));
}
