//! `agistack-storage-sqlite`: single-file embedded SQLite storage bundle for
//! AGI Stack desktop and local headless profiles.

pub mod attachment_store;
pub mod graph_store;
pub mod journal;
pub mod memory_graph;
pub mod memory_store;
pub mod plugin_documents;
pub mod pool;
pub mod projection_checkpoint_store;
pub mod schedule_store;
pub mod schema;
mod schema_preflight;
pub mod session_store;
mod session_store_range;
mod session_store_tenant;
mod session_visibility;
pub mod spill_store;
mod sql_util;
pub mod state_store;
mod state_store_kv;
pub mod vector_index;

use std::path::{Path, PathBuf};

use agistack_core::ports::CoreResult;

use pool::SqliteDb;

pub use attachment_store::{SqliteAttachmentStore, StoredAttachment, MAX_ATTACHMENT_BYTES};
pub use graph_store::SqliteGraphStore;
pub use memory_store::SqliteMemoryStore;
pub use pool::{DEFAULT_READER_POOL_SIZE, MAX_READER_POOL_SIZE, MIN_READER_POOL_SIZE};
pub use projection_checkpoint_store::SqliteProjectionCheckpointStore;
pub use schedule_store::{SqliteScheduleStore, StoredScheduleRow};
pub use schema::{AGISTACK_APPLICATION_ID, CURRENT_SCHEMA_VERSION};
pub use session_store::{SessionSearchHit, SqliteSessionHeader, SqliteSessionStore};
pub use spill_store::SqliteSpillStore;
pub use state_store::{
    SqliteStateStore, StoredAuditRow, StoredDeliverableRow, StoredGoalRow, StoredPlanRow,
    StoredSettingRow, StoredTodosRow, StoredWorkflowRow, StoredWorkflowRunRow,
};
pub use vector_index::{SqliteVectorIndex, DEFAULT_MAX_VECTOR_CANDIDATES};

/// Single-file embedded SQLite database exposing every core storage port,
/// backed by a dedicated writer connection and bounded WAL reader pool.
#[derive(Clone)]
pub struct SqliteStore {
    db: SqliteDb,
    blobs_dir: PathBuf,
}

impl SqliteStore {
    pub fn open(path: &Path) -> CoreResult<Self> {
        let base_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::open_with_blobs_dir(path, base_dir.join("blobs"))
    }

    pub fn open_with_blobs_dir(path: &Path, blobs_dir: PathBuf) -> CoreResult<Self> {
        let db = SqliteDb::open_file(path, DEFAULT_READER_POOL_SIZE)?;
        Ok(Self { db, blobs_dir })
    }

    pub fn with_blobs_dir(mut self, blobs_dir: PathBuf) -> Self {
        self.blobs_dir = blobs_dir;
        self
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        let db = SqliteDb::open_in_memory()?;
        let blobs_dir =
            std::env::temp_dir().join(format!("agistack-mem-blobs-{}", uuid::Uuid::new_v4()));
        Ok(Self { db, blobs_dir })
    }

    /// Number of pooled read-only WAL connections (`4..=8` on file-backed DBs, `0` on `:memory:`).
    pub fn reader_pool_size(&self) -> usize {
        self.db.reader_pool_size()
    }

    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    pub fn sessions(&self) -> SqliteSessionStore {
        SqliteSessionStore::from_db(self.db.clone(), Some(self.blobs_dir.clone()))
    }

    pub fn spills(&self) -> SqliteSpillStore {
        SqliteSpillStore::from_db(self.db.clone())
    }

    pub fn memories(&self) -> SqliteMemoryStore {
        SqliteMemoryStore::from_db(self.db.clone())
    }

    pub fn vectors(&self) -> SqliteVectorIndex {
        SqliteVectorIndex::from_db(self.db.clone())
    }

    pub fn graph(&self) -> SqliteGraphStore {
        SqliteGraphStore::from_db(self.db.clone())
    }

    pub fn schedules(&self) -> SqliteScheduleStore {
        SqliteScheduleStore::from_db(self.db.clone())
    }

    pub fn attachments(&self) -> SqliteAttachmentStore {
        SqliteAttachmentStore::from_db(self.db.clone(), self.blobs_dir.clone())
    }

    pub fn state(&self) -> SqliteStateStore {
        SqliteStateStore::from_db(self.db.clone())
    }

    pub fn projection_checkpoints(&self) -> SqliteProjectionCheckpointStore {
        SqliteProjectionCheckpointStore::from_db(self.db.clone())
    }
}

#[cfg(test)]
mod blob_gc_tests;
#[cfg(test)]
mod graph_vector_tests;
#[cfg(test)]
mod lib_tests;
#[cfg(test)]
mod migration_pool_tests;
#[cfg(test)]
mod preflight_wal_tests;

#[cfg(test)]
mod plugin_document_tests;
