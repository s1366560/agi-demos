//! A request-local, owner-bound workflow writer. The session store and the
//! local workflow index are never used as a distributed lock.
use super::*;
use agistack_plugin_sdk::native::journal::{
    JournalBatch, JournalEntry, JournalQuery, JournalRetention, ScopedJournal,
};
use std::sync::atomic::{AtomicI64, Ordering};

const RECEIPT: &str = "workflow.decision.v1";
const CATEGORY: &str = "workflow.run.v1";

pub(crate) fn retention(project: Option<String>) -> JournalRetention {
    JournalRetention {
        category: CATEGORY,
        project,
        active: &["running", "awaiting_approval", "resumable"],
        terminal: &[
            "completed",
            "cancelled",
            "rejected",
            "failed",
            "interrupted",
        ],
    }
}

pub(super) struct Writer {
    journal: ScopedJournal,
    tenant: String,
    user: String,
    project: Option<String>,
    seq: AtomicI64,
    pub(super) session_identity: String,
}

fn unavailable() -> CoreError {
    CoreError::Storage("workflow checkpoint unavailable".into())
}

impl Writer {
    fn decode(row: &JournalEntry) -> CoreResult<WorkflowRunResult> {
        let mut body: serde_json::Value =
            serde_json::from_str(&row.body).map_err(|_| unavailable())?;
        let checkpoint =
            serde_json::from_value(body["checkpoint"].take()).map_err(|_| unavailable())?;
        let mut run: WorkflowRunResult = serde_json::from_value(body).map_err(|_| unavailable())?;
        run.checkpoint = checkpoint;
        if run.run_id != row.channel {
            return Err(unavailable());
        }
        Ok(run)
    }

    // The journal is append-only. Only the latest revision for each run
    // can require attention, even if a previous checkpoint was interrupted.
    pub(super) async fn recent(&self, sid: &str) -> CoreResult<Vec<WorkflowRunResult>> {
        let query = JournalQuery {
            category: CATEGORY.into(),
            item: sid.to_owned(),
            through: i64::MAX,
            reverse: true,
            limit: 200,
            ..Default::default()
        };
        let rows = self
            .journal
            .page(&self.tenant, &self.user, query)
            .await
            .map_err(|_| unavailable())?;
        let mut seen = std::collections::BTreeSet::new();
        rows.iter()
            .filter(|row| seen.insert(&row.channel))
            .map(Self::decode)
            .collect()
    }

    async fn read(
        &self,
        id: &str,
        call: Option<&str>,
    ) -> CoreResult<Option<(i64, WorkflowRunResult)>> {
        if id.is_empty() {
            return Err(unavailable());
        }
        let query = JournalQuery {
            category: if call.is_some() { RECEIPT } else { CATEGORY }.into(),
            item: call.unwrap_or_default().into(),
            channel: id.to_owned(),
            through: i64::MAX,
            reverse: true,
            limit: 1,
            ..Default::default()
        };
        let rows = self
            .journal
            .page(&self.tenant, &self.user, query)
            .await
            .map_err(|_| unavailable())?;
        rows.first()
            .map(|row| {
                let run = Self::decode(row)?;
                if run.run_id != id {
                    return Err(unavailable());
                }
                Ok((row.seq, run))
            })
            .transpose()
    }

    pub(super) async fn write(
        &self,
        run: &WorkflowRunResult,
        call: Option<&str>,
    ) -> CoreResult<()> {
        let expected = self.seq.load(Ordering::Acquire);
        for _ in 0..16 {
            let (rev, body) = self
                .journal
                .load(&self.tenant, &self.user)
                .await
                .map_err(|_| unavailable())?
                .unwrap_or((0, "{}".into()));
            if self.read(&run.run_id, None).await?.map_or(0, |r| r.0) != expected {
                return Err(CoreError::Plan("stale workflow claim".into()));
            }
            let seq = rev.checked_add(1).ok_or_else(unavailable)?;
            // WorkflowRunResult intentionally hides the pinned policy from HTTP.
            // Only the private journal stores its verified definition and inputs.
            let mut private = serde_json::to_value(run).map_err(|_| unavailable())?;
            // Record the project supplied by the session document adapter.
            // Unscoped legacy writers remain visible to all retention checks.
            if let Some(project) = &self.project {
                private["project"] = serde_json::Value::String(project.clone());
            }
            private["checkpoint"] =
                serde_json::to_value(&run.checkpoint).map_err(|_| unavailable())?;
            let mut batch = JournalBatch {
                policy_admission: run
                    .checkpoint
                    .as_ref()
                    .filter(|_| expected == 0)
                    .map(|cp| (self.project.clone(), cp.artifact.clone())),
                expected_revision: rev,
                body,
                append: vec![JournalEntry {
                    category: CATEGORY.into(),
                    channel: run.run_id.clone(),
                    item: run.session_id.clone(),
                    seq,
                    body: private.to_string(),
                }],
                ..Default::default()
            };
            if let Some(call) = call {
                batch.append.push(JournalEntry {
                    category: RECEIPT.into(),
                    seq,
                    channel: run.run_id.clone(),
                    item: call.into(),
                    body: private.to_string(),
                });
            }
            if self
                .journal
                .compare_and_append(&self.tenant, &self.user, batch)
                .await
                .map_err(|_| unavailable())?
            {
                self.seq.store(seq, Ordering::Release);
                return Ok(());
            }
        }
        Err(unavailable())
    }
}

impl WorkflowService {
    pub(crate) async fn for_request(
        &self,
        journal: ScopedJournal,
        owner: RunIdentity<'_>,
        session_identity: String,
        run_id: Option<&str>,
        call: Option<&str>,
    ) -> CoreResult<Self> {
        let writer = Writer {
            journal,
            tenant: owner.caller.0.into(),
            user: owner.caller.1.into(),
            project: owner.instance.map(|(_, project, _)| project.into()),
            seq: AtomicI64::new(0),
            session_identity,
        };
        let mut state = self.inner.read().map_err(|_| unavailable())?.clone();
        state.runs.clear();
        state.checkpoints.clear();
        state.receipts.clear();
        state.persistence = None;
        if let Some(id) = run_id {
            let (seq, run) = writer.read(id, None).await?.ok_or_else(unavailable)?;
            writer.seq.store(seq, Ordering::Release);
            if let Some(call) = call {
                if let Some((_, receipt)) = writer.read(id, Some(call)).await? {
                    state.receipts.insert((id.into(), call.into()), receipt);
                }
            }
            state.checkpoints.insert(id.into(), run.clone());
            state.runs.push(run);
        }
        Ok(Self {
            inner: Arc::new(RwLock::new(state)),
            writer: Some(Arc::new(writer)),
        })
    }
}
