//! Multi-replica PostgreSQL integration tests for migration 0013 and shared stores:
//! - Concurrent admin bootstrap serialization (`pg_advisory_xact_lock`)
//! - Cross-pool identity, memberships, API keys, and atomic device token rotation
//! - Encrypted secret CRUD and wildcard-safe prefix listing/purging
//! - `PgGraphStore` parity across entities, edges, traversal, search, stats, export, and cleanup
//! - Cross-pool browser `client_asset_tickets` and `client_ui_leases` lifecycle
//!
//! Run against a live PostgreSQL instance with:
//! `TEST_DATABASE_URL=postgres://... cargo test -p agistack-storage-pg --test multi_replica_state -- --ignored --test-threads=1`

use agistack_core::model::{GraphEntity, GraphStatsScope, Relationship};
use agistack_core::ports::GraphStore;
use agistack_storage_pg::{
    PgAssetTicketRow, PgNewApiKey, PgNewDeviceToken, PgStore, PgUiLeaseRow, MIGRATION_0013_SQL,
    TOKEN_KIND_API_KEY, TOKEN_KIND_DEVICE,
};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::Executor;
use uuid::Uuid;

async fn setup_dual_replica_stores() -> Option<(PgStore, PgStore, String)> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let schema = format!("agistack_m13_{}", Uuid::new_v4().simple());
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect admin pg");
    sqlx::query(&format!("CREATE SCHEMA \"{schema}\""))
        .execute(&admin)
        .await
        .expect("create isolated schema");
    drop(admin);

    let connect_replica = |schema_name: String, url_owned: String| async move {
        let pool = PgPoolOptions::new()
            .max_connections(12)
            .after_connect(move |conn, _meta| {
                let s = schema_name.clone();
                Box::pin(async move {
                    conn.execute(format!("SET search_path TO \"{s}\"").as_str())
                        .await?;
                    Ok(())
                })
            })
            .connect(&url_owned)
            .await
            .expect("connect replica pool");
        PgStore::from_pool(pool)
    };

    let replica_a = connect_replica(schema.clone(), url.clone()).await;
    assert!(
        replica_a.verify_migrations_present().await.is_err(),
        "empty schema must fail verify_migrations_present before migrate()"
    );
    replica_a.migrate().await.expect("run migrations");
    replica_a
        .pool()
        .execute(MIGRATION_0013_SQL)
        .await
        .expect("migration 0013 must be idempotent when re-executed");
    let replica_b = connect_replica(schema.clone(), url).await;
    Some((replica_a, replica_b, schema))
}

async fn teardown_schema(store: &PgStore, schema: &str) {
    let _ = sqlx::query(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .execute(store.pool())
        .await;
}

fn make_entity(
    uuid: &str,
    name: &str,
    entity_type: &str,
    summary: &str,
    project_id: &str,
    created_at_ms: i64,
) -> GraphEntity {
    GraphEntity {
        uuid: uuid.into(),
        name: name.into(),
        entity_type: entity_type.into(),
        summary: summary.into(),
        project_id: project_id.into(),
        tenant_id: None,
        created_at_ms,
        name_embedding: None,
    }
}

fn make_rel(uuid: &str, src: &str, dst: &str, project_id: &str) -> Relationship {
    Relationship {
        uuid: uuid.into(),
        source_uuid: src.into(),
        target_uuid: dst.into(),
        relation_type: "MENTIONS".into(),
        fact: format!("{src} mentions {dst}"),
        score: 0.9,
        project_id: project_id.into(),
        created_at_ms: 1_000,
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn concurrent_bootstrap_admin_is_atomic_across_replicas() {
    let Some((replica_a, replica_b, schema)) = setup_dual_replica_stores().await else {
        return;
    };

    replica_a.check_health().await.expect("pg health check");
    replica_b
        .verify_migrations_present()
        .await
        .expect("pg migrations present");

    let mut handles = Vec::new();
    for idx in 0..8 {
        let store = if idx % 2 == 0 {
            replica_a.clone()
        } else {
            replica_b.clone()
        };
        handles.push(tokio::spawn(async move {
            store
                .identity_store()
                .bootstrap_admin_if_empty(
                    &format!("usr-admin-{idx}"),
                    "Admin@AgiStack.AI",
                    "$2b$12$fakehashforconcurrentbootstraptest",
                    "Platform Admin",
                    "Default",
                    "superadmin",
                )
                .await
        }));
    }

    let mut created_count = 0usize;
    let mut skipped_count = 0usize;
    for handle in handles {
        let outcome = handle
            .await
            .expect("bootstrap task did not panic")
            .expect("bootstrap task must not error under concurrency");
        if outcome {
            created_count += 1;
        } else {
            skipped_count += 1;
        }
    }

    assert_eq!(created_count, 1, "exactly one replica must create admin");
    assert_eq!(
        skipped_count, 7,
        "other seven replicas must observe existing admin"
    );

    let users = replica_b.identity_store().list_users().await.unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].email, "admin@agistack.ai");
    assert!(replica_b
        .identity_store()
        .user_has_superadmin_role(&users[0].id)
        .await
        .unwrap());

    teardown_schema(&replica_a, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn identity_keys_and_device_tokens_work_across_pools() {
    let Some((replica_a, replica_b, schema)) = setup_dual_replica_stores().await else {
        return;
    };

    let id_a = replica_a.identity_store();
    let id_b = replica_b.identity_store();

    let tenant = id_a.ensure_tenant(" Acme ", "Acme Corp").await.unwrap();
    assert_eq!(tenant.id, "acme");
    assert_eq!(tenant.name, "Acme Corp");
    let tenant_again = id_b.ensure_tenant("ACME", "Ignored Rename").await.unwrap();
    assert_eq!(tenant_again.name, "Acme Corp");
    assert!(id_b
        .list_tenants()
        .await
        .unwrap()
        .iter()
        .any(|t| t.id == "acme"));

    let (alice, membership) = id_a
        .create_user_with_membership(
            "usr-alice",
            " Alice@Acme.IO ",
            "pw-hash-alice",
            "Alice",
            "ACME",
            "admin",
        )
        .await
        .unwrap();
    assert_eq!(alice.email, "alice@acme.io");
    assert_eq!(membership.tenant_id, "acme");
    assert_eq!(membership.email, "alice@acme.io");
    assert_eq!(membership.role, "admin");

    assert_eq!(
        id_b.get_membership_role("acme", "usr-alice").await.unwrap(),
        Some("admin".into())
    );
    assert!(!id_b.user_has_superadmin_role("usr-alice").await.unwrap());
    assert_eq!(id_b.list_users_for_tenant("acme").await.unwrap().len(), 1);
    let memberships = id_b.list_memberships("acme").await.unwrap();
    assert_eq!(memberships.len(), 1);
    assert_eq!(memberships[0].email, "alice@acme.io");

    // Mint tenant API key on pool A, verify & list on pool B.
    let api_key = id_a
        .mint_api_key(PgNewApiKey {
            id: "key-1",
            tenant_id: "acme",
            user_id: "usr-alice",
            label: "CI Runner",
            key_prefix: "as_sk_11112222",
            key_hash: "hash-api-key-1",
            role: "admin",
            scopes: &["sessions:read".into()],
            expires_at_ms: None,
        })
        .await
        .unwrap();
    assert_eq!(api_key.token_kind, TOKEN_KIND_API_KEY);
    assert_eq!(api_key.role, "admin");

    let verified_key = id_b
        .verify_key_by_hash("hash-api-key-1", TOKEN_KIND_API_KEY)
        .await
        .unwrap()
        .expect("API key verifies on replica B");
    assert_eq!(verified_key.id, "key-1");
    assert!(id_b
        .verify_key_by_hash("hash-api-key-1", TOKEN_KIND_DEVICE)
        .await
        .unwrap()
        .is_none());

    // Mint device token 1 on pool A, then rotate with device token 2 on pool B.
    let dev1 = id_a
        .mint_device_token(PgNewDeviceToken {
            id: "devk-1",
            tenant_id: "acme",
            user_id: "usr-alice",
            device_id: "macbook-pro.local",
            label: "MacBook Pro",
            key_prefix: "as_dev_aaaa1111",
            key_hash: "hash-dev-1",
            role: "member",
            expires_at_ms: None,
        })
        .await
        .unwrap();
    assert_eq!(dev1.token_kind, TOKEN_KIND_DEVICE);
    assert_eq!(dev1.device_id.as_deref(), Some("macbook-pro.local"));

    assert!(id_b
        .verify_key_by_hash("hash-dev-1", TOKEN_KIND_DEVICE)
        .await
        .unwrap()
        .is_some());

    let dev2 = id_b
        .mint_device_token(PgNewDeviceToken {
            id: "devk-2",
            tenant_id: "acme",
            user_id: "usr-alice",
            device_id: "macbook-pro.local",
            label: "MacBook Pro Rotated",
            key_prefix: "as_dev_bbbb2222",
            key_hash: "hash-dev-2",
            role: "member",
            expires_at_ms: None,
        })
        .await
        .unwrap();
    assert_eq!(dev2.id, "devk-2");

    // Prior device token is revoked atomically; new token verifies; API key untouched.
    assert!(id_a
        .verify_key_by_hash("hash-dev-1", TOKEN_KIND_DEVICE)
        .await
        .unwrap()
        .is_none());
    assert!(id_a
        .verify_key_by_hash("hash-dev-2", TOKEN_KIND_DEVICE)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        id_a.list_keys_by_kind("acme", Some("usr-alice"), TOKEN_KIND_DEVICE)
            .await
            .unwrap()
            .len(),
        1
    );

    // Caller-scoped revocation rejects wrong owner and revokes for right owner.
    assert!(!id_b
        .revoke_key_by_kind("acme", "key-1", Some("usr-other"), TOKEN_KIND_API_KEY)
        .await
        .unwrap());
    assert!(id_b
        .revoke_key_by_kind("acme", "key-1", Some("usr-alice"), TOKEN_KIND_API_KEY)
        .await
        .unwrap());
    assert!(id_a
        .verify_key_by_hash("hash-api-key-1", TOKEN_KIND_API_KEY)
        .await
        .unwrap()
        .is_none());

    // Revoke all active device tokens for device.
    let revoked_devices = id_a
        .revoke_device_tokens("acme", "usr-alice", "macbook-pro.local")
        .await
        .unwrap();
    assert_eq!(revoked_devices, 1);
    assert!(id_b
        .verify_key_by_hash("hash-dev-2", TOKEN_KIND_DEVICE)
        .await
        .unwrap()
        .is_none());

    teardown_schema(&replica_a, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn secret_store_crud_and_prefix_purge() {
    let Some((replica_a, replica_b, schema)) = setup_dual_replica_stores().await else {
        return;
    };

    let sec_a = replica_a.secret_store();
    let sec_b = replica_b.secret_store();

    sec_a
        .put("tenant:acme:plugin:demo:api_key", "enc-v1")
        .await
        .unwrap();
    sec_a
        .put("tenant:acme:plugin:demo_2:api_key", "enc-other")
        .await
        .unwrap();
    sec_a
        .put("tenant:acme:plugin:100%:token", "enc-pct")
        .await
        .unwrap();
    assert_eq!(
        sec_b.get("tenant:acme:plugin:demo:api_key").await.unwrap(),
        Some("enc-v1".into())
    );

    // Overwrite updates ciphertext.
    sec_b
        .put("tenant:acme:plugin:demo:api_key", "enc-v2")
        .await
        .unwrap();
    assert_eq!(
        sec_a.get("tenant:acme:plugin:demo:api_key").await.unwrap(),
        Some("enc-v2".into())
    );

    // Prefix listing escapes `_` and `%` literally.
    assert_eq!(
        sec_b
            .list_keys_with_prefix("tenant:acme:plugin:demo:")
            .await
            .unwrap(),
        vec!["tenant:acme:plugin:demo:api_key"]
    );
    assert_eq!(
        sec_b
            .list_keys_with_prefix("tenant:acme:plugin:demo_")
            .await
            .unwrap(),
        vec!["tenant:acme:plugin:demo_2:api_key"]
    );
    assert_eq!(
        sec_b
            .list_keys_with_prefix("tenant:acme:plugin:100%")
            .await
            .unwrap(),
        vec!["tenant:acme:plugin:100%:token"]
    );

    assert!(sec_a
        .delete("tenant:acme:plugin:demo:api_key")
        .await
        .unwrap());
    assert!(!sec_a
        .delete("tenant:acme:plugin:demo:api_key")
        .await
        .unwrap());
    assert_eq!(
        sec_b.get("tenant:acme:plugin:demo:api_key").await.unwrap(),
        None
    );

    let purged = sec_b
        .delete_with_prefix("tenant:acme:plugin:")
        .await
        .unwrap();
    assert_eq!(purged, 2);
    assert!(sec_a
        .list_keys_with_prefix("tenant:acme:")
        .await
        .unwrap()
        .is_empty());

    teardown_schema(&replica_a, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn pg_graph_store_upserts_traverses_searches_and_deletes() {
    let Some((replica_a, replica_b, schema)) = setup_dual_replica_stores().await else {
        return;
    };

    let g_a = replica_a.graph_store("tenant-1");
    let g_b = replica_b.graph_store("tenant-1");
    let g_other_tenant = replica_b.graph_store("tenant-2");

    // Chain e1 -> e2 -> e3 -> e4 plus cycle e2 -> e1 in project p1.
    for entity in [
        make_entity(
            "e1",
            "Quantum Physics",
            "Concept",
            "study of matter",
            "p1",
            2_000,
        ),
        make_entity(
            "e2",
            "CAFÉ Cooking",
            "Concept",
            "quantum leaps in flavor",
            "p1",
            3_000,
        ),
        make_entity("e3", "Chemistry", "Concept", "atoms", "p1", 4_000),
        make_entity("e4", "Biology", "Concept", "cells", "p1", 5_000),
        make_entity(
            "ep-old",
            "Old Episode",
            "Episodic",
            "past event",
            "p1",
            1_000,
        ),
        make_entity("c1", "Science Cluster", "Community", "cluster", "p1", 6_000),
        make_entity("e1", "Other Proj", "Concept", "p2 node", "p2", 2_000),
    ] {
        g_a.upsert_entity(entity).await.unwrap();
    }
    g_other_tenant
        .upsert_entity(make_entity(
            "e1", "Tenant 2", "Concept", "isolated", "p1", 2_000,
        ))
        .await
        .unwrap();

    for edge in [
        make_rel("r1", "e1", "e2", "p1"),
        make_rel("r2", "e2", "e3", "p1"),
        make_rel("r3", "e3", "e4", "p1"),
        make_rel("r4", "e2", "e1", "p1"),
        make_rel("r5", "e1", "ep-old", "p1"),
    ] {
        g_a.upsert_relationship(edge).await.unwrap();
    }

    // Neighbors on replica B are outgoing-only and tenant/project scoped.
    let nbrs: Vec<String> = g_b
        .neighbors("p1", "e1")
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.uuid)
        .collect();
    assert_eq!(nbrs, vec!["e2", "ep-old"]);
    assert!(g_other_tenant
        .neighbors("p1", "e1")
        .await
        .unwrap()
        .is_empty());

    // Subgraph respects depth 0 and depth 2 (handling cycles cleanly).
    let sg0 = g_b.subgraph("p1", "e1", 0).await.unwrap();
    assert_eq!(sg0.entities.len(), 1);
    assert!(sg0.relationships.is_empty());

    let sg2 = g_b.subgraph("p1", "e1", 2).await.unwrap();
    let sg2_nodes: Vec<&str> = sg2.entities.iter().map(|e| e.uuid.as_str()).collect();
    assert_eq!(sg2_nodes, vec!["e1", "e2", "e3", "ep-old"]);
    let sg2_edges: Vec<&str> = sg2.relationships.iter().map(|r| r.uuid.as_str()).collect();
    assert_eq!(sg2_edges, vec!["r1", "r2", "r4", "r5"]);

    // Project slice returns full p1 entities and live edges.
    let (slice_ents, slice_rels) = g_b.project_slice("p1").await.unwrap();
    assert_eq!(slice_ents.len(), 6);
    assert_eq!(slice_rels.len(), 5);

    // Case-insensitive search matches ASCII and Unicode name/summary queries.
    let hits: Vec<String> = g_b
        .search_entities("p1", "QUANTUM", 10)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.uuid)
        .collect();
    assert_eq!(hits, vec!["e1", "e2"]);
    for unicode_query in ["CAFÉ", "café"] {
        let unicode_hits: Vec<String> = g_b
            .search_entities("p1", unicode_query, 10)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.uuid)
            .collect();
        assert_eq!(
            unicode_hits,
            vec!["e2"],
            "query '{unicode_query}' must match"
        );
    }

    // Stats and export honor scope and tenant isolation.
    let stats_p1 = g_b
        .stats(GraphStatsScope::Projects(vec!["p1".into()]))
        .await
        .unwrap();
    assert_eq!(stats_p1.entities, 4);
    assert_eq!(stats_p1.episodes, 1);
    assert_eq!(stats_p1.communities, 1);
    assert_eq!(stats_p1.relationships, 5);
    assert_eq!(stats_p1.total_nodes, 6);

    let exported = g_b
        .export(GraphStatsScope::Projects(vec!["p1".into()]))
        .await
        .unwrap();
    assert_eq!(exported.entities.len(), 6);
    assert_eq!(exported.relationships.len(), 5);

    // Episode cleanup counts and deletes old episodes + touching edges.
    assert_eq!(
        g_b.count_episodes_older_than(GraphStatsScope::Projects(vec!["p1".into()]), 1_500)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        g_b.delete_episodes_older_than(GraphStatsScope::Projects(vec!["p1".into()]), 1_500)
            .await
            .unwrap(),
        1
    );
    assert!(g_a.get_entity("p1", "ep-old").await.unwrap().is_none());

    // Missing seed subgraph and scoped delete_relationship.
    let missing_sg = g_b.subgraph("p1", "does-not-exist", 2).await.unwrap();
    assert!(missing_sg.entities.is_empty() && missing_sg.relationships.is_empty());
    g_b.delete_relationship("p1", "r3").await.unwrap();
    assert_eq!(
        g_a.stats(GraphStatsScope::All).await.unwrap().total_nodes,
        6
    );

    // Delete entity cascades touching edges without touching p2 or tenant-2.
    g_b.delete_entity("p1", "e2").await.unwrap();
    assert!(g_a.get_entity("p1", "e2").await.unwrap().is_none());
    assert!(g_a.get_entity("p2", "e1").await.unwrap().is_some());
    assert!(g_other_tenant
        .get_entity("p1", "e1")
        .await
        .unwrap()
        .is_some());
    let after_del = g_a.subgraph("p1", "e1", 2).await.unwrap();
    assert_eq!(after_del.entities.len(), 1);
    assert!(after_del.relationships.is_empty());

    teardown_schema(&replica_a, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn asset_tickets_and_ui_leases_roundtrip_and_revoke() {
    let Some((replica_a, replica_b, schema)) = setup_dual_replica_stores().await else {
        return;
    };

    let tickets_a = replica_a.asset_tickets();
    let tickets_b = replica_b.asset_tickets();

    let boot_ticket = PgAssetTicketRow {
        ticket_hash: "hash-boot-1".into(),
        session_json: json!({
            "user_id": "u1",
            "tenant_id": "t1",
            "session_id": "sess-1",
            "role": "admin"
        }),
        user_id: "u1".into(),
        session_id: "sess-1".into(),
        lease_id: None,
        revisions_json: json!({"agistack.chat": "rev-1"}),
        valid_until_secs: 2_000,
    };
    let lease_ticket = PgAssetTicketRow {
        ticket_hash: "hash-lease-1".into(),
        session_json: boot_ticket.session_json.clone(),
        user_id: "u1".into(),
        session_id: "sess-1".into(),
        lease_id: Some("lease-1".into()),
        revisions_json: json!({"agistack.panel": "rev-2"}),
        valid_until_secs: 2_000,
    };

    tickets_a.insert(&boot_ticket).await.unwrap();
    tickets_a.insert(&lease_ticket).await.unwrap();

    // Lookup succeeds on replica B while valid, fails once expired.
    assert_eq!(
        tickets_b.lookup("hash-boot-1", 1_500).await.unwrap(),
        Some(boot_ticket.clone())
    );
    assert_eq!(tickets_b.lookup("hash-boot-1", 2_000).await.unwrap(), None);

    // Revoke by lease removes only lease ticket.
    assert_eq!(tickets_b.revoke_by_lease("lease-1").await.unwrap(), 1);
    assert!(tickets_a
        .lookup("hash-lease-1", 1_500)
        .await
        .unwrap()
        .is_none());
    assert!(tickets_a
        .lookup("hash-boot-1", 1_500)
        .await
        .unwrap()
        .is_some());

    // Revoke by session removes remaining session tickets.
    assert_eq!(
        tickets_b.revoke_by_session("u1", "sess-1").await.unwrap(),
        1
    );
    assert!(tickets_a
        .lookup("hash-boot-1", 1_500)
        .await
        .unwrap()
        .is_none());

    // Transferred-lease preservation on logout via revoke_for_session.
    let shared_old = PgAssetTicketRow {
        ticket_hash: "hash-shared-old".into(),
        lease_id: Some("lease-shared".into()),
        ..boot_ticket.clone()
    };
    let shared_new = PgAssetTicketRow {
        ticket_hash: "hash-shared-new".into(),
        session_id: "sess-2".into(),
        lease_id: Some("lease-shared".into()),
        ..boot_ticket.clone()
    };
    tickets_a.insert(&shared_old).await.unwrap();
    tickets_a.insert(&shared_new).await.unwrap();
    let cleared = tickets_b
        .revoke_for_session("u1", "sess-1", Some("t1"), None, 1_500)
        .await
        .unwrap();
    assert_eq!(cleared, vec![None]);
    assert!(tickets_a
        .lookup("hash-shared-new", 1_500)
        .await
        .unwrap()
        .is_some());
    assert_eq!(tickets_b.prune_expired(2_500).await.unwrap(), 1);

    // UI leases roundtrip across replicas A and B.
    let leases_a = replica_a.ui_leases("proj-alpha");
    let leases_b = replica_b.ui_leases("proj-alpha");

    let lease_row = PgUiLeaseRow {
        lease_id: "ui-lease-1".into(),
        owner_tenant: "tenant-hash-1".into(),
        owner_user: "account-hash-1".into(),
        plugin_id: "agistack.panel".into(),
        payload_json: json!({
            "plugin_id": "agistack.panel",
            "scope": "panel-main",
            "generation": "gen-1"
        }),
        expires_at_ms: 50_000,
    };
    leases_a.upsert(&lease_row).await.unwrap();

    assert_eq!(
        leases_b.get("ui-lease-1", 10_000).await.unwrap(),
        Some(lease_row.clone())
    );
    assert_eq!(leases_b.get("ui-lease-1", 50_000).await.unwrap(), None);
    assert_eq!(
        leases_b.load_active(10_000).await.unwrap(),
        vec![lease_row.clone()]
    );

    // Cross-project isolation: project B using the same lease_id must not hijack project A.
    let leases_other_proj = replica_b.ui_leases("proj-beta");
    let other_proj_row = PgUiLeaseRow {
        lease_id: "ui-lease-1".into(),
        owner_tenant: "tenant-hash-2".into(),
        owner_user: "account-hash-2".into(),
        plugin_id: "agistack.other".into(),
        payload_json: json!({"plugin_id": "agistack.other", "scope": "beta-1"}),
        expires_at_ms: 90_000,
    };
    leases_other_proj.upsert(&other_proj_row).await.unwrap();
    assert_eq!(
        leases_a.get("ui-lease-1", 10_000).await.unwrap(),
        Some(lease_row.clone())
    );
    assert_eq!(
        leases_other_proj.get("ui-lease-1", 10_000).await.unwrap(),
        Some(other_proj_row.clone())
    );
    let other_proj_replaced = PgUiLeaseRow {
        payload_json: json!({"plugin_id": "agistack.other", "scope": "beta-2"}),
        ..other_proj_row
    };
    leases_other_proj
        .replace_all(std::slice::from_ref(&other_proj_replaced))
        .await
        .unwrap();
    assert_eq!(
        leases_a.get("ui-lease-1", 10_000).await.unwrap(),
        Some(lease_row.clone())
    );
    assert_eq!(
        leases_other_proj.load_all().await.unwrap(),
        vec![other_proj_replaced]
    );

    // replace_all swaps project snapshot atomically.
    let replacement = PgUiLeaseRow {
        lease_id: "ui-lease-2".into(),
        owner_tenant: "tenant-hash-1".into(),
        owner_user: "account-hash-1".into(),
        plugin_id: "agistack.panel".into(),
        payload_json: json!({"plugin_id": "agistack.panel", "scope": "panel-2"}),
        expires_at_ms: 80_000,
    };
    leases_b
        .replace_all(std::slice::from_ref(&replacement))
        .await
        .unwrap();
    assert_eq!(leases_a.load_all().await.unwrap(), vec![replacement]);

    assert!(leases_a.delete("ui-lease-2").await.unwrap());
    leases_a.upsert(&lease_row).await.unwrap();
    assert_eq!(leases_b.prune_expired(60_000).await.unwrap(), 1);
    leases_a.upsert(&lease_row).await.unwrap();
    assert_eq!(
        leases_b.delete_by_plugin("agistack.panel").await.unwrap(),
        1
    );
    assert!(leases_b.load_all().await.unwrap().is_empty());

    teardown_schema(&replica_a, &schema).await;
}
