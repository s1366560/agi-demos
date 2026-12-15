//! In-memory [`ProjectionCheckpointPort`] adapter (wasm32-clean).

use std::collections::BTreeMap;
use std::sync::Mutex;

use agistack_core::agent::projections::ProjectionCheckpoint;
use agistack_core::ports::{CoreError, CoreResult, ProjectionCheckpointPort};
use async_trait::async_trait;

#[derive(Debug, Default)]
pub struct InMemoryProjectionCheckpointStore {
    rows: Mutex<BTreeMap<String, ProjectionCheckpoint>>,
}

impl InMemoryProjectionCheckpointStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ProjectionCheckpointPort for InMemoryProjectionCheckpointStore {
    async fn save_projection_checkpoint(
        &self,
        checkpoint: &ProjectionCheckpoint,
    ) -> CoreResult<()> {
        if checkpoint.session_id.trim().is_empty() {
            return Err(CoreError::Checkpoint(
                "projection checkpoint session_id cannot be empty".into(),
            ));
        }
        let mut guard = self
            .rows
            .lock()
            .map_err(|_| CoreError::Checkpoint("projection checkpoint lock poisoned".into()))?;
        guard.insert(checkpoint.session_id.clone(), checkpoint.clone());
        Ok(())
    }

    async fn load_projection_checkpoint(
        &self,
        session_id: &str,
    ) -> CoreResult<Option<ProjectionCheckpoint>> {
        let guard = self
            .rows
            .lock()
            .map_err(|_| CoreError::Checkpoint("projection checkpoint lock poisoned".into()))?;
        let Some(cp) = guard.get(session_id) else {
            return Ok(None);
        };
        if cp.session_id != session_id {
            return Err(CoreError::Checkpoint(format!(
                "projection checkpoint session_id mismatch: expected '{session_id}', got '{}'",
                cp.session_id
            )));
        }
        Ok(Some(cp.clone()))
    }

    async fn delete_projection_checkpoint(&self, session_id: &str) -> CoreResult<()> {
        let mut guard = self
            .rows
            .lock()
            .map_err(|_| CoreError::Checkpoint("projection checkpoint lock poisoned".into()))?;
        guard.remove(session_id);
        Ok(())
    }
}
