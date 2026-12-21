//! Cancelling the route must not silently retry an Agent turn or a script.
//! A missing process is handled by the same transition on the next mount.
use super::*;

pub(in crate::service::checkpoint) struct Running<'a> {
    service: &'a WorkflowService,
    id: String,
    armed: bool,
    _lease: Option<Box<dyn Send + Sync>>,
}

impl Running<'_> {
    pub(in crate::service::checkpoint) fn arm(&mut self) {
        self.armed = true;
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if self.armed {
            // Any storage failure leaves the original claim for next mount.
            let _ = self.service.interrupt(&self.id);
        }
    }
}

fn interrupted(current: &WorkflowRunResult) -> CoreResult<WorkflowRunResult> {
    if let Some(checkpoint) = &current.checkpoint {
        if checkpoint.progress_digest != progress(current)? {
            return Err(stale());
        }
    }
    let mut stopped = current.clone();
    stopped.status = if operations::tracked(current)
        && !current.steps.iter().any(|s| s.status == "unconfirmed")
    {
        RESUME
    } else {
        "interrupted"
    }
    .into();
    if stopped.checkpoint.is_some() {
        seal(&mut stopped)?;
    }
    Ok(stopped)
}

fn interrupt_store(store: &dyn WorkflowStore, id: &str) -> CoreResult<()> {
    if let Some(current) = store
        .load_workflow_run(id, None)?
        .filter(|r| r.status == "running")
    {
        let stopped = interrupted(&current)?;
        if !store.advance_workflow_run(&current, &stopped)? {
            return Err(CoreError::Storage(
                "workflow interruption conflicted".into(),
            ));
        }
    }
    Ok(())
}

impl WorkflowService {
    pub(in crate::service::checkpoint) fn claim(&self, id: &str) -> CoreResult<Running<'_>> {
        let guard = self.inner.read().map_err(|_| stale())?;
        let lease = match &guard.persistence {
            Some(store) => Some(store.claim_workflow_run(id)?.ok_or_else(stale)?),
            None => None,
        };
        Ok(Running {
            service: self,
            id: id.into(),
            armed: false,
            _lease: lease,
        })
    }

    pub(crate) fn recover_interrupted(store: &dyn WorkflowStore) -> CoreResult<()> {
        for id in store.running_workflow_ids()? {
            if let Some(_owner) = store.claim_workflow_run(&id)? {
                // Re-read under the lock. Another mount might have observed
                // an earlier step before the original runner reached a gate.
                interrupt_store(store, &id)?;
            }
        }
        Ok(())
    }

    fn interrupt(&self, id: &str) -> CoreResult<()> {
        let mut guard = self.inner.write().map_err(|_| stale())?;
        if let Some(store) = &guard.persistence {
            return interrupt_store(store.as_ref(), id);
        }
        let Some(current) = guard.checkpoints.get(id).filter(|r| r.status == "running") else {
            return Ok(());
        };
        let stopped = interrupted(current)?;
        guard.checkpoints.insert(id.into(), stopped.clone());
        for ((run, _), receipt) in &mut guard.receipts {
            if run == id && receipt.status == "running" {
                *receipt = stopped.clone();
            }
        }
        remember(&mut guard, &stopped);
        Ok(())
    }
}
