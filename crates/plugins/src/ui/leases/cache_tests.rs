use super::*;
use crate::{agipkg, PluginInstallRequest, PluginTaskStatus};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;
use serde_json::json;
use std::fs;

const PANEL_ID: &str = "demo.cache.panel";

fn create_manager(root: &Path) -> Arc<PluginManager> {
    PluginManager::new(
        "cloud",
        root,
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    )
}

async fn setup_signed_manager(root: &Path) -> (Arc<PluginManager>, String) {
    let pm = create_manager(root);
    let key = root.join("publisher.key");
    agipkg::keygen(&key).unwrap();
    let public = fs::read_to_string(key.with_extension("pub")).unwrap();
    let entry = pm
        .add_trusted_publisher(public.trim(), Some("test-pub".into()))
        .unwrap();
    (pm, entry.key_id)
}

async fn install_panel_version(
    root: &Path,
    pm: &Arc<PluginManager>,
    version: &str,
) -> PluginTaskStatus {
    let stage = root.join(format!("stage-{version}"));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(stage.join("ui")).unwrap();
    fs::write(
        stage.join("ui/main.mjs"),
        format!("export const version = '{version}';\n"),
    )
    .unwrap();
    let spec = json!({
        "schema_version": "2.1",
        "id": PANEL_ID,
        "name": "Cache Panel",
        "version": version,
        "runtime": { "kind": "declarative", "parallel": true },
        "permissions": { "required": ["ui:client_module", "ui:slot:header.actions"], "optional":["ui:notify"] },
        "ui": {
            "isolation":"sandbox",
            "notifications":{"types":["notice"]},
            "slots": [{
                "slot": "header.actions",
                "id": "panel",
                "title": "Panel",
                "renderer": "client_module",
                "scope": "session_maybe",
                "entry": "ui/main.mjs",
                "export_name": "Panel",
                "match_key": "cache-test"
            }]
        },
        "assets": { "ui_dir": "ui" }
    });
    fs::write(stage.join("agistack-plugin.json"), spec.to_string()).unwrap();
    let pack = root.join(format!("panel-{version}.agipkg"));
    agipkg::pack(&stage, &pack).unwrap();
    agipkg::sign(&pack, &root.join("publisher.key")).unwrap();
    let job = pm
        .enqueue_install(PluginInstallRequest {
            spec: pack.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    pm.tasks().wait_for(&job.id, 15_000).await.unwrap().status
}

async fn acquire_panel_lease(
    pm: &PluginManager,
    owner: &UiLeaseOwner,
    scope: &str,
) -> Result<UiLeaseSnapshot, UiLeaseError> {
    let rev = pm.client_modules(PANEL_ID).unwrap().revision;
    let entry = format!("/api/v1/plugins/{PANEL_ID}/assets/ui/main.mjs?rev={rev}");
    pm.acquire_ui_lease(
        owner,
        &PrincipalContext::local_desktop(),
        UiLeaseRequest {
            plugin_id: PANEL_ID,
            scope,
            entry: &entry,
            expected_lease_id: None,
            session_id: None,
        },
    )
    .await
}

#[tokio::test]
async fn hot_path_lease_resolution_uses_memory_and_artifact_cache_without_disk_rehash() {
    let root = tempfile::tempdir().unwrap();
    let (pm, key_id) = setup_signed_manager(root.path()).await;
    assert_eq!(
        install_panel_version(root.path(), &pm, "1.0.0").await,
        PluginTaskStatus::Done
    );

    let owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "sess-1");
    let lease = acquire_panel_lease(&pm, &owner, "tab-1").await.unwrap();

    // Warm the cache with one resolution.
    assert!(pm
        .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
        .is_some());

    let disk_before = pm.ui_leases.disk_reads();
    let (hits_before, misses_before) = pm.artifact_cache.stats();
    for _ in 0..10 {
        let resolved = pm
            .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
            .expect("warm lease must stay active");
        assert_eq!(resolved.lease_id, lease.lease_id);
        assert_eq!(resolved.plugin_id, PANEL_ID);
    }
    let disk_after = pm.ui_leases.disk_reads();
    let (hits_after, misses_after) = pm.artifact_cache.stats();
    assert_eq!(
        disk_after - disk_before,
        0,
        "hot path must perform zero disk reads"
    );
    assert_eq!(
        misses_after - misses_before,
        0,
        "hot path must not miss artifact cache"
    );
    assert!(
        hits_after - hits_before >= 10,
        "expected >= 10 artifact cache hits, got {}",
        hits_after - hits_before
    );

    // Revoking the trusted publisher bumps trust_store_generation and invalidates immediately.
    let gen_before = pm.artifact_cache.generation();
    assert!(pm.remove_trusted_publisher(&key_id).unwrap());
    assert!(pm.artifact_cache.generation() > gen_before);
    assert!(
        pm.resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
            .is_none(),
        "removed publisher key must fail-close hot-path lease resolution"
    );
}

#[tokio::test]
async fn artifact_cache_invalidates_on_upgrade_rollback_and_uninstall() {
    let root = tempfile::tempdir().unwrap();
    let (pm, _key_id) = setup_signed_manager(root.path()).await;
    assert_eq!(
        install_panel_version(root.path(), &pm, "1.0.0").await,
        PluginTaskStatus::Done
    );
    let owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "sess-1");
    let lease_v1 = acquire_panel_lease(&pm, &owner, "tab-1").await.unwrap();
    assert!(pm
        .resolve_active_ui_lease(
            &owner,
            &lease_v1.lease_id,
            PANEL_ID,
            &lease_v1.generation,
            None
        )
        .is_some());
    assert!(pm.artifact_cache.contains_plugin(PANEL_ID));

    // Upgrade to 2.0.0 invalidates cache and serves v2 cleanly.
    assert_eq!(
        install_panel_version(root.path(), &pm, "2.0.0").await,
        PluginTaskStatus::Done
    );
    let lease_v2 = acquire_panel_lease(&pm, &owner, "tab-2").await.unwrap();
    assert!(pm
        .resolve_active_ui_lease(
            &owner,
            &lease_v2.lease_id,
            PANEL_ID,
            &lease_v2.generation,
            None
        )
        .is_some());
    let rev_v2 = pm.parallel_release(PANEL_ID).await.unwrap().revision;

    // Rollback to 1.0.0 invalidates cache and reactivates 1.0.0.
    let rb = pm.enqueue_rollback(PANEL_ID, rev_v2).unwrap();
    let rb_done = pm.tasks().wait_for(&rb.id, 15_000).await.unwrap();
    assert_eq!(rb_done.status, PluginTaskStatus::Done, "{rb_done:?}");
    assert_eq!(
        pm.kernel.active_manifest(PANEL_ID).unwrap().version,
        "1.0.0"
    );

    // Uninstall clears cached entries for the uninstalled plugin.
    let un = pm.enqueue_uninstall(PANEL_ID).unwrap();
    let un_done = pm.tasks().wait_for(&un.id, 15_000).await.unwrap();
    assert_eq!(un_done.status, PluginTaskStatus::Done, "{un_done:?}");
    assert!(!pm.artifact_cache.contains_plugin(PANEL_ID));
}

#[tokio::test]
async fn per_tenant_lease_quota_enforces_256_without_leaking_plaintext_tenant_id() {
    let root = tempfile::tempdir().unwrap();
    let (pm, _key_id) = setup_signed_manager(root.path()).await;
    assert_eq!(
        install_panel_version(root.path(), &pm, "1.0.0").await,
        PluginTaskStatus::Done
    );

    // Fill Tenant A to exactly MAX_LEASES_PER_TENANT (256 = 4 users x 64 leases each).
    let tenant_a = "tenant-alpha-secret-id";
    let tenant_b = "tenant-beta-secret-id";
    for user_idx in 0..4usize {
        let owner = UiLeaseOwner::from_parts(
            "proj",
            tenant_a,
            &format!("user-{user_idx}"),
            "member",
            "jwt",
            &format!("sess-{user_idx}"),
        );
        for slot in 0..MAX_PER_OWNER {
            acquire_panel_lease(&pm, &owner, &format!("scope-{user_idx}-{slot}"))
                .await
                .unwrap();
        }
    }

    // 5th user in Tenant A hits the 256 per-tenant quota with Capacity (HTTP 429).
    let owner_a5 = UiLeaseOwner::from_parts("proj", tenant_a, "user-4", "member", "jwt", "sess-4");
    let err = acquire_panel_lease(&pm, &owner_a5, "scope-overflow")
        .await
        .err()
        .expect("257th lease in tenant A must fail with Capacity");
    assert!(matches!(err, UiLeaseError::Capacity));

    // Tenant B is unaffected and can still acquire a lease.
    let owner_b = UiLeaseOwner::from_parts("proj", tenant_b, "user-b0", "member", "jwt", "sess-b");
    let b_lease = acquire_panel_lease(&pm, &owner_b, "scope-b0")
        .await
        .expect("tenant B must not be blocked by tenant A quota");

    // Persisted ui-leases.json must never contain plaintext tenant IDs.
    let disk_text = fs::read_to_string(&pm.ui_leases.path).unwrap();
    assert!(!disk_text.contains(tenant_a));
    assert!(!disk_text.contains(tenant_b));

    // Legacy owner JSON without tenant_hash deserializes cleanly and matches new UiLeaseOwner.
    let legacy: UiLeaseOwner = serde_json::from_value(json!({
        "account": owner_b.account,
        "session": owner_b.session
    }))
    .unwrap();
    assert!(legacy.tenant_hash.is_empty());
    assert_eq!(legacy, owner_b);
    assert_eq!(owner_b, legacy);
    assert!(pm
        .resolve_active_ui_lease(
            &legacy,
            &b_lease.lease_id,
            PANEL_ID,
            &b_lease.generation,
            None
        )
        .is_some());
}

#[tokio::test]
async fn reclaim_ui_leases_clears_expired_and_idle_leases_and_unblocks_parallel_upgrade() {
    let root = tempfile::tempdir().unwrap();
    let (pm, _key_id) = setup_signed_manager(root.path()).await;
    assert_eq!(
        install_panel_version(root.path(), &pm, "1.0.0").await,
        PluginTaskStatus::Done
    );

    let owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "sess-reclaim");
    let lease_v1 = acquire_panel_lease(&pm, &owner, "tab-old").await.unwrap();

    // Upgrade to 2.0.0 moves 1.0.0 to previous; active lease on 1.0.0 blocks 3.0.0.
    assert_eq!(
        install_panel_version(root.path(), &pm, "2.0.0").await,
        PluginTaskStatus::Done
    );
    assert_eq!(
        install_panel_version(root.path(), &pm, "3.0.0").await,
        PluginTaskStatus::Failed
    );

    // Also inject an already-expired lease to verify reclaimed_expired counting.
    {
        let _guard = pm.lock_lease_profile().await.unwrap();
        let mut rows = pm.ui_leases.read_raw_synced().unwrap();
        let mut expired = rows.get(&lease_v1.lease_id).unwrap().clone();
        expired.expires_at_ms = 1;
        rows.insert("expired-test-key".into(), expired);
        pm.ui_leases.save(&rows).unwrap();
    }

    // Reclaim expired + idle (idle_ms = 0) for PANEL_ID.
    let report = pm.reclaim_ui_leases(Some(PANEL_ID), Some(0)).await.unwrap();
    assert_eq!(report.reclaimed_expired, 1);
    assert_eq!(report.reclaimed_idle, 1);
    assert_eq!(report.remaining, 0);

    // Now 3.0.0 upgrade succeeds cleanly.
    assert_eq!(
        install_panel_version(root.path(), &pm, "3.0.0").await,
        PluginTaskStatus::Done
    );
}

#[tokio::test]
async fn single_pass_session_route_resolution_validates_lease_and_non_parallel_dep_cache() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path();
    let (pm, _key_id) = setup_signed_manager(root_path).await;

    // 1. Install a signed non-parallel UI library dependency.
    let lib_id = "demo.cache.lib";
    let lib_stage = root_path.join("stage-lib");
    fs::create_dir_all(lib_stage.join("ui")).unwrap();
    fs::write(lib_stage.join("ui/lib.mjs"), "export const lib = 1;\n").unwrap();
    let lib_spec = json!({
        "schema_version": "2.1",
        "id": lib_id,
        "name": "Cache Lib",
        "version": "1.0.0",
        "runtime": { "kind": "declarative", "parallel": false },
        "permissions": { "required": ["ui:client_module", "ui:slot:header.actions"] },
        "ui": {
            "slots": [{
                "slot": "header.actions",
                "id": "lib",
                "title": "Lib",
                "renderer": "client_module",
                "scope": "session_maybe",
                "entry": "ui/lib.mjs",
                "export_name": "Lib",
                "match_key": "lib-test"
            }]
        },
        "assets": { "ui_dir": "ui" }
    });
    fs::write(lib_stage.join("agistack-plugin.json"), lib_spec.to_string()).unwrap();
    let lib_pack = root_path.join("lib.agipkg");
    agipkg::pack(&lib_stage, &lib_pack).unwrap();
    agipkg::sign(&lib_pack, &root_path.join("publisher.key")).unwrap();
    let lib_job = pm
        .enqueue_install(PluginInstallRequest {
            spec: lib_pack.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    assert_eq!(
        pm.tasks()
            .wait_for(&lib_job.id, 15_000)
            .await
            .unwrap()
            .status,
        PluginTaskStatus::Done
    );

    // 2. Install a signed parallel panel importing the non-parallel dependency.
    let stage = root_path.join("stage-panel-with-dep");
    fs::create_dir_all(stage.join("ui")).unwrap();
    fs::write(stage.join("ui/main.mjs"), "export const v = 'dep';\n").unwrap();
    let spec = json!({
        "schema_version": "2.1",
        "id": PANEL_ID,
        "name": "Cache Panel",
        "version": "1.0.0",
        "runtime": { "kind": "declarative", "parallel": true },
        "permissions": { "required": ["ui:client_module", "ui:slot:header.actions"] },
        "ui": {
            "external_imports": [lib_id],
            "slots": [{
                "slot": "header.actions",
                "id": "panel",
                "title": "Panel",
                "renderer": "client_module",
                "scope": "session_maybe",
                "entry": "ui/main.mjs",
                "export_name": "Panel",
                "match_key": "dep-test"
            }]
        },
        "assets": { "ui_dir": "ui" }
    });
    fs::write(stage.join("agistack-plugin.json"), spec.to_string()).unwrap();
    let pack = root_path.join("panel-dep.agipkg");
    agipkg::pack(&stage, &pack).unwrap();
    agipkg::sign(&pack, &root_path.join("publisher.key")).unwrap();
    let job = pm
        .enqueue_install(PluginInstallRequest {
            spec: pack.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    assert_eq!(
        pm.tasks().wait_for(&job.id, 15_000).await.unwrap().status,
        PluginTaskStatus::Done
    );

    let owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "sess-dep");
    let lease = acquire_panel_lease(&pm, &owner, "tab-dep").await.unwrap();

    // Warm both parallel panel and non-parallel dependency entries in ArtifactCache.
    assert!(pm
        .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
        .is_some());
    let disk_before = pm.ui_leases.disk_reads();
    let (hits_before, misses_before) = pm.artifact_cache.stats();
    for _ in 0..5 {
        assert!(pm
            .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
            .is_some());
    }
    let (hits_after, misses_after) = pm.artifact_cache.stats();
    assert_eq!(pm.ui_leases.disk_reads() - disk_before, 0);
    assert_eq!(
        misses_after - misses_before,
        0,
        "both parallel and non-parallel pinned packages must hit ArtifactCache"
    );
    assert!(
        hits_after - hits_before >= 10,
        "expected >= 10 cache hits across 2 pinned packages x 5 calls"
    );

    // Reject wrong owner and wrong generation.
    let other_owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "other-sess");
    assert!(pm
        .resolve_active_ui_lease(
            &other_owner,
            &lease.lease_id,
            PANEL_ID,
            &lease.generation,
            None
        )
        .is_none());
    assert!(pm
        .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, "wrong-gen", None)
        .is_none());

    // Bind a DocumentScope on a cloned lease row to verify zero-disk-I/O session target validation.
    let scoped_key = "scoped-session-lease";
    let scoped_gen = {
        let _guard = pm.lock_lease_profile().await.unwrap();
        let mut rows = pm.ui_leases.read_raw_synced().unwrap();
        let mut scoped = rows.get(&lease.lease_id).unwrap().clone();
        scoped.session = Some(session::DocumentScope {
            id: "sess-42".into(),
            incarnation: "inc-7".into(),
        });
        let g = pm.ui_leases.generation(&scoped);
        rows.insert(scoped_key.into(), scoped);
        pm.ui_leases.save(&rows).unwrap();
        g
    };
    let disk_before_sess = pm.ui_leases.disk_reads();
    let matched = pm
        .session_route_target(&owner, scoped_key, PANEL_ID, "sess-42", &scoped_gen)
        .expect("matching session_id must return SessionInvocation");
    assert_eq!(matched.session_id, "sess-42");
    assert_eq!(matched.incarnation, "inc-7");
    assert!(
        pm.session_route_target(&owner, scoped_key, PANEL_ID, "sess-other", &scoped_gen)
            .is_none(),
        "mismatched session_id must be rejected"
    );
    assert_eq!(
        pm.ui_leases.disk_reads() - disk_before_sess,
        0,
        "session_route_target must perform zero disk reads"
    );
}

#[tokio::test]
async fn has_ui_references_fails_closed_on_runtime_corruption_and_preserves_artifact() {
    let root = tempfile::tempdir().unwrap();
    let (pm, _key_id) = setup_signed_manager(root.path()).await;
    assert_eq!(
        install_panel_version(root.path(), &pm, "1.0.0").await,
        PluginTaskStatus::Done
    );
    let v1_digest = pm.parallel_release(PANEL_ID).await.unwrap().artifact;
    let v1_dir = pm.profile_dir.join("artifacts").join(&v1_digest);
    assert!(v1_dir.exists());

    // Upgrade to 2.0.0 so 1.0.0 moves to the previous slot with no active leases in memory.
    assert_eq!(
        install_panel_version(root.path(), &pm, "2.0.0").await,
        PluginTaskStatus::Done
    );
    assert!(!pm.has_ui_references(PANEL_ID, &v1_digest));

    // Corrupt ui-leases.json at runtime AFTER startup while in-memory table still looks clean.
    fs::write(&pm.ui_leases.path, b"{not-valid-json").unwrap();

    // has_ui_references must sync with FileStamp, fail closed (true), block 3.0.0 eviction,
    // and preserve artifacts/<v1_digest> on disk.
    assert!(pm.has_ui_references(PANEL_ID, &v1_digest));
    assert_eq!(
        install_panel_version(root.path(), &pm, "3.0.0").await,
        PluginTaskStatus::Failed
    );
    assert!(
        v1_dir.exists(),
        "corrupt ui-leases.json must never permit deleting artifacts/<v1_digest>"
    );
}

#[tokio::test]
async fn sibling_manager_observes_active_lease_and_refuses_to_evict_v1_artifact() {
    let root = tempfile::tempdir().unwrap();
    let (pm_a, _key_id) = setup_signed_manager(root.path()).await;
    assert_eq!(
        install_panel_version(root.path(), &pm_a, "1.0.0").await,
        PluginTaskStatus::Done
    );
    let v1_digest = pm_a.parallel_release(PANEL_ID).await.unwrap().artifact;
    let v1_dir = pm_a.profile_dir.join("artifacts").join(&v1_digest);
    assert!(v1_dir.exists());

    // Boot sibling Manager B BEFORE Manager A acquires a UI lease (so B's cache starts empty).
    let pm_b = create_manager(root.path());
    pm_b.bootstrap_all(&[]).await;
    assert!(!pm_b.has_ui_references(PANEL_ID, &v1_digest));

    // Manager A acquires an active lease pinning v1 (writes ui-leases.json only).
    let owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "sess-sibling");
    let _lease_v1 = acquire_panel_lease(&pm_a, &owner, "tab-sibling")
        .await
        .unwrap();

    // Manager B upgrades v1 -> v2 (valid), then tries v2 -> v3 which would evict v1.
    assert_eq!(
        install_panel_version(root.path(), &pm_b, "2.0.0").await,
        PluginTaskStatus::Done
    );
    assert!(pm_b.has_ui_references(PANEL_ID, &v1_digest));
    assert_eq!(
        install_panel_version(root.path(), &pm_b, "3.0.0").await,
        PluginTaskStatus::Failed
    );
    assert!(
        v1_dir.exists(),
        "sibling manager must not evict or delete v1 artifact pinned by Manager A"
    );
}

#[tokio::test]
async fn bootstrap_invalidates_warm_artifact_cache_and_purges_invalid_packages() {
    // Sub-case A: wiping trusted_publishers.json on disk after warming ArtifactCache.
    {
        let root = tempfile::tempdir().unwrap();
        let (pm, _key_id) = setup_signed_manager(root.path()).await;
        assert_eq!(
            install_panel_version(root.path(), &pm, "1.0.0").await,
            PluginTaskStatus::Done
        );
        let owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "sess-boot-a");
        let lease = acquire_panel_lease(&pm, &owner, "tab-a").await.unwrap();
        assert!(pm
            .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
            .is_some());
        assert!(pm.artifact_cache.contains_plugin(PANEL_ID));
        assert!(pm.disk_package_for(PANEL_ID).is_some());

        // Wipe trusted_publishers.json directly on disk without bumping cache beforehand.
        fs::write(pm.profile_dir.join("trusted_publishers.json"), b"[]").unwrap();
        pm.clear_logs().unwrap();

        pm.bootstrap_all(&[]).await;

        let logs = pm.query_logs(&crate::PluginLogQuery::default());
        assert!(
            logs.iter().any(|entry| {
                entry.plugin_id.as_deref() == Some(PANEL_ID)
                    && entry.message == "Skipped invalid default artifact"
            }),
            "expected 'Skipped invalid default artifact' log after trust-store wipe, got: {logs:?}"
        );
        assert!(
            pm.disk_package_for(PANEL_ID).is_none(),
            "bootstrap must purge invalid package from self.packages"
        );
        assert!(pm
            .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
            .is_none());
    }

    // Sub-case B: tampering an artifact file on disk after warming ArtifactCache.
    {
        let root = tempfile::tempdir().unwrap();
        let (pm, _key_id) = setup_signed_manager(root.path()).await;
        assert_eq!(
            install_panel_version(root.path(), &pm, "1.0.0").await,
            PluginTaskStatus::Done
        );
        let digest = pm.parallel_release(PANEL_ID).await.unwrap().artifact;
        let owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "sess-boot-b");
        let lease = acquire_panel_lease(&pm, &owner, "tab-b").await.unwrap();
        assert!(pm
            .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
            .is_some());
        assert!(pm.artifact_cache.contains_plugin(PANEL_ID));
        assert!(pm.disk_package_for(PANEL_ID).is_some());

        // Tamper the artifact JS asset on disk while cache is warm.
        fs::write(
            pm.profile_dir
                .join("artifacts")
                .join(&digest)
                .join("ui/main.mjs"),
            b"export const version = 'tampered';\n",
        )
        .unwrap();
        pm.clear_logs().unwrap();

        pm.bootstrap_all(&[]).await;

        let logs = pm.query_logs(&crate::PluginLogQuery::default());
        assert!(
            logs.iter().any(|entry| {
                entry.plugin_id.as_deref() == Some(PANEL_ID)
                    && entry.message == "Skipped invalid default artifact"
            }),
            "expected 'Skipped invalid default artifact' log after artifact tamper, got: {logs:?}"
        );
        assert!(
            pm.disk_package_for(PANEL_ID).is_none(),
            "bootstrap must purge tampered package from self.packages"
        );
        assert!(pm
            .resolve_active_ui_lease(&owner, &lease.lease_id, PANEL_ID, &lease.generation, None)
            .is_none());
    }
}

#[tokio::test]
async fn notification_changes_update_live_leases_without_interrupting_executions() {
    use agistack_runtime::EffectStack;
    let root = tempfile::tempdir().unwrap();
    let (pm, _) = setup_signed_manager(root.path()).await;
    assert_eq!(
        install_panel_version(root.path(), &pm, "1.0.0").await,
        PluginTaskStatus::Done
    );
    let principal = PrincipalContext::local_desktop();
    let owner = UiLeaseOwner::new("project", &principal, "login");
    let lease = acquire_panel_lease(&pm, &owner, "first").await.unwrap();
    let execution = pm.kernel.events().enter_execution(PANEL_ID).unwrap();
    let effects = EffectStack::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    pm.kernel.events().subscribe(
        "host.sse",
        "host.*",
        "default",
        Arc::new(move |event| {
            tx.send(event).unwrap();
            Box::pin(async {})
        }),
        &effects,
    );
    let initial = pm.patch_revision().unwrap();
    let required = pm.manifest_for(PANEL_ID).unwrap().permissions.required;
    for (i, enabled) in [true, false].into_iter().enumerate() {
        let mut grants = required.clone();
        if enabled {
            grants.push("ui:notify".into());
        }
        let revision = initial + i as u64;
        let result = pm
            .update_plugin_permissions_at_revision(PANEL_ID, grants, Some(revision))
            .await
            .unwrap();
        assert!(!result.reloaded);
        assert_eq!(pm.patch_revision().unwrap(), revision + 1);
        assert_eq!(pm.notifications_granted(PANEL_ID), enabled);
        assert!(execution.authorized());
        assert!(!execution.checkpoint().await.unwrap());
        let snapshot = pm
            .ui_lease(&owner, &lease.lease_id, Some(&principal))
            .await
            .unwrap();
        assert_eq!(snapshot.assembly.notification_policies[PANEL_ID].0, enabled);
        assert_eq!(snapshot.generation, lease.generation);
        let event = rx.try_recv().unwrap();
        assert_eq!(event.topic, "host.ui.changed");
        assert_eq!(event.source_plugin, "host");
        assert_eq!(event.payload, json!({}));
        assert!(rx.try_recv().is_err());
    }
    assert!(pm
        .update_plugin_permissions_at_revision(PANEL_ID, vec![], Some(initial))
        .await
        .is_err());
    assert!(execution.authorized());
    assert!(rx.try_recv().is_err());
    effects.dispose().await;
    // A simultaneous backend change must still invalidate the old execution.
    pm.update_plugin_permissions(PANEL_ID, vec!["ui:notify".into()])
        .await
        .unwrap();
    assert!(!execution.authorized());
    assert!(pm
        .ui_lease(&owner, &lease.lease_id, Some(&principal))
        .await
        .is_err());
}

#[tokio::test]
async fn notification_policy_is_bound_to_a_current_release_even_across_rollback() {
    let root = tempfile::tempdir().unwrap();
    let (pm, _) = setup_signed_manager(root.path()).await;
    let owner = UiLeaseOwner::new("project", &PrincipalContext::local_desktop(), "login");
    assert_eq!(
        install_panel_version(root.path(), &pm, "1.0.0").await,
        PluginTaskStatus::Done
    );
    let mut grants = pm.kernel.permissions().plugin_grants(PANEL_ID);
    grants.push("ui:notify".into());
    pm.update_plugin_permissions(PANEL_ID, grants)
        .await
        .unwrap();
    let old = acquire_panel_lease(&pm, &owner, "first").await.unwrap();
    assert!(old.modules[0].1.sandbox);
    assert!(old.assembly.notification_policies[PANEL_ID].0);
    assert_eq!(
        install_panel_version(root.path(), &pm, "2.0.0").await,
        PluginTaskStatus::Done
    );
    let current = acquire_panel_lease(&pm, &owner, "second").await.unwrap();
    assert!(current.assembly.notification_policies[PANEL_ID].0);
    let former = pm
        .ui_lease(
            &owner,
            &old.lease_id,
            Some(&PrincipalContext::local_desktop()),
        )
        .await
        .unwrap();
    assert!(former.assembly.notification_policies.is_empty());
    let (_, revision) = pm.parallel_entry(PANEL_ID).unwrap();
    let rollback = pm.enqueue_rollback(PANEL_ID, revision).unwrap();
    let done = pm.tasks().wait_for(&rollback.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let former = pm
        .ui_lease(
            &owner,
            &old.lease_id,
            Some(&PrincipalContext::local_desktop()),
        )
        .await
        .unwrap();
    assert!(former.assembly.notification_policies.is_empty());
    let fresh = acquire_panel_lease(&pm, &owner, "third").await.unwrap();
    assert!(fresh.assembly.notification_policies[PANEL_ID].0);
}
