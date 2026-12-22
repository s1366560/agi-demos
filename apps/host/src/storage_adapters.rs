//! Storage adapters and trait bridges for `agistack-host`:
//! dynamic per-tenant memory/vector resolution (`TenantMemoryResolver`),
//! PG `spill_reservations` <-> `S3SpillStore` ledger adapter, and `StorageBundle`.

use std::sync::Arc;

use agistack_api::ws_ticket::WsTicketBackend;
use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::agent::session_lease::SessionLeasePort;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::ports::{
    CoreError, CoreResult, GraphStore, MemoryRepository, ProjectionCheckpointPort, VectorIndexPort,
};
pub use agistack_guest_adapters::SessionDocuments;
use agistack_harness::{
    AttachmentMeta, AttachmentStorePort, AuditEntry, AuditPersistencePort, DurableInboxEntry,
    DurableInboxPort,
};
use agistack_llm::ImageBlobResolver;
use agistack_runtime::{PrincipalContext, ScopedStoragePort};
use agistack_storage_pg::{
    PgAttachmentMetadataStore, PgAuditStore, PgDurableInboxStore, PgSpillReservation,
    PgSpillReservationStore, PgSpillReserveOutcome, PgStore, PgWsTicketStore, StoredPgAttachment,
    StoredPgAuditRow,
};
use agistack_storage_s3::{
    S3AttachmentBlobStore, SpillReservation, SpillReservationLedger, SpillReservationOutcome,
};
use async_trait::async_trait;
use base64::Engine;

pub use agistack_memory_graph_contracts::storage::{
    StaticTenantMemoryResolver, TenantMemoryResolver,
};

/// Execute an async PostgreSQL/S3 future from synchronous port traits cleanly without
/// stalling Tokio multi-thread workers or panicking on current-thread test runtimes.
pub(crate) fn block_on_cloud_io<F, T>(fut: F) -> T
where
    F: std::future::Future<Output = T> + Send,
    T: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| handle.block_on(fut))
        }
        Ok(handle) => std::thread::scope(|scope| {
            scope
                .spawn(move || handle.block_on(fut))
                .join()
                .expect("cloud io bridge thread panicked")
        }),
        Err(_) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build ephemeral cloud io runtime");
            rt.block_on(fut)
        }
    }
}

/// Bridges PostgreSQL [`PgWsTicketStore`] into [`WsTicketBackend`] for cross-replica WS/SSE tickets.
#[derive(Clone)]
pub struct PgWsTicketBackend {
    store: PgWsTicketStore,
}

impl PgWsTicketBackend {
    pub fn new(store: PgWsTicketStore) -> Self {
        Self { store }
    }
}

impl WsTicketBackend for PgWsTicketBackend {
    fn store_ticket(
        &self,
        ticket_hash: &str,
        principal: &PrincipalContext,
        expires_at_ms: i64,
    ) -> Result<(), String> {
        let store = self.store.clone();
        let hash = ticket_hash.to_string();
        let principal_json = serde_json::to_value(principal)
            .map_err(|e| format!("serialize ws ticket principal: {e}"))?;
        block_on_cloud_io(async move {
            store
                .insert(&hash, &principal_json, expires_at_ms)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn consume_ticket(&self, ticket_hash: &str, now_ms: i64) -> Option<PrincipalContext> {
        let store = self.store.clone();
        let hash = ticket_hash.to_string();
        let val =
            block_on_cloud_io(async move { store.consume(&hash, now_ms).await.ok().flatten() })?;
        serde_json::from_value(val).ok()
    }
}

/// Bridges S3 content-addressed blobs + PostgreSQL metadata into both
/// [`AttachmentStorePort`] and [`ImageBlobResolver`] for Cloud PG+S3 mode.
#[derive(Clone)]
pub struct PgS3AttachmentAdapter {
    meta: PgAttachmentMetadataStore,
    blobs: S3AttachmentBlobStore,
}

impl PgS3AttachmentAdapter {
    pub fn new(meta: PgAttachmentMetadataStore, blobs: S3AttachmentBlobStore) -> Self {
        Self { meta, blobs }
    }

    fn to_meta(a: StoredPgAttachment) -> AttachmentMeta {
        AttachmentMeta {
            id: a.id,
            session_id: a.session_id,
            filename: a.filename,
            mime_type: a.mime_type,
            byte_size: a.byte_size,
            sha256: a.sha256,
            created_at_ms: a.created_at_ms,
        }
    }
}

fn sanitize_cloud_filename(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("attachment.bin")
        .trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .take(160)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "attachment.bin".to_string()
    } else {
        cleaned
    }
}

impl AttachmentStorePort for PgS3AttachmentAdapter {
    fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> CoreResult<AttachmentMeta> {
        let meta_store = self.meta.clone();
        let blob_store = self.blobs.clone();
        let session_id = session_id.to_string();
        let safe_name = sanitize_cloud_filename(filename);
        let mime = if mime_type.trim().is_empty() {
            "application/octet-stream".to_string()
        } else {
            mime_type.trim().to_string()
        };
        let owned = bytes.to_vec();
        let byte_size = owned.len() as u64;
        let created_at_ms = chrono::Utc::now().timestamp_millis();
        block_on_cloud_io(async move {
            let (sha256, object_key) = blob_store.put_blob(&owned, &mime).await?;
            let record = StoredPgAttachment {
                id: format!("att-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]),
                session_id,
                filename: safe_name,
                mime_type: mime,
                byte_size,
                sha256,
                object_key,
                created_at_ms,
            };
            meta_store.insert(&record).await?;
            Ok(Self::to_meta(record))
        })
    }

    fn get_meta(&self, id: &str) -> CoreResult<Option<AttachmentMeta>> {
        let meta_store = self.meta.clone();
        let id = id.to_string();
        block_on_cloud_io(async move { Ok(meta_store.get_meta(&id).await?.map(Self::to_meta)) })
    }

    fn read_bytes(&self, id: &str) -> CoreResult<Option<(AttachmentMeta, Vec<u8>)>> {
        let meta_store = self.meta.clone();
        let blob_store = self.blobs.clone();
        let id = id.to_string();
        block_on_cloud_io(async move {
            let Some(meta) = meta_store.get_meta(&id).await? else {
                return Ok(None);
            };
            let Some(bytes) = blob_store.get_blob(&meta.object_key).await? else {
                return Err(CoreError::Storage(format!(
                    "S3 attachment blob missing for key '{}'",
                    meta.object_key
                )));
            };
            Ok(Some((Self::to_meta(meta), bytes)))
        })
    }

    fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<AttachmentMeta>> {
        let meta_store = self.meta.clone();
        let session_id = session_id.to_string();
        block_on_cloud_io(async move {
            Ok(meta_store
                .list_for_session(&session_id)
                .await?
                .into_iter()
                .map(Self::to_meta)
                .collect())
        })
    }

    fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool> {
        let meta_store = self.meta.clone();
        let session_id = session_id.to_string();
        let media_id = media_id.to_string();
        block_on_cloud_io(
            async move { meta_store.exists_for_session(&session_id, &media_id).await },
        )
    }
}

impl ImageBlobResolver for PgS3AttachmentAdapter {
    fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
        let Some((meta, bytes)) = self.read_bytes(media_id)? else {
            return Ok(None);
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(Some((meta.mime_type, encoded)))
    }
}

/// Bridges PostgreSQL [`PgAuditStore`] into [`AuditPersistencePort`] for multi-replica Cloud mode.
#[derive(Clone)]
pub struct PgAuditAdapter {
    store: PgAuditStore,
}

impl PgAuditAdapter {
    pub fn new(store: PgAuditStore) -> Self {
        Self { store }
    }
}

impl AuditPersistencePort for PgAuditAdapter {
    fn save_audit_entry(&self, entry: &AuditEntry) -> CoreResult<()> {
        let store = self.store.clone();
        let row = StoredPgAuditRow {
            id: entry.id.clone(),
            kind: entry.kind.clone(),
            session_id: entry.session_id.clone(),
            agent_id: (!entry.agent_id.is_empty()).then(|| entry.agent_id.clone()),
            tool_name: (!entry.tool_name.is_empty()).then(|| entry.tool_name.clone()),
            verdict: entry.verdict.clone(),
            rationale: entry.rationale.clone(),
            latency_ms: entry.latency_ms,
            payload_json: entry.payload.clone(),
            created_at_ms: entry.created_at_ms,
        };
        block_on_cloud_io(async move { store.insert(&row).await })
    }

    fn load_audit_entries(&self, limit: usize) -> CoreResult<Vec<AuditEntry>> {
        let store = self.store.clone();
        block_on_cloud_io(async move {
            Ok(store
                .list_recent(limit)
                .await?
                .into_iter()
                .map(|r| AuditEntry {
                    id: r.id,
                    kind: r.kind,
                    session_id: r.session_id,
                    agent_id: r.agent_id.unwrap_or_default(),
                    tool_name: r.tool_name.unwrap_or_default(),
                    verdict: r.verdict,
                    rationale: r.rationale,
                    latency_ms: r.latency_ms,
                    payload: r.payload_json,
                    created_at_ms: r.created_at_ms,
                })
                .collect())
        })
    }
}

/// Bridges PostgreSQL [`PgDurableInboxStore`] into [`DurableInboxPort`] for Cloud PG+S3 mode.
#[derive(Clone)]
pub struct PgDurableInboxAdapter {
    inner: PgDurableInboxStore,
}

impl PgDurableInboxAdapter {
    pub fn new(inner: PgDurableInboxStore) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl DurableInboxPort for PgDurableInboxAdapter {
    async fn put(&self, entry: &DurableInboxEntry) -> CoreResult<()> {
        let payload = serde_json::to_value(entry).map_err(|e| {
            agistack_core::ports::CoreError::Storage(format!(
                "serialize pg durable inbox entry: {e}"
            ))
        })?;
        self.inner
            .put(
                &entry.key,
                &entry.session_id,
                &entry.tenant_id,
                &payload,
                entry.created_at_ms as i64,
            )
            .await
    }

    async fn delete(&self, key: &str) -> CoreResult<bool> {
        self.inner.delete(key).await
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<()> {
        self.inner.delete_session(session_id).await
    }

    async fn list_all(&self) -> CoreResult<Vec<DurableInboxEntry>> {
        let rows = self.inner.list_all().await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            match serde_json::from_value::<DurableInboxEntry>(row.payload_json) {
                Ok(entry) => out.push(entry),
                Err(err) => {
                    tracing::warn!(
                        key = %row.entry_key,
                        error = %err,
                        "skipping corrupt pg durable inbox WAL row during recovery"
                    );
                }
            }
        }
        Ok(out)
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
    pub plugin_documents: Arc<dyn agistack_core::ports::session_document::SessionDocumentStore>,
    pub session_documents: Option<SessionDocuments>,
    pub sessions: Arc<dyn SessionPersistencePort>,
    pub session_leases: Option<Arc<dyn SessionLeasePort>>,
    pub memories: Arc<dyn MemoryRepository>,
    pub memory_resolver: Arc<dyn TenantMemoryResolver>,
    pub graph: Arc<dyn GraphStore>,
    pub vectors: Option<Arc<dyn VectorIndexPort>>,
    pub spills: Arc<dyn SpillStorePort>,
    pub projection_checkpoints: Option<Arc<dyn ProjectionCheckpointPort>>,
    pub durable_inbox: Option<Arc<dyn DurableInboxPort>>,
    pub scoped_storage: Option<Arc<dyn ScopedStoragePort>>,
    pub attachments: Option<Arc<dyn AttachmentStorePort>>,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub audit_persistence: Option<Arc<dyn AuditPersistencePort>>,
    pub ws_ticket_backend: Option<Arc<dyn WsTicketBackend>>,
    pub asset_ticket_backend: Option<Arc<dyn agistack_api::client_tickets::AssetTicketBackend>>,
    pub ui_lease_backend: Option<Arc<dyn agistack_plugins::UiLeaseBackend>>,
    pub tunnel_relay: Option<Arc<dyn agistack_guest_adapters::DeviceTunnelRelayPort>>,
    pub readiness_check: Option<Arc<dyn agistack_api::state::ReadinessCheck>>,
}
