//! Durable single-writer receipt per authenticated user and operation.
//! The input and acceptance share a CAS. No receipt or torn input can
//! authorize a second dispatch. Only a confirmed finish removes the input.
use agistack_contracts::recovery::{OperationReceipt, OperationStatus};
use agistack_plugin_sdk::native::{
    journal::{JournalBatch, JournalEntry, JournalQuery, ScopedJournal},
    PrincipalContext, RuntimeError, RuntimeResult,
};
use serde::{Deserialize, Serialize};

pub(super) const RECEIPT: &str = "operation.v1";
const INPUT: &str = "operation.input.v1";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Record {
    #[serde(default)]
    pub remote: bool,
    pub receipt: OperationReceipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    pub digest: String,
    pub floor: u64,
    pub attempt: String,
    pub session_created: u64,
    pub session_owner: String,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    pub cancel_turn: Option<u32>,
}

#[derive(Clone)]
pub(super) struct Store {
    pub host: agistack_plugin_sdk::native::ScopedHostApi,
    pub project: String,
    pub principal: PrincipalContext,
    pub journal: ScopedJournal,
}

fn unavailable() -> RuntimeError {
    RuntimeError::Other("OPERATION_STORAGE".into())
}

impl Store {
    pub(super) fn channel(&self, id: &str) -> String {
        // IDs contain neither colons nor whitespace. The project is host-assigned.
        format!("{}:{id}", self.project)
    }

    pub(super) fn authorized(&self) -> bool {
        self.journal
            .check(&self.principal.tenant_id, &self.principal.user_id)
            .is_ok()
    }

    pub(super) async fn lookup(&self, id: &str) -> RuntimeResult<Option<Record>> {
        let rows = self
            .journal
            .page(
                &self.principal.tenant_id,
                &self.principal.user_id,
                JournalQuery {
                    category: RECEIPT.into(),
                    channel: self.channel(id),
                    through: i64::MAX,
                    reverse: true,
                    limit: 1,
                    ..Default::default()
                },
            )
            .await?;
        rows.first()
            .map(|row| {
                let value: Record = serde_json::from_str(&row.body).map_err(|_| unavailable())?;
                if value.receipt.operation_id != id
                    || value.receipt.revision != Some(row.seq as u64)
                {
                    return Err(unavailable());
                }
                Ok(value)
            })
            .transpose()
    }

    /// Only the exact, still-open operation can supply a saved decision. Never
    /// expose its guidance or model confirmation in a public receipt.
    pub(super) async fn decision(
        &self,
        record: &Record,
    ) -> RuntimeResult<Option<agistack_contracts::recovery::AgentSupervisionRequest>> {
        let Some(seq) = record.receipt.revision.and_then(|s| i64::try_from(s).ok()) else {
            return Err(unavailable());
        };
        if record.remote
            || record.sender.is_some()
            || record.receipt.status != OperationStatus::Accepted
            || !record.digest.starts_with("supervision:")
        {
            return Ok(None);
        }
        let rows = self
            .journal
            .page(
                &self.principal.tenant_id,
                &self.principal.user_id,
                JournalQuery {
                    category: INPUT.into(),
                    channel: self.channel(&record.receipt.operation_id),
                    through: seq,
                    reverse: true,
                    limit: 1,
                    ..Default::default()
                },
            )
            .await?;
        let Some(row) = rows.first().filter(|row| row.seq == seq) else {
            return Ok(None);
        };
        let input: agistack_contracts::recovery::AgentSupervisionRequest =
            serde_json::from_str(&row.body).map_err(|_| unavailable())?;
        if Some(&input.session_id) != record.receipt.session_id.as_ref()
            || Some(&input.request_id) != record.receipt.request_id.as_ref()
            || super::supervision::digest(&input)? != record.digest
        {
            return Err(unavailable());
        }
        Ok(Some(input))
    }

    /// Reservation and terminal writes share the same authenticated storage
    /// clock and are conditional on the exact attempt. Read the revision
    /// *before* the record so a racing commit either wins or breaks the CAS.
    pub(super) async fn commit(
        &self,
        record: &mut Record,
        input: Option<&str>,
    ) -> RuntimeResult<Option<Record>> {
        let p = &self.principal;
        for _ in 0..32 {
            let (rev, state) = self
                .journal
                .load(&p.tenant_id, &p.user_id)
                .await?
                .unwrap_or((0, "{}".into()));
            let id = &record.receipt.operation_id;
            match (self.lookup(id).await?, input) {
                (Some(old), Some(_)) => {
                    if old.sender != record.sender
                        || old.digest != record.digest
                        || old.session_created != record.session_created
                        || old.session_owner != record.session_owner
                    {
                        return Err(RuntimeError::Other("OPERATION_CONFLICT".into()));
                    }
                    return Ok(Some(old));
                }
                (Some(old), None)
                    if old.remote
                        && record.remote
                        && old.attempt == record.attempt
                        && old.receipt.task_id == record.receipt.task_id =>
                {
                    // Concurrent read-only reconciliation cannot overwrite the first terminal receipt.
                    if !matches!(
                        old.receipt.status,
                        OperationStatus::Accepted
                            | OperationStatus::Unknown
                            | OperationStatus::AwaitingUser
                    ) {
                        return Ok(Some(old));
                    }
                }
                (Some(old), None)
                    if old.attempt == record.attempt
                        && old.receipt.status == OperationStatus::Accepted =>
                {
                    // The durable turn may already have exposed a resumable
                    // failure while this terminal CAS was in flight. Preserve
                    // any child reserved against the earlier receipt.
                    if (record.receipt.status == OperationStatus::Failed
                        && super::resume::retryable(&record.receipt))
                        || super::supervision::is_pause(&record.receipt)
                    {
                        let child = super::resume::successor(&old.receipt)?;
                        if self
                            .lookup(&child)
                            .await?
                            .is_some_and(|c| c.parent.as_ref() == Some(id))
                        {
                            record.receipt.successor_id = Some(child);
                        }
                    }
                }
                (Some(old), None)
                    if record.parent.is_some()
                        && old.parent == record.parent
                        && old.attempt == record.attempt
                        && old.digest == record.digest
                        && old.session_owner == record.session_owner
                        && old.session_created == record.session_created
                        && old.receipt.session_id == record.receipt.session_id =>
                {
                    // A contender can still hold an Accepted reservation after
                    // the winner has committed and dropped its in-process guard.
                    // Reuse that exact successor without replacing its revision.
                    return Ok(Some(old));
                }
                (None, Some(_)) => {
                    // Conversely, if settlement won the race, an obsolete
                    // pre-settlement key must not create a second child.
                    if let Some(parent) = &record.parent {
                        let current = self
                            .lookup(parent)
                            .await?
                            .ok_or_else(|| super::error("STALE_OPERATION"))?;
                        if current.receipt.successor_id.is_some()
                            || super::resume::successor(&current.receipt)? != *id
                        {
                            return Err(super::error("STALE_OPERATION"));
                        }
                    }
                }
                _ => return Err(unavailable()),
            }
            let seq = rev.checked_add(1).ok_or_else(unavailable)?;
            record.receipt.revision = Some(seq as u64);
            let row = |category: &str, body: String| JournalEntry {
                category: category.into(),
                seq,
                channel: self.channel(&record.receipt.operation_id),
                item: record.receipt.session_id.clone().unwrap_or_default(),
                body,
            };
            let (state, due) = super::recovery::retire(&state, record, &self.project)?;
            let mut batch = JournalBatch {
                due,
                expected_revision: rev,
                body: state,
                append: vec![row(
                    RECEIPT,
                    serde_json::to_string(record).map_err(|_| unavailable())?,
                )],
                ..Default::default()
            };
            if let Some(input) = input {
                batch.append.push(row(INPUT, input.to_owned()));
            } else {
                batch.trim.push((
                    RECEIPT.into(),
                    self.channel(&record.receipt.operation_id),
                    rev,
                ));
                if !matches!(
                    record.receipt.status,
                    OperationStatus::Unknown | OperationStatus::Accepted
                ) {
                    batch.trim.push((
                        INPUT.into(),
                        self.channel(&record.receipt.operation_id),
                        rev,
                    ));
                }
            }
            if self
                .journal
                .compare_and_append(&p.tenant_id, &p.user_id, batch)
                .await?
            {
                return Ok(None);
            }
        }
        Err(unavailable())
    }
}
