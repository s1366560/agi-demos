//! Storage adapters and trait bridges for `agistack-host`:
//! dynamic per-tenant memory/vector resolution (`TenantMemoryResolver`),
//! PG `spill_reservations` <-> `S3SpillStore` ledger adapter, and `StorageBundle`.

use std::sync::Arc;

use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::agent::session_lease::SessionLeasePort;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::ports::{
    CoreResult, GraphStore, MemoryRepository, ProjectionCheckpointPort, VectorIndexPort,
};
use agistack_harness::DurableInboxPort;
use agistack_storage_pg::{
    PgSpillReservation, PgSpillReservationStore, PgSpillReserveOutcome, PgStore,
};
use agistack_storage_s3::{SpillReservation, SpillReservationLedger, SpillReservationOutcome};
use async_trait::async_trait;

/// Per-request dynamic resolver for [`MemoryRepository`] and [`VectorIndexPort`].
///
/// In Cloud PostgreSQL mode, each request resolves a tenant-scoped `PgMemoryStore`
/// (eliminating hardcoded `"default"` tenant bindings and hardcoded SQLite vectors).
pub trait TenantMemoryResolver: Send + Sync {
    fn memories_for_tenant(&self, tenant_id: &str) -> Arc<dyn MemoryRepository>;
    fn vectors_for_tenant(&self, tenant_id: &str) -> Option<Arc<dyn VectorIndexPort>>;
    fn superadmin_memories(&self) -> Arc<dyn MemoryRepository>;
}

/// Static single-backend resolver for SQLite / Desktop / Headless / test deployments.
pub struct StaticTenantMemoryResolver {
    memories: Arc<dyn MemoryRepository>,
    vectors: Option<Arc<dyn VectorIndexPort>>,
}

impl StaticTenantMemoryResolver {
    pub fn new(
        memories: Arc<dyn MemoryRepository>,
        vectors: Option<Arc<dyn VectorIndexPort>>,
    ) -> Self {
        Self { memories, vectors }
    }
}

impl TenantMemoryResolver for StaticTenantMemoryResolver {
    fn memories_for_tenant(&self, _tenant_id: &str) -> Arc<dyn MemoryRepository> {
        Arc::clone(&self.memories)
    }

    fn vectors_for_tenant(&self, _tenant_id: &str) -> Option<Arc<dyn VectorIndexPort>> {
        self.vectors.clone()
    }

    fn superadmin_memories(&self) -> Arc<dyn MemoryRepository> {
        Arc::clone(&self.memories)
    }
}

/// Dynamic multi-tenant PostgreSQL resolver wiring each tenant to its own isolated
/// `PgMemoryStore` (`MemoryRepository` + `VectorIndexPort`).
pub struct PgTenantMemoryResolver {
    pg: PgStore,
}

impl PgTenantMemoryResolver {
    pub fn new(pg: PgStore) -> Self {
        Self { pg }
    }
}

impl TenantMemoryResolver for PgTenantMemoryResolver {
    fn memories_for_tenant(&self, tenant_id: &str) -> Arc<dyn MemoryRepository> {
        Arc::new(self.pg.memories(tenant_id))
    }

    fn vectors_for_tenant(&self, tenant_id: &str) -> Option<Arc<dyn VectorIndexPort>> {
        Some(Arc::new(self.pg.memories(tenant_id)))
    }

    fn superadmin_memories(&self) -> Arc<dyn MemoryRepository> {
        Arc::new(self.pg.multi_tenant_memories())
    }
}

/// Bridge adapting `agistack-storage-pg`'s [`PgSpillReservationStore`] into
/// `agistack-storage-s3`'s [`SpillReservationLedger`] without cross-crate coupling.
pub struct PgSpillReservationAdapter {
    inner: PgSpillReservationStore,
}

impl PgSpillReservationAdapter {
    pub fn new(inner: PgSpillReservationStore) -> Self {
        Self { inner }
    }
}

fn to_pg_reservation(r: &SpillReservation) -> PgSpillReservation {
    PgSpillReservation {
        tenant_id: r.tenant_id.clone(),
        project_id: r.project_id.clone(),
        session_id: r.session_id.clone(),
        spill_id: r.spill_id.clone(),
        object_key: r.object_key.clone(),
        byte_len: r.byte_len,
        sha256_hex: r.sha256_hex.clone(),
        created_at_ms: r.created_at_ms,
    }
}

fn from_pg_reservation(r: PgSpillReservation) -> SpillReservation {
    SpillReservation {
        tenant_id: r.tenant_id,
        project_id: r.project_id,
        session_id: r.session_id,
        spill_id: r.spill_id,
        object_key: r.object_key,
        byte_len: r.byte_len,
        sha256_hex: r.sha256_hex,
        created_at_ms: r.created_at_ms,
    }
}

#[async_trait]
impl SpillReservationLedger for PgSpillReservationAdapter {
    async fn reserve(&self, rec: &SpillReservation) -> CoreResult<SpillReservationOutcome> {
        let pg_rec = to_pg_reservation(rec);
        Ok(match self.inner.reserve(&pg_rec).await? {
            PgSpillReserveOutcome::Reserved => SpillReservationOutcome::Reserved,
            PgSpillReserveOutcome::AlreadyExists(existing) => {
                SpillReservationOutcome::AlreadyExists(from_pg_reservation(existing))
            }
            PgSpillReserveOutcome::Conflict => SpillReservationOutcome::Conflict,
        })
    }

    async fn lookup(
        &self,
        tenant_id: &str,
        project_id: &str,
        session_id: &str,
        spill_id: &str,
    ) -> CoreResult<Option<SpillReservation>> {
        Ok(self
            .inner
            .lookup(tenant_id, project_id, session_id, spill_id)
            .await?
            .map(from_pg_reservation))
    }

    async fn delete(
        &self,
        tenant_id: &str,
        project_id: &str,
        session_id: &str,
        spill_id: &str,
    ) -> CoreResult<bool> {
        self.inner
            .delete(tenant_id, project_id, session_id, spill_id)
            .await
    }

    async fn delete_for_session(
        &self,
        tenant_id: &str,
        project_id: &str,
        session_id: &str,
    ) -> CoreResult<Vec<String>> {
        self.inner
            .delete_for_session(tenant_id, project_id, session_id)
            .await
    }
}

pub struct StorageBundle {
    pub sessions: Arc<dyn SessionPersistencePort>,
    pub session_leases: Option<Arc<dyn SessionLeasePort>>,
    pub memories: Arc<dyn MemoryRepository>,
    pub memory_resolver: Arc<dyn TenantMemoryResolver>,
    pub graph: Arc<dyn GraphStore>,
    pub vectors: Option<Arc<dyn VectorIndexPort>>,
    pub spills: Arc<dyn SpillStorePort>,
    pub projection_checkpoints: Option<Arc<dyn ProjectionCheckpointPort>>,
    pub durable_inbox: Option<Arc<dyn DurableInboxPort>>,
}
