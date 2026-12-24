//! Renewal is a fenced owner write. It never checks the new-work ticket:
//! a retired release must finish the RPC that it already admitted.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

pub(super) const LEASE_MS: i64 = 6_000;

#[derive(Debug)]
pub(crate) struct Lease {
    deadline: AtomicI64,
    // Serializes local lease renewals (DB commit + deadline update) with
    // in-flight dispatch calls that validate `Job::holds` against `expires()`.
    op: tokio::sync::Mutex<()>,
}

impl Job {
    pub(super) fn track_lease(&mut self) {
        self.lease = Some(Arc::new(Lease {
            deadline: AtomicI64::new(self.due),
            op: tokio::sync::Mutex::new(()),
        }));
    }

    pub(crate) fn expires(&self) -> i64 {
        self.lease
            .as_ref()
            .map_or(self.due, |lease| lease.deadline.load(Ordering::Acquire))
    }

    pub(crate) async fn lock_lease(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        match self.lease.as_ref() {
            Some(lease) => Some(lease.op.lock().await),
            None => None,
        }
    }
}

impl Runtime {
    /// Caller must hold `j.lock_lease()` so concurrent dispatch checks cannot
    /// observe the renewed DB deadline before `lease.deadline` is updated.
    async fn renew_if_due_locked(&self, c: &Caller, j: &Job) -> Result<()> {
        let expiry = j.expires();
        if expiry > now() + 2 * LEASE_MS / 3 {
            return Ok(());
        }
        let lease = j.lease.as_ref().ok_or("missing lease")?;
        let next = self
            .store
            .update_guarded(&c.owner, None, None, Some(expiry), |a| {
                if !self.ports.authorized(c, j.provider())
                    || !j.archived_authorized(self.ports.as_ref(), c)
                    || !a.valid(j)
                {
                    return Err("grant revoked".into());
                }
                let current = a
                    .jobs
                    .get_mut(&j.task.task_id)
                    .filter(|v| v.holds(j))
                    .ok_or("stale lease")?;
                let t = now();
                current.due = t + LEASE_MS;
                if let Some(owner) = &mut current.bridge_owner {
                    owner.heartbeat = t;
                }
                Ok(current.due)
            })
            .await?;
        lease.deadline.store(next, Ordering::Release);
        Ok(())
    }

    /// Runs `dispatch` with a concurrently-polled lease liveness & renewal loop
    /// inside the same `ExecutionBinding` task so neither can stall a shared
    /// storage semaphore (e.g. SQLite `read_gate`/`write_gate` or `PgPool`)
    /// while the other holds a queued FIFO permit on the stack.
    ///
    /// Returns `None` when the job lease or authorization is lost.
    pub(super) async fn dispatch_with_lease_watch(
        &self,
        c: &Caller,
        j: &Job,
        limit: i64,
    ) -> Option<metering::Preparation<(Value, Vec<Value>)>> {
        enum WatchStop {
            Done,
            Lost,
            Revoked,
        }
        enum Outcome {
            Ready(metering::Preparation<(Value, Vec<Value>)>),
            Timeout,
            Watch(WatchStop),
        }
        let stopped = AtomicBool::new(false);
        let stop_watch = Notify::new();
        let watch = async {
            loop {
                if stopped.load(Ordering::Acquire) {
                    return WatchStop::Done;
                }
                tokio::select! {
                    biased;
                    _ = stop_watch.notified() => return WatchStop::Done,
                    _ = tokio::time::sleep(Duration::from_millis(300)) => {}
                }
                if stopped.load(Ordering::Acquire) {
                    return WatchStop::Done;
                }
                let _lease = j.lock_lease().await;
                if stopped.load(Ordering::Acquire) {
                    return WatchStop::Done;
                }
                let Ok(a) = self.store.read(&c.owner).await else {
                    return WatchStop::Lost;
                };
                if !self.ports.authorized(c, j.provider())
                    || a.jobs.get(&j.task.task_id).is_none_or(|v| !v.holds(j))
                {
                    return WatchStop::Lost;
                }
                if !a.valid(j) || !j.archived_authorized(self.ports.as_ref(), c) {
                    return WatchStop::Revoked;
                }
                if stopped.load(Ordering::Acquire) {
                    return WatchStop::Done;
                }
                if self.renew_if_due_locked(c, j).await.is_err() {
                    return WatchStop::Lost;
                }
            }
        };
        tokio::pin!(watch);
        let outcome = {
            let request = self.dispatch(c, j);
            tokio::pin!(request);
            let deadline = tokio::time::sleep(Duration::from_millis(limit as u64));
            tokio::pin!(deadline);
            tokio::select! {
                value = &mut request => Outcome::Ready(value),
                _ = &mut deadline => Outcome::Timeout,
                stop = &mut watch => Outcome::Watch(stop),
            }
        };
        // `request` is dropped above before draining `watch`, immediately
        // releasing any pending lease lock or storage semaphore waiter while
        // ensuring an already-started renewal finishes updating `j.lease`.
        match outcome {
            Outcome::Ready(value) => {
                stopped.store(true, Ordering::Release);
                stop_watch.notify_one();
                match watch.await {
                    WatchStop::Done => Some(value),
                    WatchStop::Lost => None,
                    WatchStop::Revoked => Some(Err("Grant revoked".into())),
                }
            }
            Outcome::Timeout => {
                stopped.store(true, Ordering::Release);
                stop_watch.notify_one();
                match watch.await {
                    WatchStop::Lost => None,
                    WatchStop::Revoked => Some(Err("Grant revoked".into())),
                    WatchStop::Done => Some(Err("Operation timed out".into())),
                }
            }
            Outcome::Watch(WatchStop::Done | WatchStop::Lost) => None,
            Outcome::Watch(WatchStop::Revoked) => Some(Err("Grant revoked".into())),
        }
    }
}
