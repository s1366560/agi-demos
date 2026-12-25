//! Live PostgreSQL (`TEST_DATABASE_URL`) TDD regression tests for `client_ui_leases`
//! dependency pin protection in `stage_unreferenced_for_gc` (RFC 0001 Phase 1B).

use serde_json::json;

use super::*;
use crate::{PgStore, PgUiLeaseRow};

const SHA_DEP_V1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SHA_DEP_V0: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const SHA_ROOT_V1: &str = "3333333333333333333333333333333333333333333333333333333333333333";

async fn connect_live_store() -> Option<PgStore> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let store = PgStore::connect(&url, 8).await.expect("connect test pg");
    store.migrate().await.expect("run migrations 0001..0016");
    Some(store)
}

async fn seed_active_gc_eligible_artifact(
    reg: &PgPluginRegistryStore,
    plugin_id: &str,
    version: &str,
    archive_sha256: &str,
    dir_sha256: &str,
    gc_after_ms: i64,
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
    reg.activate_artifact(archive_sha256, record.storage_generation)
        .await
        .expect("activate artifact")
        .expect("active record");
    assert!(reg
        .mark_gc_after(archive_sha256, gc_after_ms)
        .await
        .unwrap());
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL PostgreSQL instance"]
async fn pg_live_0016_gc_respects_ui_lease_dependency_pins_and_expiry() {
    let Some(store) = connect_live_store().await else {
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let proj_a = format!("proj_ui_a_{suffix}");
    let proj_b = format!("proj_ui_b_{suffix}");
    let proj_c = format!("proj_ui_c_{suffix}");

    let reg_a = store
        .plugin_registry(&proj_a, "cloud", Some("env/test"))
        .unwrap();
    let reg_b = store
        .plugin_registry(&proj_b, "cloud", Some("env/test"))
        .unwrap();
    let reg_c = store
        .plugin_registry(&proj_c, "cloud", Some("env/test"))
        .unwrap();

    let dir_root_v1 = format!("dir-root-v1-{suffix}");
    let dir_dep_v1 = format!("dir-dep-v1-{suffix}");
    let dir_dep_v0 = format!("dir-dep-v0-{suffix}");

    // Seed GC-eligible active artifacts in proj_a:
    // - root plugin artifact pinned as the lease root
    // - dependency artifact v1 pinned inside payload_json.pins under the root lease
    // - older dependency artifact v0 NOT pinned by the live lease
    seed_active_gc_eligible_artifact(
        &reg_a,
        "agistack.root-ui",
        "1.0.0",
        SHA_ROOT_V1,
        &dir_root_v1,
        2_000,
    )
    .await;
    seed_active_gc_eligible_artifact(
        &reg_a,
        "agistack.dep",
        "1.1.0",
        SHA_DEP_V1,
        &dir_dep_v1,
        2_000,
    )
    .await;
    seed_active_gc_eligible_artifact(
        &reg_a,
        "agistack.dep",
        "1.0.0",
        SHA_DEP_V0,
        &dir_dep_v0,
        2_000,
    )
    .await;

    // Seed the identical dependency artifact in proj_b (no UI lease) to verify project isolation.
    seed_active_gc_eligible_artifact(
        &reg_b,
        "agistack.dep",
        "1.1.0",
        SHA_DEP_V1,
        &dir_dep_v1,
        2_000,
    )
    .await;

    // Seed a live UI lease in proj_a rooted at agistack.root-ui whose payload_json.pins holds
    // both agistack.root-ui and transitive dependency agistack.dep@dir_dep_v1 (matching
    // encode_pg_ui_lease_rows + pin_ui_graph).
    let lease_expires_ms = 5_000;
    let lease_payload = json!({
        "owner": {
            "account": "user-1",
            "session": "sess-1",
            "tenant_hash": "tenant-1"
        },
        "plugin_id": "agistack.root-ui",
        "scope": "page-1",
        "entry": "panel.js",
        "generation": "gen-1",
        "expires_at_ms": lease_expires_ms,
        "last_active_at_ms": 2_500,
        "pins": {
            "agistack.root-ui": {
                "artifact": dir_root_v1,
                "installation": "inst-root",
                "revision": 1,
                "parallel": true
            },
            "agistack.dep": {
                "artifact": dir_dep_v1,
                "installation": "inst-dep",
                "revision": 2,
                "parallel": true
            }
        }
    });
    store
        .ui_leases(&proj_a)
        .upsert(&PgUiLeaseRow {
            lease_id: format!("lease-root-{suffix}"),
            owner_tenant: "tenant-1".into(),
            owner_user: "user-1".into(),
            plugin_id: "agistack.root-ui".into(),
            payload_json: lease_payload,
            expires_at_ms: lease_expires_ms,
        })
        .await
        .expect("upsert live root ui lease");

    // 1. While the lease is live at now_ms = 3_000:
    //    - agistack.root-ui (SHA_ROOT_V1) MUST remain protected
    //    - dependency agistack.dep@dir_dep_v1 (SHA_DEP_V1) MUST remain protected
    //    - unpinned older agistack.dep@dir_dep_v0 (SHA_DEP_V0) IS eligible and staged
    let staged_live = reg_a
        .stage_unreferenced_for_gc(StageGcOptions {
            now_ms: 3_000,
            staging_orphan_grace_ms: 1_000,
            limit: 10,
        })
        .await
        .expect("stage while lease live");
    let staged_shas: Vec<&str> = staged_live
        .iter()
        .map(|entry| entry.archive_sha256.as_str())
        .collect();
    assert_eq!(
        staged_shas,
        vec![SHA_DEP_V0],
        "live UI lease must protect both root and dependency pins while allowing unpinned versions"
    );
    assert_eq!(
        reg_a
            .get_artifact(SHA_DEP_V1)
            .await
            .unwrap()
            .unwrap()
            .gc_state,
        PluginArtifactGcState::Active
    );
    assert_eq!(
        reg_a
            .get_artifact(SHA_ROOT_V1)
            .await
            .unwrap()
            .unwrap()
            .gc_state,
        PluginArtifactGcState::Active
    );

    // 2. proj_b has no live UI lease, so its identical SHA_DEP_V1 artifact is staged normally.
    let staged_b = reg_b
        .stage_unreferenced_for_gc(StageGcOptions {
            now_ms: 3_000,
            staging_orphan_grace_ms: 1_000,
            limit: 10,
        })
        .await
        .expect("stage proj_b");
    assert_eq!(staged_b.len(), 1);
    assert_eq!(staged_b[0].archive_sha256, SHA_DEP_V1);

    // 3. Once proj_a's UI lease expires (now_ms = 6_000 > 5_000), both pinned artifacts
    //    become eligible for normal GC staging.
    let staged_expired = reg_a
        .stage_unreferenced_for_gc(StageGcOptions {
            now_ms: 6_000,
            staging_orphan_grace_ms: 1_000,
            limit: 10,
        })
        .await
        .expect("stage after lease expiry");
    let mut expired_shas: Vec<String> = staged_expired
        .into_iter()
        .map(|entry| entry.archive_sha256)
        .collect();
    expired_shas.sort();
    let mut expected = vec![SHA_DEP_V1.to_string(), SHA_ROOT_V1.to_string()];
    expected.sort();
    assert_eq!(expired_shas, expected);

    // 4. Fail-closed invariant: a live lease with missing/malformed `pins` payload in proj_c
    //    must block GC until the lease expires (matching has_pin_synced fail-closed semantics).
    seed_active_gc_eligible_artifact(
        &reg_c,
        "agistack.dep",
        "1.1.0",
        SHA_DEP_V1,
        &dir_dep_v1,
        2_000,
    )
    .await;
    store
        .ui_leases(&proj_c)
        .upsert(&PgUiLeaseRow {
            lease_id: format!("lease-malformed-{suffix}"),
            owner_tenant: "tenant-1".into(),
            owner_user: "user-1".into(),
            plugin_id: "agistack.root-ui".into(),
            payload_json: json!({"plugin_id": "agistack.root-ui"}),
            expires_at_ms: 5_000,
        })
        .await
        .expect("upsert malformed lease");
    assert!(
        reg_c
            .stage_unreferenced_for_gc(StageGcOptions {
                now_ms: 3_000,
                staging_orphan_grace_ms: 1_000,
                limit: 10,
            })
            .await
            .unwrap()
            .is_empty(),
        "malformed live UI lease payload must fail closed and block GC staging"
    );
    let staged_c_after_expiry = reg_c
        .stage_unreferenced_for_gc(StageGcOptions {
            now_ms: 6_000,
            staging_orphan_grace_ms: 1_000,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(staged_c_after_expiry.len(), 1);
    assert_eq!(staged_c_after_expiry[0].archive_sha256, SHA_DEP_V1);
}
