//! In-memory [`SessionPersistencePort`] adapter (wasm32-clean).

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use memstack_core::agent::session::{SessionEventEnvelope, SessionPersistencePort};
use memstack_core::{CoreError, CoreResult};

#[derive(Debug, Default)]
pub struct InMemorySessionPersistence {
    sessions: Mutex<BTreeMap<String, Vec<SessionEventEnvelope>>>,
}

impl InMemorySessionPersistence {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl SessionPersistencePort for InMemorySessionPersistence {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| CoreError::Storage("session persistence lock poisoned".into()))?;
        if events.is_empty() {
            return Ok(());
        }
        let start = guard.get(session_id).map_or(0, Vec::len) as u64;
        for (offset, event) in events.iter().enumerate() {
            let expected = start + offset as u64;
            if event.seq != expected {
                return Err(CoreError::Storage(format!(
                    "expected seq {expected} for session {session_id}, got {}",
                    event.seq
                )));
            }
        }
        guard
            .entry(session_id.to_owned())
            .or_default()
            .extend_from_slice(events);
        Ok(())
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        let guard = self
            .sessions
            .lock()
            .map_err(|_| CoreError::Storage("session persistence lock poisoned".into()))?;
        Ok(guard.get(session_id).cloned().unwrap_or_default())
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        let guard = self
            .sessions
            .lock()
            .map_err(|_| CoreError::Storage("session persistence lock poisoned".into()))?;
        Ok(guard.keys().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;
    use memstack_core::agent::session::{SessionEventPayload, SessionLog};

    use super::*;

    #[test]
    fn invalid_batch_never_persists_a_prefix_or_creates_a_session() {
        block_on(async {
            let store = InMemorySessionPersistence::new();
            let mut log = SessionLog::new("example");
            let first = log
                .append(
                    SessionEventPayload::TurnStart { turn: 1 },
                    0,
                    None,
                    vec![],
                    "",
                    false,
                )
                .unwrap();
            let mut bad = first.clone();
            bad.seq = 2;
            assert!(store
                .append_events("example", &[first.clone(), bad])
                .await
                .is_err());
            assert!(store.list_session_ids().await.unwrap().is_empty());
            store.append_events("example", &[]).await.unwrap();
            assert!(store.list_session_ids().await.unwrap().is_empty());
            store
                .append_events("example", std::slice::from_ref(&first))
                .await
                .unwrap();
            assert_eq!(store.load_events("example").await.unwrap(), [first]);
        });
    }
}
