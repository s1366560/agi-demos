//! `agistack-storage-sqlite`: single-file embedded SQLite storage bundle for
//! AGI Stack desktop and local headless profiles.

pub mod attachment_store;
pub mod memory_graph;
pub mod schedule_store;
pub mod schema;
pub mod session_store;
mod session_store_tenant;
pub mod spill_store;
pub mod state_store;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::Connection;

pub use attachment_store::{SqliteAttachmentStore, StoredAttachment, MAX_ATTACHMENT_BYTES};
pub use memory_graph::{SqliteGraphStore, SqliteMemoryStore, SqliteVectorIndex};
pub use schedule_store::{SqliteScheduleStore, StoredScheduleRow};
pub use session_store::{SessionSearchHit, SqliteSessionHeader, SqliteSessionStore};
pub use spill_store::SqliteSpillStore;
pub use state_store::{
    SqliteStateStore, StoredAuditRow, StoredDeliverableRow, StoredGoalRow, StoredPlanRow,
    StoredSettingRow, StoredTodosRow, StoredWorkflowRow, StoredWorkflowRunRow,
};

/// Single-file embedded SQLite database exposing every core storage port.
#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
    blobs_dir: PathBuf,
}

impl SqliteStore {
    pub fn open(path: &Path) -> CoreResult<Self> {
        let base_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        std::fs::create_dir_all(&base_dir)
            .map_err(|e| CoreError::Storage(format!("create sqlite dir: {e}")))?;
        let conn =
            Connection::open(path).map_err(|e| CoreError::Storage(format!("open sqlite: {e}")))?;
        schema::init_schema(&conn)
            .map_err(|e| CoreError::Storage(format!("init sqlite schema: {e}")))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            blobs_dir: base_dir.join("blobs"),
        })
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| CoreError::Storage(format!("open in-memory sqlite: {e}")))?;
        schema::init_schema(&conn)
            .map_err(|e| CoreError::Storage(format!("init sqlite schema: {e}")))?;
        let blobs_dir =
            std::env::temp_dir().join(format!("agistack-mem-blobs-{}", uuid::Uuid::new_v4()));
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            blobs_dir,
        })
    }

    pub fn sessions(&self) -> SqliteSessionStore {
        SqliteSessionStore::new(Arc::clone(&self.conn))
    }

    pub fn spills(&self) -> SqliteSpillStore {
        SqliteSpillStore::new(Arc::clone(&self.conn))
    }

    pub fn memories(&self) -> SqliteMemoryStore {
        SqliteMemoryStore::new(Arc::clone(&self.conn))
    }

    pub fn vectors(&self) -> SqliteVectorIndex {
        SqliteVectorIndex::new(Arc::clone(&self.conn))
    }

    pub fn graph(&self) -> SqliteGraphStore {
        SqliteGraphStore::new(Arc::clone(&self.conn))
    }

    pub fn schedules(&self) -> SqliteScheduleStore {
        SqliteScheduleStore::new(Arc::clone(&self.conn))
    }

    pub fn attachments(&self) -> SqliteAttachmentStore {
        SqliteAttachmentStore::new(Arc::clone(&self.conn), self.blobs_dir.clone())
    }

    pub fn state(&self) -> SqliteStateStore {
        SqliteStateStore::new(Arc::clone(&self.conn))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::session::{
        ContentBlock, MessageSource, SessionEventPayload, SessionLog, SessionPersistencePort,
        SurfaceOp, TurnEndReason,
    };
    use agistack_core::agent::spill::SpillStorePort;
    use agistack_core::model::{GraphEntity, Relationship};
    use agistack_core::ports::{GraphStore, VectorIndexPort};

    #[test]
    fn zero_copy_segment_fork_fts5_spill_vector_and_graph_share_one_file() {
        futures::executor::block_on(async {
            let store = SqliteStore::open_in_memory().unwrap();
            let sessions = store.sessions();

            let mut parent = SessionLog::new("p1");
            parent
                .append(
                    SessionEventPayload::TurnStart { turn: 1 },
                    1,
                    None,
                    vec![],
                    "",
                    false,
                )
                .unwrap();
            parent
                .append(
                    SessionEventPayload::UserMessage {
                        message_id: "m1".into(),
                        content: vec![ContentBlock::Text {
                            text: "investigate quantum cache eviction".into(),
                        }],
                        source: MessageSource::User,
                    },
                    2,
                    Some(SurfaceOp::Append),
                    vec![],
                    "",
                    false,
                )
                .unwrap();
            parent
                .append(
                    SessionEventPayload::TurnEnd {
                        turn: 1,
                        reason: TurnEndReason::Completed,
                    },
                    3,
                    None,
                    vec![],
                    "",
                    false,
                )
                .unwrap();

            sessions.append_events("p1", parent.events()).await.unwrap();

            // Zero-copy fork at inherited_event_count = 3.
            sessions.fork_session("p1", "c1", 3, 4).unwrap();
            let mut child = parent.fork("c1", Some(2), 4).unwrap();
            child
                .append(
                    SessionEventPayload::UserMessage {
                        message_id: "m2".into(),
                        content: vec![ContentBlock::Text {
                            text: "child branch continuation".into(),
                        }],
                        source: MessageSource::User,
                    },
                    5,
                    Some(SurfaceOp::Append),
                    vec![],
                    "",
                    false,
                )
                .unwrap();
            sessions
                .append_events("c1", &child.events()[3..])
                .await
                .unwrap();

            let loaded_child = sessions.load_events("c1").await.unwrap();
            assert_eq!(loaded_child.len(), 5);
            assert_eq!(sessions.load_events("p1").await.unwrap().len(), 3);

            // FTS5 search hits parent message instantly.
            let hits = sessions.search_sessions("quantum", 10).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].session_id, "p1");

            // Spill round-trip in the exact same SQLite file.
            store
                .spills()
                .save("p1", "sp-1", "huge log output")
                .await
                .unwrap();
            assert_eq!(
                store.spills().load("p1", "sp-1").await.unwrap().as_deref(),
                Some("huge log output")
            );

            // Vector cosine search.
            store
                .vectors()
                .upsert("proj-1", "a", &[1.0, 0.0])
                .await
                .unwrap();
            store
                .vectors()
                .upsert("proj-1", "b", &[0.0, 1.0])
                .await
                .unwrap();
            let nearest = store
                .vectors()
                .query("proj-1", &[0.9, 0.1], 1)
                .await
                .unwrap();
            assert_eq!(nearest[0].id, "a");

            // Graph traversal via petgraph.
            let graph = store.graph();
            graph
                .upsert_entity(GraphEntity {
                    uuid: "e1".into(),
                    name: "AGI Stack".into(),
                    entity_type: "System".into(),
                    summary: "Unified Rust engine".into(),
                    project_id: "proj-1".into(),
                    tenant_id: None,
                    created_at_ms: 10,
                    name_embedding: None,
                })
                .await
                .unwrap();
            graph
                .upsert_entity(GraphEntity {
                    uuid: "e2".into(),
                    name: "SQLite".into(),
                    entity_type: "Storage".into(),
                    summary: "Embedded single file".into(),
                    project_id: "proj-1".into(),
                    tenant_id: None,
                    created_at_ms: 11,
                    name_embedding: None,
                })
                .await
                .unwrap();
            graph
                .upsert_relationship(Relationship {
                    uuid: "r1".into(),
                    source_uuid: "e1".into(),
                    target_uuid: "e2".into(),
                    relation_type: "USES".into(),
                    fact: "AGI Stack uses SQLite".into(),
                    score: 1.0,
                    project_id: "proj-1".into(),
                    created_at_ms: 12,
                })
                .await
                .unwrap();
            let sub = graph.subgraph("proj-1", "e1", 1).await.unwrap();
            assert_eq!(sub.entities.len(), 2);
            assert_eq!(sub.relationships.len(), 1);
        });
    }

    #[test]
    fn session_headers_migrates_legacy_db_and_persists_meta() {
        use agistack_core::agent::session::{SessionHeader, SessionMetaUpdate};

        // 1. Create a legacy database missing workspace_root, pinned, archived columns.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_headers (
                session_id            TEXT PRIMARY KEY,
                format_version        INTEGER NOT NULL DEFAULT 3,
                parent_session_id     TEXT,
                inherited_event_count INTEGER NOT NULL DEFAULT 0,
                agent_preset          TEXT,
                title                 TEXT,
                created_at_ms         INTEGER NOT NULL,
                updated_at_ms         INTEGER NOT NULL
            );
            INSERT INTO session_headers (session_id, format_version, inherited_event_count, title, created_at_ms, updated_at_ms)
            VALUES ('legacy-1', 3, 0, 'Legacy', 100, 100);",
        )
        .unwrap();
        schema::init_schema(&conn).unwrap();

        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(user_version, schema::CURRENT_SCHEMA_VERSION);

        let sessions = SqliteSessionStore::new(Arc::new(Mutex::new(conn)));
        futures::executor::block_on(async {
            let legacy = SessionPersistencePort::read_header(&sessions, "legacy-1")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(legacy.tenant_id, "default");
            assert_eq!(legacy.title.as_deref(), Some("Legacy"));
            assert_eq!(legacy.workspace_root, None);
            assert!(!legacy.pinned);
            assert!(!legacy.archived);

            // 2. Write another header with workspace_root and pin legacy-1.
            sessions
                .write_header(&SessionHeader {
                    session_id: "new-2".into(),
                    tenant_id: "default".into(),
                    format_version: 3,
                    parent_session_id: None,
                    inherited_event_count: 0,
                    agent_preset: None,
                    title: Some("Newer".into()),
                    workspace_root: Some("/work/repo-a".into()),
                    pinned: false,
                    archived: false,
                    created_at_ms: 200,
                    updated_at_ms: 500,
                })
                .await
                .unwrap();

            sessions
                .update_session_meta(
                    "legacy-1",
                    &SessionMetaUpdate {
                        title: Some("Pinned Legacy".into()),
                        workspace_root: Some("/work/repo-a".into()),
                        pinned: Some(true),
                        archived: None,
                    },
                    300,
                )
                .await
                .unwrap();

            let ordered = sessions.list_session_headers().await.unwrap();
            assert_eq!(ordered[0].session_id, "legacy-1");
            assert!(ordered[0].pinned);
            assert_eq!(ordered[0].workspace_root.as_deref(), Some("/work/repo-a"));

            // Archiving automatically unpins.
            sessions
                .update_session_meta(
                    "legacy-1",
                    &SessionMetaUpdate {
                        title: None,
                        workspace_root: None,
                        pinned: None,
                        archived: Some(true),
                    },
                    400,
                )
                .await
                .unwrap();
            let archived = SessionPersistencePort::read_header(&sessions, "legacy-1")
                .await
                .unwrap()
                .unwrap();
            assert!(archived.archived);
            assert!(!archived.pinned);
        });
    }

    #[test]
    fn sqlite_migrates_v3_db_to_v4_idempotently_and_enforces_tenant_immutability() {
        use agistack_core::agent::session::{
            ContentBlock, MessageSource, SessionEventPayload, SessionHeader, SessionLog, SurfaceOp,
        };

        // 1. Simulate an exact v3 database (no tenant_id column, PRAGMA user_version = 3).
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA user_version = 3;
             CREATE TABLE session_headers (
                 session_id TEXT PRIMARY KEY NOT NULL,
                 format_version INTEGER NOT NULL DEFAULT 3,
                 parent_session_id TEXT,
                 inherited_event_count INTEGER NOT NULL DEFAULT 0,
                 agent_preset TEXT,
                 title TEXT,
                 workspace_root TEXT,
                 pinned INTEGER NOT NULL DEFAULT 0,
                 archived INTEGER NOT NULL DEFAULT 0,
                 created_at_ms INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );
             INSERT INTO session_headers
                 (session_id, format_version, inherited_event_count, title, created_at_ms, updated_at_ms)
             VALUES ('v3-sess', 3, 0, 'V3 Session', 100, 100);",
        )
        .unwrap();

        // 2. Run migration twice (must upgrade 3 -> 4 and be idempotent).
        schema::init_schema(&conn).unwrap();
        let ver_after_first: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver_after_first, 4);
        let idx_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_session_headers_tenant'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx_exists, 1);

        schema::init_schema(&conn).unwrap();
        let ver_after_second: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver_after_second, 4);

        let sessions = SqliteSessionStore::new(Arc::new(Mutex::new(conn)));
        futures::executor::block_on(async {
            let v3 = SessionPersistencePort::read_header(&sessions, "v3-sess")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(v3.tenant_id, "default");

            // 3. Persist tenant-a session and prove write_header cannot reassign tenant_id.
            sessions
                .write_header(&SessionHeader {
                    session_id: "sess-a".into(),
                    tenant_id: "tenant-a".into(),
                    format_version: 3,
                    parent_session_id: None,
                    inherited_event_count: 0,
                    agent_preset: None,
                    title: Some("Alpha".into()),
                    workspace_root: Some("/work/a".into()),
                    pinned: false,
                    archived: false,
                    created_at_ms: 1000,
                    updated_at_ms: 1000,
                })
                .await
                .unwrap();
            sessions
                .write_header(&SessionHeader {
                    session_id: "sess-a".into(),
                    tenant_id: "tenant-b".into(),
                    format_version: 3,
                    parent_session_id: None,
                    inherited_event_count: 0,
                    agent_preset: None,
                    title: Some("HijackAttempt".into()),
                    workspace_root: None,
                    pinned: false,
                    archived: false,
                    created_at_ms: 1000,
                    updated_at_ms: 1100,
                })
                .await
                .unwrap();
            let after_overwrite = SessionPersistencePort::read_header(&sessions, "sess-a")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                after_overwrite.tenant_id, "tenant-a",
                "session tenant_id must be immutable on conflict"
            );

            // 4. Append searchable events to tenant-a and tenant-b sessions.
            let mut log_a = SessionLog::new("sess-a");
            log_a
                .append(
                    SessionEventPayload::UserMessage {
                        message_id: "ma-1".into(),
                        content: vec![ContentBlock::Text {
                            text: "sharedkeyword secretalpha".into(),
                        }],
                        source: MessageSource::User,
                    },
                    1001,
                    Some(SurfaceOp::Append),
                    vec![],
                    "g1",
                    false,
                )
                .unwrap();
            sessions
                .append_events("sess-a", log_a.events())
                .await
                .unwrap();

            sessions
                .write_header(&SessionHeader {
                    session_id: "sess-b".into(),
                    tenant_id: "tenant-b".into(),
                    format_version: 3,
                    parent_session_id: None,
                    inherited_event_count: 0,
                    agent_preset: None,
                    title: Some("Beta".into()),
                    workspace_root: None,
                    pinned: false,
                    archived: false,
                    created_at_ms: 1002,
                    updated_at_ms: 1002,
                })
                .await
                .unwrap();
            let mut log_b = SessionLog::new("sess-b");
            log_b
                .append(
                    SessionEventPayload::UserMessage {
                        message_id: "mb-1".into(),
                        content: vec![ContentBlock::Text {
                            text: "sharedkeyword secretbeta".into(),
                        }],
                        source: MessageSource::User,
                    },
                    1003,
                    Some(SurfaceOp::Append),
                    vec![],
                    "g2",
                    false,
                )
                .unwrap();
            sessions
                .append_events("sess-b", log_b.events())
                .await
                .unwrap();

            // 5. Fork inherits parent's tenant_id atomically.
            sessions
                .fork_session("sess-a", "sess-a-fork", 1, 1005)
                .unwrap();
            let forked = SessionPersistencePort::read_header(&sessions, "sess-a-fork")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(forked.tenant_id, "tenant-a");
            assert_eq!(forked.parent_session_id.as_deref(), Some("sess-a"));

            // 6. Tenant-scoped FTS5 search strictly isolates tenant-a vs tenant-b.
            let hits_a = SessionPersistencePort::search_sessions_for_tenant(
                &sessions,
                "sharedkeyword",
                "tenant-a",
                10,
            )
            .await
            .unwrap();
            assert_eq!(hits_a.len(), 1);
            assert_eq!(hits_a[0].0, "sess-a");

            let hits_b = SessionPersistencePort::search_sessions_for_tenant(
                &sessions,
                "secretalpha",
                "tenant-b",
                10,
            )
            .await
            .unwrap();
            assert!(hits_b.is_empty());
        });
    }

    #[test]
    fn fts5_search_escapes_special_syntax_and_delete_session_gcs_orphan_segments() {
        use agistack_core::agent::session::{
            ContentBlock, MessageSource, SessionEventPayload, SessionLog, SurfaceOp,
        };
        futures::executor::block_on(async {
            let db = SqliteStore::open_in_memory().unwrap();
            let store = db.sessions();
            let mut log = SessionLog::new("sess-fts-1");
            log.append(
                SessionEventPayload::UserMessage {
                    message_id: "m1".into(),
                    content: vec![ContentBlock::Text {
                        text: "hello foo:bar (test) world".into(),
                    }],
                    source: MessageSource::User,
                },
                1000,
                Some(SurfaceOp::Append),
                vec![],
                "g1",
                false,
            )
            .unwrap();
            store
                .append_events("sess-fts-1", log.events())
                .await
                .unwrap();

            // Malformed FTS5 syntax must not raise a SQL syntax error.
            let _ = store
                .search_sessions(r#"foo:bar "unclosed OR NOT (test) *"#, 10)
                .unwrap();
            let hits = store.search_sessions("foo:bar (test)", 10).unwrap();
            assert!(!hits.is_empty());

            // Deleting the session must GC its unreferenced segments and events.
            assert!(store.delete_session("sess-fts-1").await.unwrap());
            let conn = store.conn().lock().unwrap();
            let remaining_segs: i64 = conn
                .query_row("SELECT COUNT(*) FROM session_segments", [], |r| r.get(0))
                .unwrap();
            let remaining_events: i64 = conn
                .query_row("SELECT COUNT(*) FROM segment_events", [], |r| r.get(0))
                .unwrap();
            assert_eq!(remaining_segs, 0);
            assert_eq!(remaining_events, 0);
        });
    }

    #[test]
    fn sqlite_preserves_v5_normalizes_v4_blank_tenants_sanitizes_nul_fts_and_rejects_missing_parent_fork(
    ) {
        use agistack_core::agent::session::{
            ContentBlock, MessageSource, SessionEventPayload, SessionLog, SurfaceOp,
        };

        // 1. Future user_version = 5 database must NOT be downgraded by init_schema.
        let v5_conn = Connection::open_in_memory().unwrap();
        schema::init_schema(&v5_conn).unwrap();
        v5_conn.execute_batch("PRAGMA user_version = 5;").unwrap();
        schema::init_schema(&v5_conn).unwrap();
        let ver_v5: i64 = v5_conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver_v5, 5, "init_schema must not downgrade user_version = 5");

        // 2. Existing v4 DB with blank/whitespace tenant_id rows must be normalized on init_schema
        //    so read_header and tenant-scoped FTS5 search agree.
        let v4_conn = Connection::open_in_memory().unwrap();
        schema::init_schema(&v4_conn).unwrap();
        v4_conn
            .execute_batch(
                "INSERT INTO session_headers
                     (session_id, tenant_id, format_version, inherited_event_count, created_at_ms, updated_at_ms)
                 VALUES
                     ('s-v4-empty', '', 3, 0, 100, 100),
                     ('s-v4-spaces', '   ', 3, 0, 100, 100);",
            )
            .unwrap();
        schema::init_schema(&v4_conn).unwrap();

        let t_empty: String = v4_conn
            .query_row(
                "SELECT tenant_id FROM session_headers WHERE session_id = 's-v4-empty'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let t_spaces: String = v4_conn
            .query_row(
                "SELECT tenant_id FROM session_headers WHERE session_id = 's-v4-spaces'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(t_empty, "default");
        assert_eq!(t_spaces, "default");

        let sessions = SqliteSessionStore::new(Arc::new(Mutex::new(v4_conn)));
        futures::executor::block_on(async {
            let mut log = SessionLog::new("s-v4-empty");
            log.append(
                SessionEventPayload::UserMessage {
                    message_id: "m-v4".into(),
                    content: vec![ContentBlock::Text {
                        text: "normalizedblanktenant".into(),
                    }],
                    source: MessageSource::User,
                },
                200,
                Some(SurfaceOp::Append),
                vec![],
                "g1",
                false,
            )
            .unwrap();
            sessions
                .append_events("s-v4-empty", log.events())
                .await
                .unwrap();

            let hits = sessions
                .search_sessions_for_tenant("normalizedblanktenant", "default", 10)
                .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].session_id, "s-v4-empty");

            // 3. FTS5 queries with NUL bytes must not trigger SQLite storage errors.
            assert!(sessions.search_sessions("a\0b", 10).unwrap().is_empty());
            assert!(sessions
                .search_sessions_for_tenant("a\0b", "default", 10)
                .unwrap()
                .is_empty());
            assert!(sessions.search_sessions("\0", 10).unwrap().is_empty());

            // 4. Forking a nonexistent parent session must fail closed instead of defaulting tenant.
            let fork_err = sessions
                .fork_session("does-not-exist", "orphan-child", 0, 300)
                .unwrap_err();
            assert!(fork_err.to_string().contains("missing parent session"));
            assert!(sessions.read_header("orphan-child").unwrap().is_none());
        });
    }

    #[test]
    fn create_header_if_absent_inserts_once_and_never_clobbers_existing_metadata() {
        use agistack_core::agent::session::SessionHeader;

        let make_header = |sid: &str,
                           tenant: &str,
                           title: Option<&str>,
                           preset: Option<&str>,
                           ws: Option<&str>,
                           ts: u64| {
            SessionHeader {
                session_id: sid.into(),
                tenant_id: tenant.into(),
                format_version: 3,
                parent_session_id: None,
                inherited_event_count: 0,
                agent_preset: preset.map(str::to_string),
                title: title.map(str::to_string),
                workspace_root: ws.map(str::to_string),
                pinned: false,
                archived: false,
                created_at_ms: ts,
                updated_at_ms: ts,
            }
        };

        let store = SqliteStore::open_in_memory().unwrap();
        let sessions = store.sessions();
        futures::executor::block_on(async {
            let first = make_header(
                "atomic-1",
                "tenant-a",
                Some("Original Title"),
                Some("coder"),
                Some("/ws/orig"),
                1000,
            );
            assert!(sessions.create_header_if_absent(&first).await.unwrap());

            let mut clobber = make_header(
                "atomic-1",
                "tenant-b",
                Some("Clobbered Title"),
                Some("evil-preset"),
                Some("/ws/evil"),
                2000,
            );
            clobber.pinned = true;
            clobber.archived = true;
            assert!(!sessions.create_header_if_absent(&clobber).await.unwrap());
            let persisted = SessionPersistencePort::read_header(&sessions, "atomic-1")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(persisted, first);

            // Even when optional columns are initially None, a conflicting insert
            // must never fill them in via COALESCE.
            let sparse = make_header("atomic-2", "tenant-a", None, None, None, 1000);
            assert!(sessions.create_header_if_absent(&sparse).await.unwrap());
            let fill = make_header(
                "atomic-2",
                "tenant-b",
                Some("Injected Title"),
                Some("injected-preset"),
                Some("/ws/injected"),
                2500,
            );
            assert!(!sessions.create_header_if_absent(&fill).await.unwrap());
            let sparse_after = SessionPersistencePort::read_header(&sessions, "atomic-2")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(sparse_after, sparse);
        });
    }
}
