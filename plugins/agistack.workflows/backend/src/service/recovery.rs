//! A request-local, owner-bound workflow writer. The session store and the
//! local workflow index are never used as a distributed lock.
use super::*;
use agistack_plugin_sdk::native::journal::{
    JournalBatch, JournalEntry, JournalQuery, ScopedJournal,
};
use std::sync::atomic::{AtomicI64, Ordering};

const CATEGORY: &str = "workflow.run.v1";
pub(super) struct Writer {
    journal: ScopedJournal,
    tenant: String,
    user: String,
    seq: AtomicI64,
    pub(super) session_identity: String,
}

fn unavailable() -> CoreError {
    CoreError::Storage("workflow checkpoint unavailable".into())
}

impl Writer {
    async fn read(&self, id: &str) -> CoreResult<Option<(i64, WorkflowRunResult)>> {
        if id.is_empty() {
            return Err(unavailable());
        }
        let query = JournalQuery {
            category: CATEGORY.into(),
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
                let run: WorkflowRunResult =
                    serde_json::from_str(&row.body).map_err(|_| unavailable())?;
                if run.run_id != id {
                    return Err(unavailable());
                }
                Ok((row.seq, run))
            })
            .transpose()
    }

    pub(super) async fn write(&self, run: &WorkflowRunResult) -> CoreResult<()> {
        let expected = self.seq.load(Ordering::Acquire);
        for _ in 0..16 {
            let (rev, body) = self
                .journal
                .load(&self.tenant, &self.user)
                .await
                .map_err(|_| unavailable())?
                .unwrap_or((0, "{}".into()));
            if self.read(&run.run_id).await?.map_or(0, |r| r.0) != expected {
                return Err(unavailable());
            }
            let seq = rev.checked_add(1).ok_or_else(unavailable)?;
            let batch = JournalBatch {
                expected_revision: rev,
                body,
                append: vec![JournalEntry {
                    category: CATEGORY.into(),
                    channel: run.run_id.clone(),
                    item: run.session_id.clone(),
                    seq,
                    body: serde_json::to_string(run).map_err(|_| unavailable())?,
                }],
                ..Default::default()
            };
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
        owner: (&str, &str),
        session_identity: String,
        run_id: Option<&str>,
    ) -> CoreResult<Self> {
        let writer = Writer {
            journal,
            tenant: owner.0.into(),
            user: owner.1.into(),
            seq: AtomicI64::new(0),
            session_identity,
        };
        let mut state = self.inner.read().map_err(|_| unavailable())?.clone();
        state.runs.clear();
        state.persistence = None;
        if let Some(id) = run_id {
            let (seq, run) = writer.read(id).await?.ok_or_else(unavailable)?;
            writer.seq.store(seq, Ordering::Release);
            state.runs.push(run);
        }
        Ok(Self {
            inner: Arc::new(RwLock::new(state)),
            writer: Some(Arc::new(writer)),
        })
    }
}
