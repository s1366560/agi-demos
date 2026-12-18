//! Serialize edits to the active provider and its credential. The durable
//! binding is the restart authority. Never publish a handle on failed storage.
use super::llm_catalog_dto::ACTIVE_BINDING_STORAGE_KEY;
use super::llm_secrets::{EndpointKey, LLM_SECRET_TENANT};
use agistack_plugin_sdk::native::{RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};

pub(super) fn active_binding(provider: &str, model: &str, base_url: &str) -> Value {
    json!({"provider":provider, "model":model, "base_url":base_url})
}

/// Only kept in native memory while persisting an update. Neither the old
/// nor the new credential is written to KV or sent to the policy module.
pub(super) struct PreviousBinding {
    binding: Option<Value>,
    credential: Option<(String, Option<String>)>,
}

impl PreviousBinding {
    pub(super) async fn persist(
        host: &ScopedHostApi,
        binding: Value,
        target: &EndpointKey,
        key: Option<&str>,
    ) -> RuntimeResult<Self> {
        host.require_execution_capability("llm:bind")?;
        let previous = host
            .storage_get(LLM_SECRET_TENANT, ACTIVE_BINDING_STORAGE_KEY)
            .await?;
        let prior = if key.is_some() {
            let slot = target.slot();
            let old = host.secret_get(LLM_SECRET_TENANT, &slot).await?;
            Some((slot, old))
        } else {
            None
        };
        host.storage_set(LLM_SECRET_TENANT, ACTIVE_BINDING_STORAGE_KEY, binding)
            .await?;
        let undo = Self {
            binding: previous,
            credential: prior,
        };
        if let Some(value) = key {
            if let Err(err) = target.save(host, value).await {
                undo.restore_binding(host).await?;
                return Err(err);
            }
        }
        Ok(undo)
    }

    async fn restore_binding(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        if let Some(previous) = &self.binding {
            host.storage_set(
                LLM_SECRET_TENANT,
                ACTIVE_BINDING_STORAGE_KEY,
                previous.clone(),
            )
            .await?;
        } else {
            host.storage_delete(LLM_SECRET_TENANT, ACTIVE_BINDING_STORAGE_KEY)
                .await?;
        }
        Ok(())
    }

    pub(super) async fn rollback(self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let restore = self.restore_binding(host).await;
        if let Some((slot, previous)) = self.credential {
            if let Some(value) = previous {
                host.secret_set(LLM_SECRET_TENANT, &slot, &value).await?;
            } else {
                host.secret_delete(LLM_SECRET_TENANT, &slot).await?;
            }
        }
        restore
    }
}
