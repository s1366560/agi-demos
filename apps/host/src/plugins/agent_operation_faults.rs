//! Fault injection for the operation journal and competing resumes.
use super::*;

/// Fail the acceptance ACK after commit, or the terminal journal update before
/// commit. Both faults strand the same accepted receipt on disk.
pub(super) struct LostAck<T> {
    pub(super) inner: T,
    pub(super) before_dispatch: bool,
}

#[async_trait::async_trait]
impl<T: ScopedJournalPort> ScopedJournalPort for LostAck<T> {
    async fn load(&self, scope: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        self.inner.load(scope).await
    }

    async fn page(
        &self,
        scope: JournalScope,
        query: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>> {
        self.inner.page(scope, query).await
    }

    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>> {
        self.inner.due(plugin, now, after).await
    }

    async fn compare_and_append(
        &self,
        scope: JournalScope,
        batch: JournalBatch,
    ) -> RuntimeResult<bool> {
        let is_reservation = batch
            .append
            .iter()
            .any(|row| row.category == "operation.input.v1");
        if is_reservation {
            assert_eq!(
                batch.append.len(),
                2,
                "input and receipt are one atomic batch"
            );
            assert!(self.inner.compare_and_append(scope, batch).await?);
            if !self.before_dispatch {
                return Ok(true);
            }
        }
        Err(RuntimeError::Other(
            "injected lost journal acknowledgement".into(),
        ))
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

/// Let one contender finish after the other has read the child's Accepted
/// reservation in its CAS, but before that read reaches the application.
pub(super) struct DelayedRead<T> {
    inner: T,
    reads: AtomicUsize,
    captured: Notify,
    committed: Notify,
}

impl<T> DelayedRead<T> {
    pub(super) fn new(inner: T) -> Self {
        Self {
            inner,
            reads: AtomicUsize::new(0),
            captured: Notify::new(),
            committed: Notify::new(),
        }
    }

    pub(super) async fn overtake<F: std::future::Future>(&self, contender: F) -> F::Output {
        tokio::time::timeout(std::time::Duration::from_secs(10), self.captured.notified())
            .await
            .expect("resume read its reserved successor");
        let result = contender.await;
        self.committed.notify_one();
        result
    }
}

#[async_trait::async_trait]
impl<T: ScopedJournalPort> ScopedJournalPort for DelayedRead<T> {
    async fn load(&self, scope: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        self.inner.load(scope).await
    }

    async fn page(
        &self,
        scope: JournalScope,
        query: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>> {
        let successor = query.category == "operation.v1" && query.channel.contains(":resume-");
        let rows = self.inner.page(scope, query).await?;
        if successor && self.reads.fetch_add(1, Ordering::Relaxed) == 1 {
            let saved: serde_json::Value = serde_json::from_str(&rows[0].body).unwrap();
            assert_eq!(saved["receipt"]["status"], "accepted");
            self.captured.notify_one();
            self.committed.notified().await;
        }
        Ok(rows)
    }

    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>> {
        self.inner.due(plugin, now, after).await
    }

    async fn compare_and_append(
        &self,
        scope: JournalScope,
        batch: JournalBatch,
    ) -> RuntimeResult<bool> {
        self.inner.compare_and_append(scope, batch).await
    }
}
