//! In-memory [`SessionPersistencePort`] adapter (wasm32-clean).

use std::collections::BTreeMap;
use std::sync::Mutex;

use agistack_core::agent::session::{
    SessionEventEnvelope, SessionHeader, SessionMetaUpdate, SessionPersistencePort,
};
use agistack_core::{CoreError, CoreResult};
use async_trait::async_trait;

#[derive(Debug, Default)]
pub struct InMemorySessionPersistence {
    sessions: Mutex<BTreeMap<String, Vec<SessionEventEnvelope>>>,
    headers: Mutex<BTreeMap<String, SessionHeader>>,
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

    async fn load_events_range(
        &self,
        session_id: &str,
        start_seq: agistack_core::agent::session::SessionSeq,
        end_seq_exclusive: Option<agistack_core::agent::session::SessionSeq>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        if end_seq_exclusive.is_some_and(|end| start_seq >= end) {
            return Ok(Vec::new());
        }
        let guard = self
            .sessions
            .lock()
            .map_err(|_| CoreError::Storage("session persistence lock poisoned".into()))?;
        let Some(events) = guard.get(session_id) else {
            return Ok(Vec::new());
        };
        let start = (start_seq as usize).min(events.len());
        let end = end_seq_exclusive
            .map(|e| (e as usize).min(events.len()))
            .unwrap_or(events.len());
        if start >= end {
            return Ok(Vec::new());
        }
        Ok(events[start..end].to_vec())
    }

    async fn read_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
        let guard = self
            .headers
            .lock()
            .map_err(|_| CoreError::Storage("header lock poisoned".into()))?;
        Ok(guard.get(session_id).cloned())
    }

    async fn write_header(&self, header: &SessionHeader) -> CoreResult<()> {
        let mut guard = self
            .headers
            .lock()
            .map_err(|_| CoreError::Storage("header lock poisoned".into()))?;
        let mut stored = header.clone();
        if let Some(previous) = guard.get(&header.session_id) {
            stored.workspace_binding = previous.workspace_binding.clone();
            if previous.workspace_root.is_some() {
                stored.workspace_root.clone_from(&previous.workspace_root);
            }
        }
        guard.insert(header.session_id.clone(), stored);
        Ok(())
    }

    async fn create_header_if_absent(&self, header: &SessionHeader) -> CoreResult<bool> {
        let mut guard = self
            .headers
            .lock()
            .map_err(|_| CoreError::Storage("header lock poisoned".into()))?;
        let std::collections::btree_map::Entry::Vacant(entry) =
            guard.entry(header.session_id.clone())
        else {
            return Ok(false);
        };
        entry.insert(header.clone());
        Ok(true)
    }

    async fn rename_session(&self, session_id: &str, title: &str, now_ms: u64) -> CoreResult<bool> {
        let mut guard = self
            .headers
            .lock()
            .map_err(|_| CoreError::Storage("header lock poisoned".into()))?;
        let Some(hdr) = guard.get_mut(session_id) else {
            return Ok(false);
        };
        hdr.title = Some(title.to_string());
        hdr.updated_at_ms = now_ms;
        Ok(true)
    }

    async fn update_session_meta(
        &self,
        session_id: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let mut guard = self
            .headers
            .lock()
            .map_err(|_| CoreError::Storage("header lock poisoned".into()))?;
        let Some(hdr) = guard.get_mut(session_id) else {
            return Ok(false);
        };
        if update.workspace_root.is_some() && hdr.workspace_binding.is_some() {
            return Ok(false);
        }
        if let Some(t) = &update.title {
            hdr.title = Some(t.clone());
        }
        if let Some(ws) = &update.workspace_root {
            hdr.workspace_root = Some(ws.clone());
        }
        if let Some(pinned) = update.pinned {
            hdr.pinned = pinned;
        }
        if let Some(archived) = update.archived {
            hdr.archived = archived;
        }
        hdr.updated_at_ms = now_ms;
        Ok(true)
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        let removed_events = self
            .sessions
            .lock()
            .map_err(|_| CoreError::Storage("session persistence lock poisoned".into()))?
            .remove(session_id)
            .is_some();
        let removed_header = self
            .headers
            .lock()
            .map_err(|_| CoreError::Storage("header lock poisoned".into()))?
            .remove(session_id)
            .is_some();
        Ok(removed_events || removed_header)
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        let guard = self
            .sessions
            .lock()
            .map_err(|_| CoreError::Storage("session persistence lock poisoned".into()))?;
        let hguard = self
            .headers
            .lock()
            .map_err(|_| CoreError::Storage("header lock poisoned".into()))?;
        let mut ids: std::collections::BTreeSet<String> = guard.keys().cloned().collect();
        ids.extend(hguard.keys().cloned());
        Ok(ids.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use agistack_core::agent::session::{SessionEventPayload, SessionLog};
    use futures::executor::block_on;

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
