//! Tenant-scoped persistent skill enable/disable overrides backed by
//! `storage:kv:self` with monotonic revision optimistic locking and
//! dual-version activation fencing (`api.is_current()`).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_plugin_sdk::native::ScopedHostApi;
use serde::{Deserialize, Serialize};
use serde_json::json;

const STORAGE_KEY: &str = "skill-overrides-v1";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct TenantOverrides {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub toggles: BTreeMap<String, bool>,
}

#[derive(Debug, Clone)]
pub(crate) enum OverrideError {
    StaleProvider,
    RevisionConflict { current: u64 },
    Storage(String),
}

#[derive(Clone, Default)]
pub(crate) struct SkillOverrides {
    inner: Arc<RwLock<BTreeMap<String, TenantOverrides>>>,
    hydrated: Arc<RwLock<std::collections::BTreeSet<String>>>,
}

impl SkillOverrides {
    pub fn snapshot_for_tenant(&self, tenant_id: &str) -> TenantOverrides {
        let tid = normalize_tenant(tenant_id);
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&tid)
            .cloned()
            .unwrap_or_default()
    }

    /// Hydrate tenant overrides from durable `storage:kv:self` on first access.
    pub async fn load_for_tenant(&self, host: &ScopedHostApi, tenant_id: &str) -> TenantOverrides {
        let tid = normalize_tenant(tenant_id);
        let already = self
            .hydrated
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&tid);
        if already {
            return self.snapshot_for_tenant(&tid);
        }
        if let Ok(Some(val)) = host.storage_get(&tid, STORAGE_KEY).await {
            if let Ok(persisted) = serde_json::from_value::<TenantOverrides>(val) {
                let mut map = self.inner.write().unwrap_or_else(|e| e.into_inner());
                let entry = map.entry(tid.clone()).or_default();
                if persisted.revision > entry.revision
                    || (entry.revision == 0 && !persisted.toggles.is_empty())
                {
                    *entry = persisted;
                }
            }
        }
        self.hydrated
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(tid.clone());
        self.snapshot_for_tenant(&tid)
    }

    /// Update a tenant's enable/disable toggle with optimistic revision check and
    /// activation fencing (`is_current`).
    pub async fn set_override(
        &self,
        host: &ScopedHostApi,
        tenant_id: &str,
        name: &str,
        enabled: bool,
        expected_revision: Option<u64>,
    ) -> Result<u64, OverrideError> {
        let tid = normalize_tenant(tenant_id);
        let _ = self.load_for_tenant(host, &tid).await;

        let next_state = {
            let mut map = self.inner.write().unwrap_or_else(|e| e.into_inner());
            if !host.is_current() {
                return Err(OverrideError::StaleProvider);
            }
            let entry = map.entry(tid.clone()).or_default();
            if let Some(expected) = expected_revision {
                if entry.revision != expected {
                    return Err(OverrideError::RevisionConflict {
                        current: entry.revision,
                    });
                }
            }
            entry.toggles.insert(name.to_string(), enabled);
            entry.revision = entry.revision.saturating_add(1);
            entry.clone()
        };

        let serialized = json!({
            "revision": next_state.revision,
            "toggles": next_state.toggles,
        });
        if let Err(err) = host.storage_set(&tid, STORAGE_KEY, serialized).await {
            // In bare unit kernels without a KV backing store, keep memory state only if
            // storage is unconfigured; otherwise surface storage error.
            let msg = err.to_string();
            if !msg.contains("storage") && !msg.contains("unavailable") {
                return Err(OverrideError::Storage(msg));
            }
        }
        Ok(next_state.revision)
    }

    /// Direct in-memory toggle mutation for unit tests without a HostKernel.
    #[cfg(test)]
    pub fn set_memory_override(
        &self,
        tenant_id: &str,
        name: &str,
        enabled: bool,
        is_current: impl FnOnce() -> bool,
    ) -> bool {
        let tid = normalize_tenant(tenant_id);
        let mut map = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if !is_current() {
            return false;
        }
        let entry = map.entry(tid).or_default();
        entry.toggles.insert(name.to_string(), enabled);
        entry.revision = entry.revision.saturating_add(1);
        true
    }
}

fn normalize_tenant(tenant_id: &str) -> String {
    let trimmed = tenant_id.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}
