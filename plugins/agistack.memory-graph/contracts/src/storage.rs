use agistack_core::ports::{MemoryRepository, VectorIndexPort};
use std::sync::Arc;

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
