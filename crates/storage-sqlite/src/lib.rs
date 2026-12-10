//! `agistack-storage-sqlite`: single-file embedded SQLite storage bundle for
//! AGI Stack desktop and local headless profiles.

pub mod attachment_store;
pub mod memory_graph;
pub mod schedule_store;
pub mod schema;
pub mod session_store;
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

        let sessions = SqliteSessionStore::new(Arc::new(Mutex::new(conn)));
        futures::executor::block_on(async {
            let legacy = SessionPersistencePort::read_header(&sessions, "legacy-1")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(legacy.title.as_deref(), Some("Legacy"));
            assert_eq!(legacy.workspace_root, None);
            assert!(!legacy.pinned);
            assert!(!legacy.archived);

            // 2. Write another header with workspace_root and pin legacy-1.
            sessions
                .write_header(&SessionHeader {
                    session_id: "new-2".into(),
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
}
