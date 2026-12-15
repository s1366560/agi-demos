//! Comprehensive offline unit tests for `agistack-storage-pg`:
//! migration 0001/0002 structural invariants, lease fencing state machine,
//! cosine similarity, SQL sanitization, advisory lock ordering, and lazy-pool contract guards.

use agistack_core::agent::projections::{
    ProjectionCheckpoint, PROJECTION_CHECKPOINT_SCHEMA_VERSION,
};
use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionMetaUpdate, SessionPersistencePort,
};
use agistack_core::agent::session_lease::SessionLeaseToken;
use agistack_core::ports::{
    CoreError, MemoryRepository, ProjectionCheckpointPort, ScoredId, VectorIndexPort,
};
use sqlx::postgres::PgPoolOptions;

use std::time::{Duration, Instant};

use crate::checkpoint_store::{MULTI_TENANT_LOAD_CHECKPOINT_SQL, MULTI_TENANT_SAVE_CHECKPOINT_SQL};
use crate::memory_store::{
    classify_save_embedding, SaveEmbeddingPlan, CLEAR_MEMORY_VECTOR_SQL,
    DELETE_STALE_PROJECT_VECTOR_SQL, MOVE_MEMORY_VECTOR_PROJECT_SQL, SAVE_MEMORY_UPSERT_SQL,
};
use crate::sql_util::{
    advisory_lock_key, canonical_advisory_lock_pair, cosine_similarity, effective_meta_pinned,
    escape_like_pattern, extract_search_text, normalize_project, normalize_tenant,
    sanitize_tsquery_input, validate_write_lease, RowLeaseState,
};
use crate::{PgStore, DEFAULT_CONNECT_TIMEOUT, INITIAL_SCHEMA_SQL, MIGRATION_0002_SQL};

fn lazy_store() -> PgStore {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://agistack:test@127.0.0.1:5432/agistack_offline")
        .expect("lazy pg pool");
    PgStore::from_pool(pool)
}

#[test]
fn clean_greenfield_migration_0001_remains_intact_with_fifteen_tables() {
    let create_count = INITIAL_SCHEMA_SQL
        .lines()
        .filter(|line| line.trim_start().starts_with("CREATE TABLE IF NOT EXISTS "))
        .count();
    assert_eq!(
        create_count, 15,
        "0001_initial_schema.sql must remain an untouched 15-table schema"
    );
    assert!(INITIAL_SCHEMA_SQL.contains("PRIMARY KEY (tenant_id, project_id, session_id)"));
    assert!(!INITIAL_SCHEMA_SQL.contains("account_id"));
}

#[test]
fn migration_0002_is_idempotent_and_covers_all_required_schema_upgrades() {
    // 1. Defensive session_headers columns + indexes.
    for col in [
        "ADD COLUMN IF NOT EXISTS workspace_root",
        "ADD COLUMN IF NOT EXISTS pinned",
        "ADD COLUMN IF NOT EXISTS archived",
        "ADD COLUMN IF NOT EXISTS lease_owner",
        "ADD COLUMN IF NOT EXISTS lease_epoch",
        "ADD COLUMN IF NOT EXISTS lease_expires_at_ms",
    ] {
        assert!(
            MIGRATION_0002_SQL.contains(col),
            "migration 0002 missing defensive column clause: {col}"
        );
    }
    assert!(MIGRATION_0002_SQL.contains("idx_session_headers_tenant_order"));
    assert!(MIGRATION_0002_SQL.contains("idx_session_headers_project_session"));

    // 2. Symmetrical btrim + search_path-safe catalog-introspecting memories PK upgrade.
    assert!(MIGRATION_0002_SQL.contains(
        "SET tenant_id = CASE WHEN btrim(tenant_id) = '' THEN 'default' ELSE btrim(tenant_id) END"
    ));
    assert!(MIGRATION_0002_SQL.contains("to_regclass('memories')"));
    assert!(MIGRATION_0002_SQL.contains("c.conrelid = memories_rel"));
    assert!(
        !MIGRATION_0002_SQL.contains("current_schema()"),
        "migration 0002 must resolve memories via search_path (to_regclass), not current_schema()"
    );
    assert!(MIGRATION_0002_SQL.contains("pg_constraint"));
    assert!(MIGRATION_0002_SQL.contains("ARRAY['tenant_id', 'id']::text[]"));
    assert!(MIGRATION_0002_SQL.contains("PRIMARY KEY (tenant_id, id)"));

    // 3. projection_checkpoints table + index.
    assert!(MIGRATION_0002_SQL.contains("CREATE TABLE IF NOT EXISTS projection_checkpoints"));
    assert!(MIGRATION_0002_SQL.contains("idx_projection_checkpoints_project_session"));

    // 4. memory_vectors table + index + idempotent backfill.
    assert!(MIGRATION_0002_SQL.contains("CREATE TABLE IF NOT EXISTS memory_vectors"));
    assert!(MIGRATION_0002_SQL.contains("idx_memory_vectors_scope_dim"));
    assert!(MIGRATION_0002_SQL.contains("INSERT INTO memory_vectors"));
    assert!(MIGRATION_0002_SQL.contains("ON CONFLICT (tenant_id, project_id, item_id) DO NOTHING"));

    // 5. Embedded SQLx migrator picks up both 0001 and 0002 cleanly.
    let migrator = sqlx::migrate!("./migrations");
    assert!(
        migrator.migrations.len() >= 2,
        "expected >= 2 embedded migrations, found {}",
        migrator.migrations.len()
    );
    assert_eq!(migrator.migrations[0].version, 1);
    assert_eq!(migrator.migrations[1].version, 2);
}

#[test]
fn lease_fencing_state_machine_enforces_owner_epoch_expiry_and_unfenced_writes() {
    let active_row = RowLeaseState {
        owner: Some("host-a".into()),
        epoch: 3,
        expires_at_ms: Some(10_000),
    };
    let valid_token = SessionLeaseToken {
        session_id: "s-1".into(),
        owner: "host-a".into(),
        epoch: 3,
        expires_at_ms: 10_000,
    };

    // Valid token at exact expiry boundary is accepted.
    assert!(validate_write_lease("s-1", &active_row, Some(&valid_token), 9_999).is_ok());
    assert!(validate_write_lease("s-1", &active_row, Some(&valid_token), 10_000).is_ok());

    // Expired token (1 ms past expiry) fails closed.
    let expired_err =
        validate_write_lease("s-1", &active_row, Some(&valid_token), 10_001).unwrap_err();
    assert!(expired_err.to_string().contains("lease expired"));

    // Wrong session_id fails closed.
    let wrong_sid = SessionLeaseToken {
        session_id: "s-other".into(),
        ..valid_token.clone()
    };
    assert!(validate_write_lease("s-1", &active_row, Some(&wrong_sid), 9_000).is_err());

    // Stale epoch fails closed.
    let stale_epoch = SessionLeaseToken {
        epoch: 2,
        ..valid_token.clone()
    };
    let stale_err =
        validate_write_lease("s-1", &active_row, Some(&stale_epoch), 9_000).unwrap_err();
    assert!(stale_err.to_string().contains("lease fence rejected"));

    // Wrong owner fails closed.
    let wrong_owner = SessionLeaseToken {
        owner: "host-b".into(),
        ..valid_token.clone()
    };
    assert!(validate_write_lease("s-1", &active_row, Some(&wrong_owner), 9_000).is_err());

    // Unfenced write while another live lease is active MUST fail closed!
    let unfenced_err = validate_write_lease("s-1", &active_row, None, 10_000).unwrap_err();
    assert!(unfenced_err
        .to_string()
        .contains("currently leased by another writer"));

    // Unfenced write once lease expires or is released succeeds.
    assert!(validate_write_lease("s-1", &active_row, None, 10_001).is_ok());
    let released_row = RowLeaseState {
        owner: None,
        epoch: 3,
        expires_at_ms: None,
    };
    assert!(validate_write_lease("s-1", &released_row, None, 9_000).is_ok());
    assert!(validate_write_lease("s-1", &released_row, Some(&valid_token), 9_000).is_err());

    // Acquisition rules: contender blocked while live (including exact expiry ms), allowed after expiry.
    assert!(!active_row.can_acquire("host-b", 9_999));
    assert!(!active_row.can_acquire("host-b", 10_000));
    assert!(active_row.can_acquire("host-b", 10_001));
    assert!(active_row.can_acquire("host-a", 9_999));
    assert!(released_row.can_acquire("host-b", 9_000));
}

#[test]
fn cosine_similarity_is_nan_inf_safe_and_deterministic() {
    assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
    assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
    assert!((cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-6);
    assert_eq!(cosine_similarity(&[], &[]), 0.0);
    assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), 0.0);
    assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
    assert_eq!(cosine_similarity(&[f32::NAN, 1.0], &[1.0, 1.0]), 0.0);
    assert_eq!(cosine_similarity(&[f32::INFINITY, 1.0], &[1.0, 1.0]), 0.0);
    assert_eq!(
        cosine_similarity(&[1.0, 1.0], &[f32::NEG_INFINITY, 1.0]),
        0.0
    );

    // Deterministic tie-breaking matches SqliteVectorIndex.
    let mut hits = [
        ScoredId {
            id: "b".into(),
            score: 0.9,
        },
        ScoredId {
            id: "a".into(),
            score: 0.9,
        },
        ScoredId {
            id: "c".into(),
            score: 1.0,
        },
    ];
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, vec!["c", "a", "b"]);
}

#[test]
fn sql_sanitization_advisory_locks_and_meta_unpin_helpers_are_exact() {
    assert_eq!(normalize_tenant("  "), "default");
    assert_eq!(normalize_tenant(" acme "), "acme");
    assert_eq!(normalize_project(""), "default");
    assert_eq!(normalize_project(" proj-1 "), "proj-1");

    assert_eq!(escape_like_pattern(r"100%_a\b"), r"100\%\_a\\b");
    assert_eq!(escape_like_pattern("hello\0world"), "helloworld");
    assert_eq!(sanitize_tsquery_input("  foo\0bar  "), "foobar");
    assert_eq!(sanitize_tsquery_input(" \0  "), "");

    let k1 = advisory_lock_key("proj-a", "sess-1");
    let k2 = advisory_lock_key("proj-b", "sess-1");
    assert_ne!(k1, k2);
    let pair_ab = canonical_advisory_lock_pair("proj-a", "sess-1", "sess-2");
    let pair_ba = canonical_advisory_lock_pair("proj-a", "sess-2", "sess-1");
    assert_eq!(pair_ab, pair_ba);
    assert!(pair_ab.0 <= pair_ab.1);

    // Archive automatically unpins even if pinned = Some(true) or None.
    assert_eq!(
        effective_meta_pinned(&SessionMetaUpdate {
            title: None,
            workspace_root: None,
            pinned: Some(true),
            archived: Some(true),
        }),
        Some(false)
    );
    assert_eq!(
        effective_meta_pinned(&SessionMetaUpdate {
            title: None,
            workspace_root: None,
            pinned: None,
            archived: Some(true),
        }),
        Some(false)
    );
    assert_eq!(
        effective_meta_pinned(&SessionMetaUpdate {
            title: None,
            workspace_root: None,
            pinned: Some(true),
            archived: Some(false),
        }),
        Some(true)
    );

    let search_txt = extract_search_text(&SessionEventPayload::AssistantMessage {
        turn: 1,
        step: 1,
        content: vec![
            ContentBlock::Thinking {
                text: "secret thought".into(),
                signature: None,
                redacted: false,
            },
            ContentBlock::Text {
                text: "visible reply".into(),
            },
            ContentBlock::SpillPreview {
                spill_id: "sp1".into(),
                total_bytes: 100,
                total_lines: 3,
                preview: "spilled preview".into(),
            },
        ],
        tool_calls: vec![],
        stream: vec![],
        usage: None,
        interrupted: false,
    });
    assert_eq!(search_txt, "visible reply\nspilled preview");

    let user_txt = extract_search_text(&SessionEventPayload::UserMessage {
        message_id: "m1".into(),
        content: vec![ContentBlock::Text {
            text: "hello world".into(),
        }],
        source: MessageSource::User,
    });
    assert_eq!(user_txt, "hello world");
}

#[tokio::test]
async fn offline_lazy_store_enforces_fast_path_guards_and_tenant_scope_fences() {
    let store = lazy_store();

    // Scoped vs multi-tenant scope metadata.
    let scoped = store.sessions("tenant-a", "proj-1");
    assert_eq!(scoped.tenant_scope(), Some("tenant-a"));
    assert_eq!(scoped.project_id(), "proj-1");
    let multi = store.multi_tenant_sessions("proj-1");
    assert_eq!(multi.tenant_scope(), None);

    // Self-fork fails fast before hitting DB.
    let self_fork_err = scoped
        .fork_session_zero_copy("s-1", "s-1", 0, 100)
        .await
        .unwrap_err();
    assert!(self_fork_err.to_string().contains("onto itself"));

    // Cross-tenant calls on a tenant-scoped store fail closed before hitting DB.
    let append_err = scoped
        .append_events_for_tenant("s-1", "tenant-b", &[])
        .await
        .unwrap_err();
    assert!(append_err.to_string().contains("tenant ownership changed"));
    assert!(!scoped
        .rename_session_for_tenant("s-1", "tenant-b", "t", 1)
        .await
        .unwrap());
    assert!(!scoped
        .update_session_meta_for_tenant(
            "s-1",
            "tenant-b",
            &SessionMetaUpdate {
                title: Some("x".into()),
                workspace_root: None,
                pinned: None,
                archived: None,
            },
            1,
        )
        .await
        .unwrap());
    assert!(!scoped
        .delete_session_for_tenant("s-1", "tenant-b")
        .await
        .unwrap());
    assert!(scoped
        .search_sessions_for_tenant("hello", "tenant-b", 10)
        .await
        .unwrap()
        .is_empty());

    // Empty range & empty search short-circuit without DB round-trip.
    assert!(scoped
        .load_events_range("s-1", 5, Some(5))
        .await
        .unwrap()
        .is_empty());
    assert!(scoped
        .load_events_range("s-1", 8, Some(3))
        .await
        .unwrap()
        .is_empty());
    assert!(scoped
        .search_sessions("  \0  ", 10)
        .await
        .unwrap()
        .is_empty());

    // Projection checkpoint blank session_id fails with CoreError::Checkpoint.
    let cp_store = store.multi_tenant_projection_checkpoints("proj-1");
    let bad_cp = ProjectionCheckpoint {
        schema_version: PROJECTION_CHECKPOINT_SCHEMA_VERSION,
        session_id: "   ".into(),
        ..ProjectionCheckpoint::default()
    };
    let cp_err = cp_store
        .save_projection_checkpoint(&bad_cp)
        .await
        .unwrap_err();
    assert!(matches!(cp_err, CoreError::Checkpoint(_)));
    assert!(cp_store
        .load_projection_checkpoint("  ")
        .await
        .unwrap()
        .is_none());

    // Memory/vector fast-path guards.
    let mems = store.memories("tenant-a").with_max_candidates(64);
    assert_eq!(mems.tenant_scope(), Some("tenant-a"));
    assert!(mems.find_by_ids(&[]).await.unwrap().is_empty());
    assert!(mems.list_by_project("p1", 0, 0).await.unwrap().is_empty());
    assert!(mems
        .search_by_project("p1", "foo", 0)
        .await
        .unwrap()
        .is_empty());
    assert!(mems.query("p1", &[1.0, 0.0], 0).await.unwrap().is_empty());
    assert!(mems.query("p1", &[], 5).await.unwrap().is_empty());
}

#[test]
fn multi_tenant_checkpoint_sql_enforces_session_headers_join_and_never_fabricates_default() {
    assert!(MULTI_TENANT_SAVE_CHECKPOINT_SQL.contains("SELECT h.tenant_id"));
    assert!(MULTI_TENANT_SAVE_CHECKPOINT_SQL.contains("FROM session_headers h"));
    assert!(MULTI_TENANT_SAVE_CHECKPOINT_SQL
        .contains("ON CONFLICT (tenant_id, project_id, session_id) DO UPDATE"));
    assert!(
        !MULTI_TENANT_SAVE_CHECKPOINT_SQL.contains("'default'"),
        "multi-tenant checkpoint save must never fabricate a 'default' tenant row"
    );

    assert!(MULTI_TENANT_LOAD_CHECKPOINT_SQL.contains("INNER JOIN session_headers h"));
    assert!(MULTI_TENANT_LOAD_CHECKPOINT_SQL.contains("h.tenant_id = c.tenant_id"));
    assert!(MULTI_TENANT_LOAD_CHECKPOINT_SQL.contains("h.project_id = c.project_id"));
    assert!(MULTI_TENANT_LOAD_CHECKPOINT_SQL.contains("h.session_id = c.session_id"));
}

#[test]
fn memory_save_embedding_plan_and_sql_handle_clear_set_and_project_move() {
    assert_eq!(classify_save_embedding(None), SaveEmbeddingPlan::Preserve);
    assert_eq!(classify_save_embedding(Some(&[])), SaveEmbeddingPlan::Clear);
    assert_eq!(
        classify_save_embedding(Some(&[1.0_f32, 0.5])),
        SaveEmbeddingPlan::Set(&[1.0_f32, 0.5])
    );

    assert!(SAVE_MEMORY_UPSERT_SQL.contains("WHEN $10 THEN NULL"));
    assert!(SAVE_MEMORY_UPSERT_SQL.contains("COALESCE(EXCLUDED.embedding, memories.embedding)"));
    assert!(CLEAR_MEMORY_VECTOR_SQL.contains("DELETE FROM memory_vectors"));
    assert!(DELETE_STALE_PROJECT_VECTOR_SQL.contains("project_id <> $3"));
    assert!(MOVE_MEMORY_VECTOR_PROJECT_SQL.contains("UPDATE memory_vectors"));
    assert!(MOVE_MEMORY_VECTOR_PROJECT_SQL.contains("SET project_id = $2"));
}

#[tokio::test]
async fn connect_with_timeout_bounds_unreachable_pg_and_redacts_password() {
    assert_eq!(DEFAULT_CONNECT_TIMEOUT, Duration::from_secs(5));
    let started = Instant::now();
    let res = PgStore::connect_with_timeout(
        "postgres://pguser:super-secret-pg-unit-pass@127.0.0.1:1/bad",
        2,
        Duration::from_millis(300),
    )
    .await;
    let elapsed = started.elapsed();
    let err = res.err().expect("unreachable PG must fail").to_string();
    assert!(
        elapsed < Duration::from_secs(3),
        "expected fast bounded PG timeout (<3s), took {elapsed:?}"
    );
    assert!(
        !err.contains("super-secret-pg-unit-pass"),
        "PG connect error must not leak credentials: {err}"
    );
}
