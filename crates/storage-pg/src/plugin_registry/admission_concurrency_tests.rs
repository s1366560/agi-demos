//! Live PostgreSQL (`TEST_DATABASE_URL`) TDD concurrency and admission tests
//! for RFC 0001 Phase 1B:
//! 1. Document-binding, UI-lease, and journal policy admission serialization with
//!    `stage_unreferenced_for_gc` (rejecting non-active artifacts and eliminating
//!    MVCC write-skew between admission and GC tombstoning).
//! 2. Canonical project-wide artifact lock ordering in `commit_desired_mutation`
//!    preventing AB-BA deadlocks across concurrent profiles in the same project.

use agistack_core::agent::session::SessionVisibility;
use agistack_core::ports::session_document::{
    DocumentAddress, DocumentMutation, DocumentPurpose, SessionDocumentError, SessionDocumentStore,
};
use serde_json::json;

use super::*;
use crate::{PgStore, PgUiLeaseRow};

const SHA_1: &str = "4444444444444444444444444444444444444444444444444444444444444444";
const SHA_2: &str = "5555555555555555555555555555555555555555555555555555555555555555";
const SHA_3: &str = "6666666666666666666666666666666666666666666666666666666666666666";
const SHA_4: &str = "7777777777777777777777777777777777777777777777777777777777777777";

async fn connect_live_store() -> Option<PgStore> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let store = PgStore::connect(&url, 16).await.expect("connect test pg");
    store.migrate().await.expect("run migrations 0001..0016");
    Some(store)
}

async fn seed_artifact(
    reg: &PgPluginRegistryStore,
    plugin_id: &str,
    version: &str,
    archive_sha256: &str,
    dir_sha256: &str,
    activate: bool,
    gc_after_ms: Option<i64>,
) {
    let res = reg
        .reserve_artifact_generation(&ReserveArtifactInput {
            archive_sha256: archive_sha256.into(),
            dir_sha256: dir_sha256.into(),
            plugin_id: plugin_id.into(),
            version: version.into(),
            schema_version: "2.1".into(),
            runtime_kind: "wasm_module".into(),
            parallel: true,
            signer_key_id: Some("official-key".into()),
            package_trust_json: json!({"trusted": true}),
            manifest_json: json!({"id": plugin_id, "version": version}),
            archive_bytes: 2048,
            now_ms: 1_000,
        })
        .await
        .expect("reserve artifact");
    let ReserveArtifactOutcome::MustUpload { record, .. } = res else {
        panic!("expected MustUpload, got {res:?}");
    };
    if activate {
        reg.activate_artifact(archive_sha256, record.storage_generation)
            .await
            .expect("activate artifact")
            .expect("active record");
        if let Some(after_ms) = gc_after_ms {
            assert!(reg.mark_gc_after(archive_sha256, after_ms).await.unwrap());
        }
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL PostgreSQL instance"]
async fn pg_live_0016_document_and_ui_lease_admission_serialize_with_gc_and_reject_deleting() {
    let Some(store) = connect_live_store().await else {
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let proj = format!("proj_adm_{suffix}");
    let reg = store
        .plugin_registry(&proj, "cloud", Some("env/test"))
        .unwrap();
    let docs = store.plugin_documents(&proj);
    let ui_leases = store.ui_leases(&proj);

    // 1. Tombstone SHA_1 first; admitting a session document binding or UI lease pin to the
    //    deleting artifact MUST be rejected (never creating a retained ref to a deleting artifact).
    let dir_1 = format!("dir-doc-1-{suffix}");
    seed_artifact(
        &reg,
        "agistack.doc-plugin",
        "1.0.0",
        SHA_1,
        &dir_1,
        true,
        Some(2_000),
    )
    .await;

    let sid_1 = format!("sess-1-{suffix}");
    sqlx::query(
        "INSERT INTO session_headers (tenant_id, project_id, session_id, created_at_ms, updated_at_ms)
         VALUES ($1, $2, $3, 1000, 1000)",
    )
    .bind("org-1")
    .bind(&proj)
    .bind(&sid_1)
    .execute(store.pool())
    .await
    .expect("insert session header 1");

    let key_1 = DocumentAddress {
        visibility: SessionVisibility::Tenant,
        plugin: "agistack.doc-plugin".into(),
        session_id: sid_1.clone(),
        tenant: Some("org-1".into()),
        purpose: DocumentPurpose::Legacy("plans".into()),
    };
    let initial_1 = docs.read(key_1.clone()).await.expect("read initial doc 1");

    let staged = reg
        .stage_unreferenced_for_gc(StageGcOptions {
            now_ms: 3_000,
            staging_orphan_grace_ms: 1_000,
            limit: 10,
        })
        .await
        .expect("stage SHA_1");
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0].archive_sha256, SHA_1);

    // Document binding admission to deleting SHA_1 MUST fail with Conflict and leave no binding.
    let bind_err = docs
        .compare_exchange(
            key_1.clone(),
            DocumentMutation {
                revision: initial_1.revision,
                binding_revision: initial_1.binding_revision,
                artifact: Some(dir_1.clone()),
                retain: Some(true),
                value: json!({"approved": dir_1}),
            },
        )
        .await;
    assert_eq!(
        bind_err,
        Err(SessionDocumentError::Conflict),
        "document binding admission must reject a deleting artifact"
    );
    assert!(!docs.in_use("agistack.doc-plugin", &dir_1).await.unwrap());

    // UI lease pin admission to deleting SHA_1 MUST also be rejected.
    let lease_err = ui_leases
        .upsert(&PgUiLeaseRow {
            lease_id: format!("lease-del-{suffix}"),
            owner_tenant: "org-1".into(),
            owner_user: "user-1".into(),
            plugin_id: "agistack.root-ui".into(),
            payload_json: json!({
                "plugin_id": "agistack.root-ui",
                "expires_at_ms": 10_000,
                "pins": {
                    "agistack.doc-plugin": {
                        "artifact": dir_1,
                        "installation": "inst-1",
                        "revision": 1,
                        "parallel": true
                    }
                }
            }),
            expires_at_ms: 10_000,
        })
        .await;
    assert!(
        lease_err.is_err(),
        "UI lease upsert must reject pinning a deleting artifact"
    );

    // 2. Concurrent race loop: document binding admission vs stage_unreferenced_for_gc on fresh
    //    GC-eligible active artifacts must NEVER commit both a binding and a GC tombstone.
    for round in 0..8usize {
        let sha = format!("{round:064x}");
        let dir = format!("dir-race-{round}-{suffix}");
        let sid = format!("sess-race-{round}-{suffix}");
        seed_artifact(
            &reg,
            "agistack.doc-plugin",
            "1.0.0",
            &sha,
            &dir,
            true,
            Some(2_000),
        )
        .await;
        sqlx::query(
            "INSERT INTO session_headers (tenant_id, project_id, session_id, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, 1000, 1000)",
        )
        .bind("org-1")
        .bind(&proj)
        .bind(&sid)
        .execute(store.pool())
        .await
        .expect("insert race session header");

        let key = DocumentAddress {
            visibility: SessionVisibility::Tenant,
            plugin: "agistack.doc-plugin".into(),
            session_id: sid,
            tenant: Some("org-1".into()),
            purpose: DocumentPurpose::Legacy("plans".into()),
        };
        let initial = docs.read(key.clone()).await.expect("read race doc");

        let (bind_res, gc_res) = tokio::join!(
            docs.compare_exchange(
                key,
                DocumentMutation {
                    revision: initial.revision,
                    binding_revision: initial.binding_revision,
                    artifact: Some(dir.clone()),
                    retain: Some(true),
                    value: json!({"round": round}),
                },
            ),
            reg.stage_unreferenced_for_gc(StageGcOptions {
                now_ms: 3_000,
                staging_orphan_grace_ms: 1_000,
                limit: 10,
            }),
        );
        let staged_now = gc_res.expect("gc pass succeeds");
        let was_staged = staged_now.iter().any(|e| e.archive_sha256 == sha);
        let in_use = docs.in_use("agistack.doc-plugin", &dir).await.unwrap();
        let state = reg.get_artifact(&sha).await.unwrap().unwrap().gc_state;

        match bind_res {
            Ok(_) => {
                assert!(in_use, "round {round}: committed binding must be visible");
                assert!(
                    !was_staged && state == PluginArtifactGcState::Active,
                    "round {round}: bound artifact must remain Active (got {state:?})"
                );
            }
            Err(SessionDocumentError::Conflict) => {
                assert!(!in_use, "round {round}: rejected binding must not persist");
                assert!(
                    was_staged && state == PluginArtifactGcState::Deleting,
                    "round {round}: conflict only expected when GC tombstoned artifact"
                );
            }
            Err(other) => panic!("round {round}: unexpected compare_exchange error {other:?}"),
        }
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL PostgreSQL instance"]
async fn pg_live_0016_concurrent_opposite_order_batch_activations_never_deadlock() {
    let Some(store) = connect_live_store().await else {
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let proj = format!("proj_ord_{suffix}");
    let reg_a = store
        .plugin_registry(&proj, "profile-a", Some("env/test"))
        .unwrap();
    let reg_b = store
        .plugin_registry(&proj, "profile-b", Some("env/test"))
        .unwrap();

    let batch = [
        ("agistack.p1", SHA_1, format!("dir-1-{suffix}")),
        ("agistack.p2", SHA_2, format!("dir-2-{suffix}")),
        ("agistack.p3", SHA_3, format!("dir-3-{suffix}")),
        ("agistack.p4", SHA_4, format!("dir-4-{suffix}")),
    ];
    for (plugin_id, sha, dir) in &batch {
        seed_artifact(&reg_a, plugin_id, "1.0.0", sha, dir, false, None).await;
    }

    let make_mutation = |expected_rev: i64, reverse: bool, now_ms: i64| {
        let mut items: Vec<_> = batch.iter().collect();
        if reverse {
            items.reverse();
        }
        DesiredStateMutation {
            expected_desired_revision: expected_rev,
            now_ms,
            activate_artifacts: items.iter().map(|(_, sha, _)| ((*sha).into(), 1)).collect(),
            upsert_packages: items
                .iter()
                .map(|(plugin_id, sha, dir)| PluginDesiredPackageRecord {
                    plugin_id: (*plugin_id).into(),
                    installation_id: format!("inst-{plugin_id}-{expected_rev}"),
                    parallel_revision: expected_rev + 1,
                    current_archive_sha256: (*sha).into(),
                    current_dir_sha256: dir.clone(),
                    current_version: "1.0.0".into(),
                    previous_archive_sha256: None,
                    previous_dir_sha256: None,
                    previous_version: None,
                    source: "market".into(),
                    unavailable_optional_json: json!([]),
                    updated_at_ms: now_ms,
                })
                .collect(),
            ..Default::default()
        }
    };

    // Repeatedly commit overlapping 4-artifact batches in opposite orders across two profiles
    // sharing the same project_id; canonical project-wide artifact lock ordering must prevent
    // PostgreSQL 40P01 deadlocks on every round.
    for round in 0..20i64 {
        let m_a = make_mutation(round, false, 2_000 + round);
        let m_b = make_mutation(round, true, 2_000 + round);
        let (res_a, res_b) = tokio::join!(
            reg_a.commit_desired_mutation(&m_a),
            reg_b.commit_desired_mutation(&m_b),
        );
        let out_a = res_a.unwrap_or_else(|e| panic!("round {round} profile-a failed: {e}"));
        let out_b = res_b.unwrap_or_else(|e| panic!("round {round} profile-b failed: {e}"));
        assert!(
            matches!(out_a, CommitDesiredOutcome::Committed(_)),
            "round {round} profile-a unexpected outcome: {out_a:?}"
        );
        assert!(
            matches!(out_b, CommitDesiredOutcome::Committed(_)),
            "round {round} profile-b unexpected outcome: {out_b:?}"
        );
    }
}
