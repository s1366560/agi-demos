//! Opt-in durable implementation of the AgentInbox reference model.
//! One row lock serializes a run's transitions across native runtime
//! processes. No API endpoint, checkpoint writer, or plugin grants are added.

use std::num::NonZeroU64;

use agistack_core::agent::inbox::{
    AgentInbox, InboxClaim, InboxDisposition, InboxInput, InboxLane, InboxScope,
};
use agistack_core::{CoreError, CoreResult};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

mod allocation_receipt;
pub use allocation_receipt::{ExecutionAllocation, ExecutionAllocationRequest};
mod engine_checkpoint;
pub use engine_checkpoint::PgFencedCheckpointStore;
mod steering_checkpoint;
pub use steering_checkpoint::{SteeringCheckpoint, SteeringReceipt};

#[derive(Clone)]
pub struct PgAgentInbox {
    pool: PgPool,
    scope: InboxScope,
}

impl PgAgentInbox {
    pub fn for_authorized_run(pool: PgPool, scope: InboxScope) -> Self {
        Self { pool, scope }
    }

    /// Atomically allocate the successor after the host grants execution.
    /// A stale retry with the same predecessor cannot mint a second fence.
    /// Do not use the observed epoch alone as authorization to take a run.
    pub async fn take_execution(&self, expected: Option<NonZeroU64>) -> CoreResult<NonZeroU64> {
        self.mutate(|inbox| {
            if inbox.active_epoch() != expected {
                return Err(storage("execution fence compare-and-set failed"));
            }
            let next = expected
                .map_or(0, NonZeroU64::get)
                .checked_add(1)
                .and_then(NonZeroU64::new)
                .ok_or_else(|| storage("execution fence exhausted"))?;
            inbox.activate_epoch(next)?;
            Ok(next)
        })
        .await
    }

    pub async fn enqueue(
        &self,
        request_id: &str,
        lane: InboxLane,
        body: &str,
    ) -> CoreResult<InboxInput> {
        self.mutate(|inbox| inbox.enqueue(request_id, lane, body))
            .await
    }

    pub async fn claim_next(
        &self,
        lane: InboxLane,
        epoch: NonZeroU64,
    ) -> CoreResult<Option<InboxClaim>> {
        self.mutate(|inbox| inbox.claim_next(lane, epoch)).await
    }

    pub async fn settle(
        &self,
        claim: &InboxClaim,
        disposition: InboxDisposition,
    ) -> CoreResult<()> {
        let (mut tx, mut inbox) = self.lock_scope().await?;
        if claim.input().lane() == InboxLane::Steer
            && disposition == InboxDisposition::Applied
            && (self.read_checkpoint(&mut tx).await?.is_some()
                || self.engine_checkpoint_open(&mut tx).await?)
        {
            return Err(storage("steering must commit with its checkpoint"));
        }
        inbox.settle(claim, disposition)?;
        self.write_inbox(&mut tx, inbox).await?;
        tx.commit().await.map_err(database)
    }

    /// Allows an already-authorized host to recover a committed receipt after
    /// losing settlement acknowledgement. No body is returned.
    pub async fn disposition(&self, request_id: &str) -> CoreResult<Option<InboxDisposition>> {
        let [t, p, a, s, r] = self.scope.keys();
        let raw: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT snapshot FROM public.agistack_agent_inboxes_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
        )
        .bind(t).bind(p).bind(a).bind(s).bind(r)
        .fetch_optional(&self.pool).await.map_err(database)?;
        raw.map(|value| {
            self.decode(&value)
                .map(|inbox| inbox.disposition(request_id))
        })
        .transpose()
        .map(Option::flatten)
    }

    fn decode(&self, bytes: &[u8]) -> CoreResult<AgentInbox> {
        let json: Value =
            serde_json::from_slice(bytes).map_err(|_| storage("invalid snapshot encoding"))?;
        AgentInbox::restore_for_authorized_run(self.scope.clone(), json)
    }

    async fn mutate<T: Send>(
        &self,
        transition: impl FnOnce(&mut AgentInbox) -> CoreResult<T> + Send,
    ) -> CoreResult<T> {
        let (mut tx, mut inbox) = self.lock_scope().await?;
        let result = transition(&mut inbox)?;
        self.write_inbox(&mut tx, inbox).await?;
        tx.commit().await.map_err(database)?;
        Ok(result)
    }

    async fn lock_scope(&self) -> CoreResult<(Transaction<'_, Postgres>, AgentInbox)> {
        let [t, p, a, s, r] = self.scope.keys();
        let mut tx = self.pool.begin().await.map_err(database)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .map_err(database)?;
        let initial = encode(AgentInbox::new_for_authorized_run(self.scope.clone()))?;
        sqlx::query(
            "INSERT INTO public.agistack_agent_inboxes_v1
              (tenant_id,project_id,account_id,session_id,run_id,snapshot)
             VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
        )
        .bind(t)
        .bind(p)
        .bind(a)
        .bind(s)
        .bind(r)
        .bind(initial)
        .execute(&mut *tx)
        .await
        .map_err(database)?;
        let snapshot: Vec<u8> = sqlx::query_scalar(
            "SELECT snapshot FROM public.agistack_agent_inboxes_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5
             FOR UPDATE",
        )
        .bind(t)
        .bind(p)
        .bind(a)
        .bind(s)
        .bind(r)
        .fetch_one(&mut *tx)
        .await
        .map_err(database)?;
        Ok((tx, self.decode(&snapshot)?))
    }

    async fn write_inbox(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        inbox: AgentInbox,
    ) -> CoreResult<()> {
        let [t, p, a, s, r] = self.scope.keys();
        let updated = sqlx::query(
            "UPDATE public.agistack_agent_inboxes_v1 SET snapshot=$6
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
        )
        .bind(t).bind(p).bind(a).bind(s).bind(r).bind(encode(inbox)?)
        .execute(&mut **tx).await.map_err(database)?;
        if updated.rows_affected() != 1 {
            return Err(storage("scope row did not update"));
        }
        Ok(())
    }
}

// Use bytes instead of JSONB: PostgreSQL JSONB cannot round-trip embedded NUL
// in a JSON string, which the portable inbox accepts as exact input data.
fn encode(inbox: AgentInbox) -> CoreResult<Vec<u8>> {
    serde_json::to_vec(&inbox.into_storage_snapshot()?)
        .map_err(|_| storage("snapshot encoding failed"))
}

fn storage(reason: &str) -> CoreError {
    CoreError::Storage(format!("postgres Agent inbox: {reason}"))
}

fn database(_: sqlx::Error) -> CoreError {
    // Database diagnostics can contain input content; never propagate them
    // to an application or tool caller.
    storage("database operation failed")
}
