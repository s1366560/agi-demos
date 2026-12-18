//! Renewal is a fenced owner write. It never checks the new-work ticket:
//! a retired release must finish the RPC that it already admitted.
use super::*;
use std::sync::atomic::{AtomicI64, Ordering};

pub(super) const LEASE_MS: i64 = 6_000;

impl Job {
    pub(super) fn track_lease(&mut self) {
        self.lease = Some(Arc::new(AtomicI64::new(self.due)));
    }

    pub(crate) fn expires(&self) -> i64 {
        self.lease
            .as_ref()
            .map_or(self.due, |deadline| deadline.load(Ordering::Acquire))
    }
}

impl Runtime {
    pub(super) async fn renew_if_due(&self, c: &Caller, j: &Job) -> Result<()> {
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
        lease.store(next, Ordering::Release);
        Ok(())
    }
}
