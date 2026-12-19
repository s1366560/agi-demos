//! Live PostgreSQL end-to-end contract parity suite gated on `TEST_DATABASE_URL`.
//!
//! Run against a real PostgreSQL instance with:
//! `TEST_DATABASE_URL=postgres://... cargo test -p agistack-storage-pg --test pg_contract_parity -- --ignored`

use std::collections::BTreeMap;

use agistack_core::agent::projections::{
    ProjectionCheckpoint, SessionProjectionRegistry, PROJECTION_CHECKPOINT_SCHEMA_VERSION,
};
use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventEnvelope, SessionEventPayload, SessionHeader,
    SessionLog, SessionMetaUpdate, SessionPersistencePort, SurfaceOp,
};
use agistack_core::agent::session_lease::SessionLeasePort;
use agistack_core::model::Memory;
use agistack_core::ports::{
    CoreError, MemoryRepository, ProjectionCheckpointPort, VectorIndexPort,
};
use agistack_storage_pg::{
    PgSpillReservation, PgSpillReserveOutcome, PgStore, INITIAL_SCHEMA_SQL, MIGRATION_0002_SQL,
};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Executor, Row};
use uuid::Uuid;

async fn setup_isolated_pg_store() -> Option<(PgStore, String)> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let schema = format!("agistack_m3c_{}", Uuid::new_v4().simple());
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect admin pg");
    sqlx::query(&format!("CREATE SCHEMA \"{schema}\""))
        .execute(&admin)
        .await
        .expect("create isolated test schema");
    drop(admin);

    let schema_for_hook = schema.clone();
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .after_connect(move |conn, _meta| {
            let s = schema_for_hook.clone();
            Box::pin(async move {
                conn.execute(format!("SET search_path TO \"{s}\"").as_str())
                    .await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .expect("connect schema-scoped pg");

    let store = PgStore::from_pool(pool);
    store.migrate().await.expect("run migrations");
    Some((store, schema))
}

async fn teardown_schema(store: &PgStore, schema: &str) {
    let _ = sqlx::query(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .execute(store.pool())
        .await;
}

fn make_header(sid: &str, tenant: &str, ts: u64) -> SessionHeader {
    SessionHeader {
        visibility: Default::default(),
        session_id: sid.into(),
        tenant_id: tenant.into(),
        format_version: 3,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset: Some("builtin:all-access".into()),
        title: Some(format!("Title {sid}")),
        workspace_root: Some("/ws/root".into()),
        workspace_binding: None,
        pinned: false,
        archived: false,
        created_at_ms: ts,
        updated_at_ms: ts,
    }
}

fn make_user_event(_sid: &str, seq: u64, text: &str, ts: u64) -> SessionEventEnvelope {
    SessionEventEnvelope {
        seq,
        timestamp_ms: ts,
        ignorable: false,
        surface_op: Some(SurfaceOp::Append),
        source_event_seqs: vec![],
        generation_digest: "test".into(),
        payload: SessionEventPayload::UserMessage {
            message_id: format!("msg-{seq}"),
            content: vec![ContentBlock::Text { text: text.into() }],
            source: MessageSource::User,
        },
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn migration_0002_upgrades_preexisting_0001_rows_and_is_idempotent() {
    let Some(url) = std::env::var("TEST_DATABASE_URL").ok() else {
        return;
    };
    let schema = format!("agistack_m3c_mig_{}", Uuid::new_v4().simple());
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    sqlx::query(&format!("CREATE SCHEMA \"{schema}\""))
        .execute(&admin)
        .await
        .unwrap();

    let schema_hook = schema.clone();
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            let s = schema_hook.clone();
            Box::pin(async move {
                conn.execute(format!("SET search_path TO \"{s}\"").as_str())
                    .await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap();

    // Apply 0001 raw, seed pre-existing rows (including blank & padded tenant_id + embedding).
    pool.execute(INITIAL_SCHEMA_SQL).await.unwrap();
    sqlx::query(
        "INSERT INTO memories (id, tenant_id, project_id, title, content, payload_json, embedding, created_at_ms, updated_at_ms)
         VALUES
           ('m-legacy', '   ', 'p1', 'Legacy', 'Body', '{}'::jsonb, ARRAY[1.0, 0.0]::real[], 10, 10),
           ('m-padded', '  tenant-pad  ', 'p1', 'Padded', 'Body', '{}'::jsonb, ARRAY[0.0, 1.0]::real[], 11, 11)",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Apply 0002 under multi-schema search_path (non-default current_schema() ahead of table schema)
    // and execute TWICE to prove full search_path safety, idempotency, and row preservation.
    let ext_schema = format!("agistack_m3c_ext_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA \"{ext_schema}\""))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(&format!(
        "SET search_path TO \"{ext_schema}\", \"{schema}\""
    ))
    .execute(&pool)
    .await
    .unwrap();
    pool.execute(MIGRATION_0002_SQL).await.unwrap();
    pool.execute(MIGRATION_0002_SQL).await.unwrap();

    let tenant: String = sqlx::query_scalar("SELECT tenant_id FROM memories WHERE id = 'm-legacy'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(tenant, "default");

    let padded: String = sqlx::query_scalar("SELECT tenant_id FROM memories WHERE id = 'm-padded'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(padded, "tenant-pad");

    let vec_row = sqlx::query(
        "SELECT dimensions FROM memory_vectors WHERE tenant_id = 'default' AND project_id = 'p1' AND item_id = 'm-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(vec_row.get::<i32, _>("dimensions"), 2);

    let _ = sqlx::query(&format!("DROP SCHEMA IF EXISTS \"{ext_schema}\" CASCADE"))
        .execute(&pool)
        .await;
    let _ = sqlx::query(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .execute(&pool)
        .await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn pg_session_store_full_20_method_and_lease_fencing_parity() {
    let Some((store, schema)) = setup_isolated_pg_store().await else {
        return;
    };
    let sessions = store.multi_tenant_sessions("proj-main");
    let cp_store = store.multi_tenant_projection_checkpoints("proj-main");
    let reservations = store.spill_reservations();

    // Create headers for two tenants atomically.
    let mut h_a = make_header("sess-a", "tenant-a", 1_000);
    h_a.workspace_binding = Some(agistack_core::agent::session::SessionWorkspaceBinding {
        workspace_id: "project".into(),
        revision: 23,
        folders: vec![agistack_core::agent::session::SessionWorkspaceFolder {
            source_root: "/project".into(),
            path: "/ws/root".into(),
            branch: Some("feature".into()),
            head: Some("abc".into()),
        }],
    });
    let h_b = make_header("sess-b", "tenant-b", 2_000);
    assert!(sessions.create_header_if_absent(&h_a).await.unwrap());
    assert!(!sessions.create_header_if_absent(&h_a).await.unwrap());
    // Cross-tenant collision on existing session_id must not create a second row.
    let mut h_a_evil = h_a.clone();
    h_a_evil.tenant_id = "tenant-b".into();
    assert!(!sessions.create_header_if_absent(&h_a_evil).await.unwrap());
    assert!(sessions.create_header_if_absent(&h_b).await.unwrap());

    // write_header keeps tenant_id immutable.
    sessions.write_header(&h_a_evil).await.unwrap();
    assert_eq!(
        sessions
            .read_header("sess-a")
            .await
            .unwrap()
            .unwrap()
            .tenant_id,
        "tenant-a"
    );

    // Append events with tenant fence + sequence checks + range load.
    let evs = vec![
        make_user_event("sess-a", 0, "hello alpha needle", 1_010),
        make_user_event("sess-a", 1, "second alpha event", 1_020),
        make_user_event("sess-a", 2, "third alpha event", 1_030),
    ];
    assert!(sessions
        .append_events_for_tenant("sess-a", "tenant-b", &evs)
        .await
        .is_err());
    sessions
        .append_events_for_tenant("sess-a", "tenant-a", &evs)
        .await
        .unwrap();
    let range = sessions
        .load_events_range("sess-a", 1, Some(3))
        .await
        .unwrap();
    assert_eq!(range.len(), 2);
    assert_eq!(range[0].seq, 1);
    assert_eq!(range[1].seq, 2);

    // Search sessions (global and tenant-filtered) with [match] headline.
    sessions
        .append_events_for_tenant(
            "sess-b",
            "tenant-b",
            &[make_user_event("sess-b", 0, "hello beta needle", 2_010)],
        )
        .await
        .unwrap();
    let hits_a = sessions
        .search_sessions_for_tenant("needle", "tenant-a", 10)
        .await
        .unwrap();
    assert_eq!(hits_a.len(), 1);
    assert_eq!(hits_a[0].0, "sess-a");
    assert!(hits_a[0].2.contains("[needle]"));

    // Fork + fork-safe delete + no duplicate FTS hits on forked child.
    assert!(sessions
        .fork_session_zero_copy_for_tenant("sess-a", "tenant-a", "sess-a-fork", 2, 3_000)
        .await
        .unwrap());
    assert_eq!(
        sessions
            .read_header("sess-a-fork")
            .await
            .unwrap()
            .unwrap()
            .workspace_binding,
        h_a.workspace_binding
    );
    assert!(!sessions
        .update_session_meta_for_tenant(
            "sess-a-fork",
            "tenant-a",
            &SessionMetaUpdate {
                workspace_root: Some("/other".into()),
                title: None,
                pinned: None,
                archived: None,
            },
            3_100
        )
        .await
        .unwrap());
    let fork_evs = sessions.load_events("sess-a-fork").await.unwrap();
    assert_eq!(fork_evs.len(), 2);
    let hits_after_fork = sessions
        .search_sessions_for_tenant("needle", "tenant-a", 10)
        .await
        .unwrap();
    assert_eq!(hits_after_fork.len(), 1);

    // Pinning + archive auto-unpins + list ordering.
    assert!(sessions
        .update_session_meta_for_tenant(
            "sess-a",
            "tenant-a",
            &SessionMetaUpdate {
                title: Some("Pinned Alpha".into()),
                workspace_root: None,
                pinned: Some(true),
                archived: None,
            },
            4_000,
        )
        .await
        .unwrap());
    let ids = sessions.list_session_ids().await.unwrap();
    assert_eq!(ids[0], "sess-a");
    assert!(sessions
        .update_session_meta_for_tenant(
            "sess-a",
            "tenant-a",
            &SessionMetaUpdate {
                title: None,
                workspace_root: None,
                pinned: None,
                archived: Some(true),
            },
            4_100,
        )
        .await
        .unwrap());
    let after_arch = sessions.read_header("sess-a").await.unwrap().unwrap();
    assert!(after_arch.archived);
    assert!(!after_arch.pinned);

    // Lease lifecycle: acquire -> renew constant epoch -> fence unfenced + stale -> release.
    let now = chrono::Utc::now().timestamp_millis();
    let lease1 = sessions
        .acquire_session_lease("sess-a", Some("tenant-a"), "host-1", now, 15_000)
        .await
        .unwrap()
        .expect("lease1");
    assert!(sessions
        .acquire_session_lease("sess-a", Some("tenant-a"), "host-2", now + 100, 15_000)
        .await
        .unwrap()
        .is_none());
    let renewed = sessions
        .renew_session_lease(
            "sess-a",
            Some("tenant-a"),
            "host-1",
            lease1.epoch,
            now + 500,
            // Even when both statements run in one database millisecond,
            // the renewal must have a strictly later deadline.
            16_000,
        )
        .await
        .unwrap()
        .expect("renewed");
    assert_eq!(renewed.epoch, lease1.epoch);
    assert!(renewed.expires_at_ms > lease1.expires_at_ms);

    // Unfenced write must fail while lease1 is live.
    let ev3 = make_user_event("sess-a", 3, "fenced write", (now + 600) as u64);
    assert!(sessions
        .append_events_for_tenant("sess-a", "tenant-a", std::slice::from_ref(&ev3))
        .await
        .is_err());
    // Fenced write succeeds.
    sessions
        .append_events_with_lease(
            "sess-a",
            Some("tenant-a"),
            &renewed,
            now + 600,
            std::slice::from_ref(&ev3),
        )
        .await
        .unwrap();
    assert!(sessions
        .release_session_lease("sess-a", Some("tenant-a"), "host-1", lease1.epoch)
        .await
        .unwrap());

    // Projection checkpoint round-trip + delete_session cleanup.
    let loaded_events = sessions.load_events("sess-a").await.unwrap();
    let log = SessionLog::from_events("sess-a", loaded_events, 0).unwrap();
    let mut reg = SessionProjectionRegistry::new();
    let _ = reg.snapshot(&log).unwrap();
    let cp = reg.checkpoint_cached("sess-a").expect("checkpoint");
    assert_eq!(cp.schema_version, PROJECTION_CHECKPOINT_SCHEMA_VERSION);
    cp_store.save_projection_checkpoint(&cp).await.unwrap();
    let loaded_cp = cp_store
        .load_projection_checkpoint("sess-a")
        .await
        .unwrap()
        .expect("loaded cp");
    assert_eq!(loaded_cp.next_seq(), cp.next_seq());

    // Seed spill reservation and verify delete_session_for_tenant removes parent + checkpoint + reservation
    // while leaving forked child intact.
    let res_rec = PgSpillReservation {
        tenant_id: "tenant-a".into(),
        project_id: "proj-main".into(),
        session_id: "sess-a".into(),
        spill_id: "sp-1".into(),
        object_key: "agistack-spills/v1/tenant-a/proj-main/default/sess-a/sp-1".into(),
        byte_len: 12,
        sha256_hex: "deadbeef".into(),
        created_at_ms: now,
    };
    assert_eq!(
        reservations.reserve(&res_rec).await.unwrap(),
        PgSpillReserveOutcome::Reserved
    );
    assert!(sessions
        .delete_session_for_tenant("sess-a", "tenant-a")
        .await
        .unwrap());
    assert!(cp_store
        .load_projection_checkpoint("sess-a")
        .await
        .unwrap()
        .is_none());
    assert!(reservations
        .lookup("tenant-a", "proj-main", "sess-a", "sp-1")
        .await
        .unwrap()
        .is_none());
    assert_eq!(sessions.load_events("sess-a-fork").await.unwrap().len(), 2);

    // G1-FIX-1: Concurrent/stale save_projection_checkpoint for a deleted session MUST be an
    // atomic no-op (never fabricate a ghost `'default'` row), and Tenant B reusing `sess-a`
    // MUST never load Tenant A's or any orphaned `'default'` checkpoint.
    cp_store.save_projection_checkpoint(&cp).await.unwrap();
    let ghost_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM projection_checkpoints WHERE project_id = 'proj-main' AND session_id = 'sess-a'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(ghost_count, 0);

    // Even if a stale checkpoint exists under `'default'`, Tenant B reusing `sess-a` cannot see it.
    let default_cp_store = store.projection_checkpoints("default", "proj-main");
    default_cp_store
        .save_projection_checkpoint(&cp)
        .await
        .unwrap();
    let h_b_reused = make_header("sess-a", "tenant-b", 5_000);
    assert!(sessions.create_header_if_absent(&h_b_reused).await.unwrap());
    assert!(cp_store
        .load_projection_checkpoint("sess-a")
        .await
        .unwrap()
        .is_none());

    teardown_schema(&store, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn pg_memory_and_standalone_vector_index_tenant_isolation_parity() {
    let Some((store, schema)) = setup_isolated_pg_store().await else {
        return;
    };
    let mem_a = store.memories("tenant-a");
    let mem_b = store.memories("tenant-b");

    // Two tenants save the EXACT same memory ID without overwriting each other!
    let make_mem = |title: &str, content: &str| Memory {
        id: "shared-id".into(),
        project_id: "proj-1".into(),
        title: title.into(),
        content: content.into(),
        author_id: "u1".into(),
        content_type: "text".into(),
        tags: vec![],
        entities: vec![],
        version: 1,
        status: "active".into(),
        created_at_ms: 100,
        embedding: None,
    };
    mem_a
        .save(make_mem("Alpha 100%_match", "secret-alpha"))
        .await
        .unwrap();
    mem_b
        .save(make_mem("Beta Title", "secret-beta"))
        .await
        .unwrap();

    assert_eq!(
        mem_a
            .find_by_id("shared-id")
            .await
            .unwrap()
            .unwrap()
            .content,
        "secret-alpha"
    );
    assert_eq!(
        mem_b
            .find_by_id("shared-id")
            .await
            .unwrap()
            .unwrap()
            .content,
        "secret-beta"
    );
    assert_eq!(
        mem_a
            .find_by_ids(&["shared-id".into()])
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        mem_a
            .search_by_project("proj-1", "100%_", 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        mem_a
            .count_by_project("proj-1", Some("100%_"))
            .await
            .unwrap(),
        1
    );

    // Standalone VectorIndexPort works WITHOUT any prior memories row and isolates tenants + dims.
    mem_a.upsert("proj-1", "vec-1", &[1.0, 0.0]).await.unwrap();
    mem_a.upsert("proj-1", "vec-2", &[0.0, 1.0]).await.unwrap();
    mem_a
        .upsert("proj-1", "vec-3d", &[1.0, 0.0, 0.0])
        .await
        .unwrap();
    mem_b.upsert("proj-1", "vec-1", &[1.0, 0.0]).await.unwrap();

    let hits = mem_a.query("proj-1", &[1.0, 0.0], 5).await.unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, "vec-1");
    assert_eq!(hits[1].id, "vec-2");

    mem_a.remove("proj-1", "vec-1").await.unwrap();
    assert_eq!(
        mem_a.query("proj-1", &[1.0, 0.0], 5).await.unwrap().len(),
        1
    );
    assert_eq!(
        mem_b.query("proj-1", &[1.0, 0.0], 5).await.unwrap().len(),
        1
    );

    // G1-FIX-7: PgMemoryStore::save clears memories.embedding + memory_vectors on Some(vec![]),
    // relocates vector row when project_id changes with embedding: None, and prunes stale project
    // rows when project_id changes with a new non-empty embedding.
    let mut movable = make_mem("Movable", "vector body");
    movable.id = "m-move".into();
    movable.project_id = "proj-move-1".into();
    movable.embedding = Some(vec![1.0, 0.0]);
    mem_a.save(movable.clone()).await.unwrap();
    assert_eq!(
        mem_a
            .query("proj-move-1", &[1.0, 0.0], 5)
            .await
            .unwrap()
            .len(),
        1
    );

    // Move to proj-move-2 with embedding: None -> vector moves cleanly from proj-move-1 to proj-move-2.
    movable.project_id = "proj-move-2".into();
    movable.embedding = None;
    mem_a.save(movable.clone()).await.unwrap();
    assert!(mem_a
        .query("proj-move-1", &[1.0, 0.0], 5)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        mem_a
            .query("proj-move-2", &[1.0, 0.0], 5)
            .await
            .unwrap()
            .len(),
        1
    );

    // Move to proj-move-3 with new non-empty embedding -> old proj-move-2 row pruned.
    movable.project_id = "proj-move-3".into();
    movable.embedding = Some(vec![0.0, 1.0]);
    mem_a.save(movable.clone()).await.unwrap();
    assert!(mem_a
        .query("proj-move-2", &[1.0, 0.0], 5)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        mem_a
            .query("proj-move-3", &[0.0, 1.0], 5)
            .await
            .unwrap()
            .len(),
        1
    );

    // Clear embedding with Some(vec![]) -> memories.embedding becomes NULL and vector row is deleted.
    movable.embedding = Some(vec![]);
    mem_a.save(movable).await.unwrap();
    assert!(mem_a
        .query("proj-move-3", &[0.0, 1.0], 5)
        .await
        .unwrap()
        .is_empty());
    let emb_is_null: bool = sqlx::query_scalar(
        "SELECT embedding IS NULL FROM memories WHERE tenant_id = 'tenant-a' AND id = 'm-move'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(emb_is_null);

    // Blank checkpoint fails cleanly.
    let bad = ProjectionCheckpoint {
        schema_version: PROJECTION_CHECKPOINT_SCHEMA_VERSION,
        session_id: "".into(),
        ..ProjectionCheckpoint::default()
    };
    assert!(matches!(
        store
            .projection_checkpoints("tenant-a", "proj-1")
            .save_projection_checkpoint(&bad)
            .await,
        Err(CoreError::Checkpoint(_))
    ));
    let _unused: BTreeMap<String, String> = BTreeMap::new();

    teardown_schema(&store, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn ambiguous_session_ids_are_inaccessible_to_dynamic_project_stores() {
    use agistack_core::agent::session::SessionVisibility;
    let (db, schema) = setup_isolated_pg_store().await.expect("TEST_DATABASE_URL");
    let a = db.sessions("a", "project");
    let b = db.sessions("b", "project");
    let dynamic = db.multi_tenant_sessions("project");
    let sid = "same-id";
    let first = make_header(sid, "a", 100);
    let mut second = make_header(sid, "b", 120);
    second.visibility = SessionVisibility::PluginPrivate {
        plugin_id: "demo.private".into(),
        user_id: "bob".into(),
    };
    for (store, header, text) in [
        (&a, &first, "needle public"),
        (&b, &second, "needle private"),
    ] {
        assert!(store.create_header_if_absent(header).await.unwrap());
        store
            .append_events(sid, &[make_user_event(sid, 0, text, header.updated_at_ms)])
            .await
            .unwrap();
    }
    let ordinary = make_header("unambiguous", "a", 50);
    assert!(a.create_header_if_absent(&ordinary).await.unwrap());
    a.append_events(
        "unambiguous",
        &[make_user_event("unambiguous", 0, "needle ordinary", 50)],
    )
    .await
    .unwrap();
    let checkpoint = ProjectionCheckpoint {
        session_id: sid.into(),
        ..Default::default()
    };
    let scoped = db.projection_checkpoints("b", "project");
    let shared = db.multi_tenant_projection_checkpoints("project");
    scoped
        .save_projection_checkpoint(&checkpoint)
        .await
        .unwrap();
    assert!(shared
        .load_projection_checkpoint(sid)
        .await
        .unwrap()
        .is_none());
    shared.delete_projection_checkpoint(sid).await.unwrap();
    assert!(scoped
        .load_projection_checkpoint(sid)
        .await
        .unwrap()
        .is_some());
    scoped.delete_projection_checkpoint(sid).await.unwrap();
    shared
        .save_projection_checkpoint(&checkpoint)
        .await
        .unwrap();
    assert!(scoped
        .load_projection_checkpoint(sid)
        .await
        .unwrap()
        .is_none());
    assert!(dynamic.read_header(sid).await.is_err());
    assert!(dynamic.load_events(sid).await.is_err());
    assert!(dynamic.load_events_range(sid, 0, Some(1)).await.is_err());
    assert!(dynamic.write_header(&first).await.is_err());
    assert!(!dynamic.rename_session(sid, "rejected", 130).await.unwrap());
    assert!(dynamic.delete_session(sid).await.is_err());
    assert_eq!(dynamic.list_session_ids().await.unwrap(), ["unambiguous"]);
    assert_eq!(dynamic.list_session_headers().await.unwrap().len(), 1);
    assert_eq!(
        dynamic.search_sessions("needle", 1).await.unwrap()[0].session_id,
        "unambiguous"
    );
    assert_eq!(
        dynamic
            .search_sessions_for_tenant("needle", "a", 1)
            .await
            .unwrap()[0]
            .0,
        "unambiguous"
    );
    for store in [&a, &b] {
        assert_eq!(store.load_events(sid).await.unwrap().len(), 1);
        assert_eq!(
            store.read_header(sid).await.unwrap().unwrap().title,
            first.title
        );
    }
    assert_eq!(
        a.search_sessions("needle", 1).await.unwrap()[0].session_id,
        sid
    );
    assert!(b.search_sessions("needle", 1).await.unwrap().is_empty());
    teardown_schema(&db, &schema).await;
}

#[path = "memory_revisions/mod.rs"]
mod memory_revisions;
#[path = "pg_contract_parity/takeover.rs"]
mod takeover;

#[path = "pg_contract_parity/policy_retention.rs"]
mod policy_retention;

#[path = "pg_contract_parity/mixed_workflow.rs"]
mod mixed_workflow;
