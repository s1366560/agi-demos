//! Active agent WebSocket run cancellation registry.

use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use futures_util::future::AbortHandle;
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Default)]
pub(crate) struct ActiveAgentRuns {
    runs: Arc<AsyncMutex<HashMap<String, ActiveAgentRun>>>,
    generation: Arc<AtomicU64>,
}

struct ActiveAgentRun {
    generation: u64,
    abort_handle: AbortHandle,
}

impl ActiveAgentRuns {
    pub(crate) async fn register(&self, conversation_id: &str, abort_handle: AbortHandle) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let previous = self.runs.lock().await.insert(
            conversation_id.to_string(),
            ActiveAgentRun {
                generation,
                abort_handle,
            },
        );
        if let Some(previous) = previous {
            previous.abort_handle.abort();
        }
        generation
    }

    pub(crate) async fn cancel(&self, conversation_id: &str) -> bool {
        let Some(active) = self.runs.lock().await.remove(conversation_id) else {
            return false;
        };
        active.abort_handle.abort();
        true
    }

    pub(crate) async fn finish(&self, conversation_id: &str, generation: u64) -> bool {
        let mut runs = self.runs.lock().await;
        if runs
            .get(conversation_id)
            .is_none_or(|active| active.generation != generation)
        {
            return false;
        }
        runs.remove(conversation_id);
        true
    }
}
