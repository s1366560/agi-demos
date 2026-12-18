//! `agistack-storage-pg`: multi-tenant PostgreSQL storage layer with composite
//! `(tenant_id, project_id, session_id)` isolation, distributed session lease fencing,
//! projection checkpoints, standalone vector index, and spill reservation coordination.

pub mod checkpoint_store;
pub mod journal;
pub mod memory_store;
pub mod plugin_documents;
pub mod session_document;
pub mod session_store;
mod session_store_leases;
mod session_store_ops;
mod session_visibility;
pub mod spill_reservations;
mod sql_util;

use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

pub use checkpoint_store::PgProjectionCheckpointStore;
pub use memory_store::{PgMemoryStore, DEFAULT_MAX_VECTOR_CANDIDATES};
pub use session_store::{PgSessionLease, PgSessionSearchHit, PgSessionStore};
pub use spill_reservations::{PgSpillReservation, PgSpillReservationStore, PgSpillReserveOutcome};

/// Default bounded connect / pool acquisition timeout for [`PgStore::connect`].
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Static SQL for migration `0001` (clean 15-table initial Postgres schema).
pub const INITIAL_SCHEMA_SQL: &str = include_str!("../migrations/0001_initial_schema.sql");

/// Static SQL for migration `0002` (tenant isolation, projection checkpoints, memory vectors).
pub const MIGRATION_0002_SQL: &str =
    include_str!("../migrations/0002_tenant_isolation_and_checkpoints.sql");

/// Connection handle to the AGI Stack PostgreSQL database.
#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
}

impl PgStore {
    pub async fn connect(database_url: &str, max_connections: u32) -> CoreResult<Self> {
        Self::connect_with_timeout(database_url, max_connections, DEFAULT_CONNECT_TIMEOUT).await
    }

    /// Connect to PostgreSQL with an explicit bounded pool acquisition timeout.
    pub async fn connect_with_timeout(
        database_url: &str,
        max_connections: u32,
        acquire_timeout: Duration,
    ) -> CoreResult<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(max_connections.max(2))
            .acquire_timeout(acquire_timeout)
            .connect(database_url)
            .await
            .map_err(|e| CoreError::Storage(format!("connect postgres: {e}")))?;
        Ok(Self { pool })
    }

    /// Create a lazy pool handle without opening a TCP connection immediately.
    pub fn connect_lazy(database_url: &str) -> CoreResult<Self> {
        let pool = PgPoolOptions::new()
            .connect_lazy(database_url)
            .map_err(|e| CoreError::Storage(format!("lazy connect postgres: {e}")))?;
        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Run embedded SQLx migrations, including one-time journal due-time repairs,
    /// before resolving legacy session ownership.
    pub async fn migrate(&self) -> CoreResult<()> {
        sqlx::migrate!("./migrations")
            .run(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("run pg migrations: {e}")))?;
        session_visibility::migrate(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("migrate session visibility: {e}")))
    }

    /// Fixed-tenant session persistence + lease store scoped to `(tenant_id, project_id)`.
    pub fn sessions(&self, tenant_id: &str, project_id: &str) -> PgSessionStore {
        PgSessionStore::new(self.pool.clone(), tenant_id, project_id)
    }

    /// Dynamic multi-tenant session persistence + lease store scoped to `project_id`.
    pub fn multi_tenant_sessions(&self, project_id: &str) -> PgSessionStore {
        PgSessionStore::multi_tenant(self.pool.clone(), project_id)
    }

    /// Fixed-tenant memory + vector store scoped to `tenant_id`.
    pub fn memories(&self, tenant_id: &str) -> PgMemoryStore {
        PgMemoryStore::new(self.pool.clone(), tenant_id)
    }

    /// Cross-tenant memory + vector store for platform superadmin queries.
    pub fn multi_tenant_memories(&self) -> PgMemoryStore {
        PgMemoryStore::multi_tenant(self.pool.clone())
    }

    /// Fixed-tenant projection checkpoint store scoped to `(tenant_id, project_id)`.
    pub fn projection_checkpoints(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> PgProjectionCheckpointStore {
        PgProjectionCheckpointStore::new(self.pool.clone(), tenant_id, project_id)
    }

    /// Dynamic multi-tenant projection checkpoint store scoped to `project_id`.
    pub fn multi_tenant_projection_checkpoints(
        &self,
        project_id: &str,
    ) -> PgProjectionCheckpointStore {
        PgProjectionCheckpointStore::multi_tenant(self.pool.clone(), project_id)
    }

    /// Durable `spill_reservations` ledger coordinating S3 spill writes & deletes.
    pub fn spill_reservations(&self) -> PgSpillReservationStore {
        PgSpillReservationStore::new(self.pool.clone())
    }
}

#[cfg(test)]
mod unit_tests;
