//! Steering-only checkpoint projection under the existing inbox row lock.
//! Does not replace the host CheckpointStore or execute a model/tool.

use std::collections::BTreeMap;

use agistack_core::agent::{Role, SessionState, SessionStatus, TranscriptEntry};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Postgres, Transaction};

use super::{database, storage, InboxClaim, InboxDisposition, InboxLane, PgAgentInbox};
use agistack_core::CoreResult;

const MAX_CHECKPOINT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SteeringReceipt {
    pub checkpoint_revision: u64,
    pub applied_round: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SteeringCheckpoint {
    scope: [String; 5],
    revision: u64,
    state: SessionState,
    receipts: BTreeMap<String, SteeringReceipt>,
}

impl SteeringCheckpoint {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn receipt(&self, request_id: &str) -> Option<SteeringReceipt> {
        self.receipts.get(request_id).copied()
    }
}

impl PgAgentInbox {
    /// Explicit one-time provisioning before any execution fence was minted.
    /// This only handles a new opt-in checkpoint, never an automatic import.
    pub async fn initialize_steering_checkpoint(&self, initial: SessionState) -> CoreResult<()> {
        let (mut tx, inbox) = self.lock_scope().await?;
        self.validate_session(&initial)?;
        if initial.status != SessionStatus::Running || !initial.applied_steering_ids.is_empty() {
            return Err(storage("initial steering checkpoint is incompatible"));
        }
        if let Some(existing) = self.read_checkpoint(&mut tx).await? {
            if existing.revision == 0 && existing.state == initial {
                return tx.commit().await.map_err(database);
            }
            return Err(storage("steering checkpoint already initialized"));
        }
        if inbox.active_epoch().is_some() {
            return Err(storage(
                "initialize the steering checkpoint before execution",
            ));
        }
        let checkpoint = SteeringCheckpoint {
            scope: self.scope.keys().map(str::to_owned),
            state: initial,
            revision: 0,
            receipts: BTreeMap::new(),
        };
        self.write_checkpoint(&mut tx, checkpoint).await?;
        tx.commit().await.map_err(database)
    }

    /// Read from one committed snapshot; obtaining it grants no execution
    /// authority. Recovery may use a receipt without replaying its input.
    pub async fn steering_checkpoint(&self) -> CoreResult<Option<SteeringCheckpoint>> {
        let mut conn = self.pool.acquire().await.map_err(database)?;
        self.read_checkpoint(&mut conn).await
    }

    /// For the current owner at an existing round boundary only. The
    /// persisted checkpoint and inbox receipt advance together or not at all.
    pub async fn apply_steering_checkpoint(
        &self,
        claim: &InboxClaim,
        expected_revision: u64,
        expected_round: u64,
    ) -> CoreResult<SteeringReceipt> {
        if claim.input().lane() != InboxLane::Steer {
            return Err(storage("checkpoint transition requires a steering claim"));
        }
        let (mut tx, mut inbox) = self.lock_scope().await?;
        let mut checkpoint = self
            .read_checkpoint(&mut tx)
            .await?
            .ok_or_else(|| storage("steering checkpoint not initialized"))?;

        // Check the existing receipt before projecting, but still validate the
        // claim's exact scope and current fence, even on idempotent retry.
        let id = claim.input().request_id();
        let receipt = checkpoint.receipt(id);
        let disposition = inbox.disposition(id);
        if receipt.is_some() != (disposition == Some(InboxDisposition::Applied)) {
            return Err(storage("steering receipt and checkpoint disagree"));
        }
        inbox.settle(claim, InboxDisposition::Applied)?;
        if let Some(receipt) = receipt {
            if expected_revision.checked_add(1) != Some(receipt.checkpoint_revision)
                || expected_round != receipt.applied_round
            {
                return Err(storage(
                    "different parameters for committed steering receipt",
                ));
            }
            tx.commit().await.map_err(database)?;
            return Ok(receipt);
        }

        if checkpoint.revision != expected_revision
            || checkpoint.state.round != expected_round
            || checkpoint.state.status != SessionStatus::Running
        {
            return Err(storage("checkpoint boundary changed"));
        }
        let revision = checkpoint
            .revision
            .checked_add(1)
            .ok_or_else(|| storage("checkpoint revision exhausted"))?;
        checkpoint.state.push_unique(TranscriptEntry::new(
            expected_round,
            Role::Human,
            claim.input().body(),
        ));
        checkpoint.state.applied_steering_ids.push(id.to_owned());
        let receipt = SteeringReceipt {
            checkpoint_revision: revision,
            applied_round: expected_round,
        };
        checkpoint.revision = revision;
        checkpoint.receipts.insert(id.to_owned(), receipt);
        self.write_checkpoint(&mut tx, checkpoint).await?;
        self.write_inbox(&mut tx, inbox).await?;
        tx.commit().await.map_err(database)?;
        Ok(receipt)
    }

    fn validate_session(&self, state: &SessionState) -> CoreResult<()> {
        let [_, project, _, session, _] = self.scope.keys();
        if state.session_id != session || state.project_id.as_deref() != Some(project) {
            return Err(storage("checkpoint does not belong to the bound session"));
        }
        Ok(())
    }

    pub(super) async fn read_checkpoint(
        &self,
        conn: &mut PgConnection,
    ) -> CoreResult<Option<SteeringCheckpoint>> {
        let [t, p, a, s, r] = self.scope.keys();
        let result: Option<Option<Vec<u8>>> = sqlx::query_scalar(
            "SELECT steering_checkpoint FROM public.agistack_agent_inboxes_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
        )
        .bind(t)
        .bind(p)
        .bind(a)
        .bind(s)
        .bind(r)
        .fetch_optional(conn)
        .await
        .map_err(database)?;
        let Some(bytes) = result.flatten() else {
            return Ok(None);
        };
        let checkpoint: SteeringCheckpoint = serde_json::from_slice(&bytes)
            .map_err(|_| storage("invalid steering checkpoint encoding"))?;
        self.validate_session(&checkpoint.state)?;
        let ids = &checkpoint.state.applied_steering_ids;
        // Only this bridge writes its revisions, consecutively. Check the
        // stored snapshot before returning it or projecting another input.
        if checkpoint.scope.each_ref().map(String::as_str) != self.scope.keys()
            || checkpoint.revision != checkpoint.receipts.len() as u64
            || ids.len() != checkpoint.receipts.len()
            || ids.iter().enumerate().any(|(index, id)| {
                checkpoint.receipt(id).is_none_or(|receipt| {
                    receipt.checkpoint_revision != index as u64 + 1
                        || receipt.applied_round != checkpoint.state.round
                })
            })
        {
            return Err(storage("inconsistent steering checkpoint"));
        }
        Ok(Some(checkpoint))
    }

    async fn write_checkpoint(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        checkpoint: SteeringCheckpoint,
    ) -> CoreResult<()> {
        let bytes = serde_json::to_vec(&checkpoint)
            .map_err(|_| storage("steering checkpoint encoding failed"))?;
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(storage("steering checkpoint exceeds the storage limit"));
        }
        let [t, p, a, s, r] = self.scope.keys();
        let updated = sqlx::query(
            "UPDATE public.agistack_agent_inboxes_v1 SET steering_checkpoint=$6
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
        )
        .bind(t)
        .bind(p)
        .bind(a)
        .bind(s)
        .bind(r)
        .bind(bytes)
        .execute(&mut **tx)
        .await
        .map_err(database)?;
        if updated.rows_affected() != 1 {
            return Err(storage("steering checkpoint row did not update"));
        }
        Ok(())
    }
}
