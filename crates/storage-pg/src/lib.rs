//! `agistack-storage-pg`: multi-tenant PostgreSQL storage layer with composite
//! `(tenant_id, project_id, session_id)` isolation, distributed session lease fencing,
//! projection checkpoints, standalone vector index, and spill reservation coordination.

pub mod checkpoint_store;
pub mod client_state;
pub mod cloud_shared;
pub mod durable_inbox;
pub mod graph_store;
pub mod identity_store;
mod identity_store_keys;
pub mod journal;
pub mod memory_store;
pub mod plugin_documents;
pub mod plugin_registry;
pub mod scoped_kv;
pub mod secret_store;
pub mod session_document;
pub mod session_store;
mod session_store_leases;
mod session_store_ops;
mod session_visibility;
pub mod spill_reservations;
mod sql_util;
pub mod tunnel_broker;

use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use std::str::FromStr;

pub use checkpoint_store::PgProjectionCheckpointStore;
pub use client_state::{PgAssetTicketRow, PgAssetTicketStore, PgUiLeaseRow, PgUiLeaseStore};
pub use cloud_shared::{
    PgAttachmentMetadataStore, PgAuditStore, PgWsTicketStore, StoredPgAttachment, StoredPgAuditRow,
};
pub use durable_inbox::{PgDurableInboxStore, StoredPgDurableInboxRow};
pub use graph_store::PgGraphStore;
pub use identity_store::{
    PgApiKeyRow, PgIdentityStore, PgMembershipRow, PgNewApiKey, PgNewDeviceToken, PgTenantRow,
    PgUserRow, TOKEN_KIND_API_KEY, TOKEN_KIND_DEVICE,
};
pub use memory_store::{PgMemoryStore, DEFAULT_MAX_VECTOR_CANDIDATES};
pub use plugin_registry::{
    PgPluginRegistryStore, PgPluginSyncBroker, PluginSyncHintEnvelope, PluginSyncHintKind,
    MIN_PLUGIN_REGISTRY_MIGRATION_VERSION, PLUGIN_SYNC_NOTIFY_CHANNEL,
};
pub use scoped_kv::PgScopedStorage;
pub use secret_store::PgSecretStore;
pub use session_store::{PgSessionLease, PgSessionSearchHit, PgSessionStore};
pub use spill_reservations::{PgSpillReservation, PgSpillReservationStore, PgSpillReserveOutcome};
pub use tunnel_broker::{
    PgDeviceTunnelBroker, TunnelBrokerEnvelope, DEVICE_TUNNEL_NOTIFY_CHANNEL,
    MAX_PG_NOTIFY_PAYLOAD_BYTES,
};

/// Default bounded connect / pool acquisition timeout for [`PgStore::connect`].
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default general query pool size for production Cloud PostgreSQL deployments.
pub const DEFAULT_PG_MAX_CONNECTIONS: u32 = 48;
/// Default dedicated connection pool size reserved strictly for session lease heartbeats.
pub const DEFAULT_PG_LEASE_POOL_CONNECTIONS: u32 = 6;

/// Pool tuning configuration supporting separate query and lease-heartbeat pools.
#[derive(Debug, Clone)]
pub struct PgPoolConfig {
    pub max_connections: u32,
    pub lease_max_connections: u32,
    pub acquire_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_lifetime: Duration,
    pub statement_timeout_ms: Option<u64>,
}

impl Default for PgPoolConfig {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_PG_MAX_CONNECTIONS,
            lease_max_connections: DEFAULT_PG_LEASE_POOL_CONNECTIONS,
            acquire_timeout: DEFAULT_CONNECT_TIMEOUT,
            idle_timeout: Duration::from_secs(300),
            max_lifetime: Duration::from_secs(1800),
            statement_timeout_ms: Some(30_000),
        }
    }
}

/// Static SQL for migration `0001` (clean 15-table initial Postgres schema).
pub const INITIAL_SCHEMA_SQL: &str = include_str!("../migrations/0001_initial_schema.sql");

/// Static SQL for migration `0002` (tenant isolation, projection checkpoints, memory vectors).
pub const MIGRATION_0002_SQL: &str =
    include_str!("../migrations/0002_tenant_isolation_and_checkpoints.sql");

/// Static SQL for migration `0013` (multi-replica identity keys, encrypted secrets, asset tickets, and UI leases).
pub const MIGRATION_0013_SQL: &str =
    include_str!("../migrations/0013_cloud_multi_replica_state.sql");

/// Static SQL for migration `0016` (RFC 0001 Phase 1B Cloud multi-replica plugin registry).
pub const MIGRATION_0016_SQL: &str = include_str!("../migrations/0016_cloud_plugin_registry.sql");

/// Connection handle to the AGI Stack PostgreSQL database.
#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
    lease_pool: PgPool,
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
            .idle_timeout(Duration::from_secs(300))
            .max_lifetime(Duration::from_secs(1800))
            .connect(database_url)
            .await
            .map_err(|e| CoreError::Storage(format!("connect postgres: {e}")))?;
        Ok(Self {
            lease_pool: pool.clone(),
            pool,
        })
    }

    /// Connect to PostgreSQL with separate general-query and dedicated lease-heartbeat pools.
    pub async fn connect_with_pool_config(
        database_url: &str,
        cfg: &PgPoolConfig,
    ) -> CoreResult<Self> {
        let mut opts = PgConnectOptions::from_str(database_url)
            .map_err(|e| CoreError::Storage(format!("parse postgres url: {e}")))?;
        if let Some(ms) = cfg.statement_timeout_ms.filter(|&v| v > 0) {
            opts = opts.options([("statement_timeout", ms.to_string())]);
        }
        let pool = PgPoolOptions::new()
            .max_connections(cfg.max_connections.max(2))
            .acquire_timeout(cfg.acquire_timeout)
            .idle_timeout(cfg.idle_timeout)
            .max_lifetime(cfg.max_lifetime)
            .connect_with(opts.clone())
            .await
            .map_err(|e| CoreError::Storage(format!("connect postgres: {e}")))?;
        let lease_pool = PgPoolOptions::new()
            .max_connections(cfg.lease_max_connections.max(2))
            .acquire_timeout(cfg.acquire_timeout)
            .idle_timeout(cfg.idle_timeout)
            .max_lifetime(cfg.max_lifetime)
            .connect_with(opts)
            .await
            .map_err(|e| CoreError::Storage(format!("connect postgres lease pool: {e}")))?;
        Ok(Self { pool, lease_pool })
    }

    /// Create a lazy pool handle without opening a TCP connection immediately.
    pub fn connect_lazy(database_url: &str) -> CoreResult<Self> {
        let pool = PgPoolOptions::new()
            .connect_lazy(database_url)
            .map_err(|e| CoreError::Storage(format!("lazy connect postgres: {e}")))?;
        Ok(Self {
            lease_pool: pool.clone(),
            pool,
        })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self {
            lease_pool: pool.clone(),
            pool,
        }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn lease_pool(&self) -> &PgPool {
        &self.lease_pool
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

    /// Lightweight connectivity probe (`SELECT 1`) for readiness checks.
    pub async fn check_health(&self) -> CoreResult<()> {
        let _: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg health check: {e}")))?;
        Ok(())
    }

    /// Fast schema-presence check (`SELECT 1 FROM _sqlx_migrations LIMIT 1`) used when
    /// serving pods boot with `AGISTACK_SKIP_AUTO_MIGRATE=1`.
    pub async fn verify_migrations_present(&self) -> CoreResult<()> {
        let _: i32 = sqlx::query_scalar("SELECT 1 FROM _sqlx_migrations LIMIT 1")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg verify migrations present: {e}")))?;
        Ok(())
    }

    /// Strict schema-version readiness check ensuring at least `min_version` has been
    /// applied successfully in `_sqlx_migrations` (RFC 0001 Phase 1B).
    pub async fn verify_min_migration_version(&self, min_version: i64) -> CoreResult<i64> {
        let applied: Option<i64> =
            sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success = TRUE")
                .fetch_one(&self.pool)
                .await
                .map_err(|e| CoreError::Storage(format!("pg verify min migration version: {e}")))?;
        match applied {
            Some(version) if version >= min_version => Ok(version),
            Some(version) => Err(CoreError::Storage(format!(
                "pg schema version {version} is below required minimum {min_version}; run `agistack-host migrate`"
            ))),
            None => Err(CoreError::Storage(format!(
                "pg _sqlx_migrations has no successful migrations (required >= {min_version}); run `agistack-host migrate`"
            ))),
        }
    }

    /// Fixed-tenant session persistence + lease store scoped to `(tenant_id, project_id)`.
    pub fn sessions(&self, tenant_id: &str, project_id: &str) -> PgSessionStore {
        PgSessionStore::new(self.pool.clone(), tenant_id, project_id)
            .with_lease_pool(self.lease_pool.clone())
    }

    /// Dynamic multi-tenant session persistence + lease store scoped to `project_id`.
    pub fn multi_tenant_sessions(&self, project_id: &str) -> PgSessionStore {
        PgSessionStore::multi_tenant(self.pool.clone(), project_id)
            .with_lease_pool(self.lease_pool.clone())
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

    /// Durable PostgreSQL write-ahead pending inbox store scoped to `project_id`.
    pub fn durable_inbox(&self, project_id: &str) -> PgDurableInboxStore {
        PgDurableInboxStore::new(self.pool.clone(), project_id)
    }

    /// Multi-replica atomic single-use WebSocket/SSE ticket store.
    pub fn ws_tickets(&self) -> PgWsTicketStore {
        PgWsTicketStore::new(self.pool.clone())
    }

    /// Multi-replica tenant-and-plugin-isolated [`agistack_runtime::ScopedStoragePort`].
    pub fn scoped_storage(&self) -> PgScopedStorage {
        PgScopedStorage::new(self.pool.clone())
    }

    /// Multi-replica encrypted plugin secret ciphertext store (`plugin_encrypted_secrets`).
    pub fn secret_store(&self) -> PgSecretStore {
        PgSecretStore::new(self.pool.clone())
    }

    /// Multi-tenant PostgreSQL knowledge graph store scoped to `tenant_id`.
    pub fn graph_store(&self, tenant_id: &str) -> PgGraphStore {
        PgGraphStore::new(self.pool.clone(), tenant_id)
    }

    /// Multi-replica browser ES module client asset ticket store (`client_asset_tickets`).
    pub fn asset_tickets(&self) -> PgAssetTicketStore {
        PgAssetTicketStore::new(self.pool.clone())
    }

    /// Multi-replica UI panel/session lease store scoped to `project_id` (`client_ui_leases`).
    pub fn ui_leases(&self, project_id: &str) -> PgUiLeaseStore {
        PgUiLeaseStore::new(self.pool.clone(), project_id)
    }

    /// Multi-replica PostgreSQL attachment metadata store scoped to `project_id`.
    pub fn attachments(&self, project_id: &str) -> PgAttachmentMetadataStore {
        PgAttachmentMetadataStore::new(self.pool.clone(), project_id)
    }

    /// Multi-replica PostgreSQL runtime audit log store scoped to `project_id`.
    pub fn audit_store(&self, project_id: &str) -> PgAuditStore {
        PgAuditStore::new(self.pool.clone(), project_id)
    }

    /// Multi-replica PostgreSQL identity, membership, and API key store.
    pub fn identity_store(&self) -> PgIdentityStore {
        PgIdentityStore::new(self.pool.clone())
    }

    /// Cross-replica PostgreSQL `LISTEN`/`NOTIFY` device tunnel broker.
    pub fn tunnel_broker(&self, replica_id: impl Into<String>) -> PgDeviceTunnelBroker {
        PgDeviceTunnelBroker::new(self.pool.clone(), replica_id)
    }

    /// Authoritative Cloud multi-replica plugin registry scoped to `(project_id, profile_name)`.
    pub fn plugin_registry(
        &self,
        project_id: &str,
        profile_name: &str,
        s3_key_prefix: Option<&str>,
    ) -> CoreResult<PgPluginRegistryStore> {
        PgPluginRegistryStore::new(self.pool.clone(), project_id, profile_name, s3_key_prefix)
    }

    /// Cross-replica PostgreSQL `LISTEN`/`NOTIFY` hint-only plugin sync broker.
    pub fn plugin_sync_broker(&self, replica_id: impl Into<String>) -> PgPluginSyncBroker {
        PgPluginSyncBroker::new(self.pool.clone(), replica_id)
    }
}

#[cfg(test)]
mod unit_tests;
