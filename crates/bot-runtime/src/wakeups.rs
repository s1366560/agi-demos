//! Owner-local hints, shared by authenticated requests and the scheduler.
use crate::{BotSnapshot, Owner, Result, Runtime};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default, Clone)]
pub(super) struct Wakeups(Arc<Mutex<BTreeMap<Owner, Subscription>>>);

#[derive(Default)]
struct Subscription {
    listeners: usize,
    signal: Arc<Notify>,
}

struct Listener<'a> {
    wakeups: &'a Wakeups,
    owner: &'a Owner,
    signal: Arc<Notify>,
}

impl Wakeups {
    fn listen<'a>(&'a self, owner: &'a Owner) -> Listener<'a> {
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let subscription = active.entry(owner.clone()).or_default();
        subscription.listeners += 1;
        let signal = subscription.signal.clone();
        Listener {
            wakeups: self,
            owner,
            signal,
        }
    }

    pub(super) fn publish(&self, owner: &Owner) {
        let signal = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(owner)
            .map(|s| s.signal.clone());
        if let Some(signal) = signal {
            signal.notify_waiters();
        }
    }
}

impl Drop for Listener<'_> {
    fn drop(&mut self) {
        let mut active = self.wakeups.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(subscription) = active.get_mut(self.owner) {
            subscription.listeners -= 1;
            if subscription.listeners == 0 {
                active.remove(self.owner);
            }
        }
    }
}

pub(super) const EVENT_PAGE_MAX_WAIT_MS: u64 = 5_000;
pub(super) const STREAM_EVENT_PAGE_MAX_WAIT_MS: u64 = 15_000;

impl Runtime {
    /// The caller opts into compact idle snapshots and an explicit page tail.
    /// A timeout also rereads storage: other Hosts do not share our notifier.
    pub async fn event_page(&self, key: &Owner, after: i64, wait_ms: u64) -> Result<BotSnapshot> {
        self.event_page_bounded(key, after, wait_ms, EVENT_PAGE_MAX_WAIT_MS)
            .await
    }

    /// Long-lived SSE stream page using a 15-second keepalive cadence.
    pub async fn stream_event_page(
        &self,
        key: &Owner,
        after: i64,
        wait_ms: u64,
    ) -> Result<BotSnapshot> {
        self.event_page_bounded(key, after, wait_ms, STREAM_EVENT_PAGE_MAX_WAIT_MS)
            .await
    }

    pub(super) async fn event_page_bounded(
        &self,
        key: &Owner,
        after: i64,
        wait_ms: u64,
        max_wait_ms: u64,
    ) -> Result<BotSnapshot> {
        if wait_ms == 0 {
            return self.project(key, after, true, true).await;
        }
        let listener = self.store.1.listen(key);
        // Register before checking the revision so a concurrent commit between
        // the check and the wait cannot be missed. Never hold a DB transaction.
        let notified = listener.signal.notified();
        let page = self.project(key, after, true, true).await?;
        if page.revision != after {
            return Ok(page);
        }
        let _ =
            tokio::time::timeout(Duration::from_millis(wait_ms.min(max_wait_ms)), notified).await;
        self.project(key, after, true, true).await
    }
}
