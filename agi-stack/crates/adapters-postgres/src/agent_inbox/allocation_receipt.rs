//! A trusted host can recover an unobserved owner-allocation result without
//! minting a second generation or restoring a superseded one.

use std::num::NonZeroU64;

use agistack_core::CoreResult;
use sqlx::FromRow;

use super::{database, storage, PgAgentInbox};

const MAX_ALLOCATION_RECEIPTS: i64 = 256;

#[derive(Clone, Copy)]
pub struct ExecutionAllocationRequest<'a> {
    /// Stable ID from the host's admitted execution request, not a plugin
    /// input or an API capability. Retry the original request after ambiguity.
    pub request_id: &'a str,
    /// Verified worker identity supplied by the trusted host.
    pub worker_id: &'a str,
    pub expected_predecessor: Option<NonZeroU64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionAllocation {
    Current(NonZeroU64),
    /// A durable allocation once succeeded but no longer grants a token.
    Superseded,
}

#[derive(FromRow)]
struct StoredAllocation {
    worker_id: String,
    predecessor: Option<Vec<u8>>,
    allocated: Vec<u8>,
}

impl PgAgentInbox {
    /// Narrow alternative to the simple CAS allocator for a host that can
    /// supply a stable admitted request and verified worker identity.
    /// Do not use a receipt or its request ID to grant authority; authorize
    /// at the host as before and fence every subsequent operation separately.
    pub async fn take_execution_with_receipt(
        &self,
        request: ExecutionAllocationRequest<'_>,
    ) -> CoreResult<ExecutionAllocation> {
        if !valid_id(request.request_id) || !valid_id(request.worker_id) {
            return Err(storage("invalid allocation request or worker identity"));
        }
        let [t, p, a, s, r] = self.scope.keys();
        let (mut tx, mut inbox) = self.lock_scope().await?;
        let active = inbox.active_epoch();
        let found: Option<StoredAllocation> = sqlx::query_as(
            "SELECT worker_id, predecessor, allocated
             FROM public.agistack_agent_inbox_allocation_receipts_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4
               AND run_id=$5 AND request_id=$6",
        )
        .bind(t)
        .bind(p)
        .bind(a)
        .bind(s)
        .bind(r)
        .bind(request.request_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?;
        if let Some(receipt) = found {
            let prior = receipt
                .predecessor
                .as_deref()
                .map(decode_fence)
                .transpose()?;
            let allocated = decode_fence(&receipt.allocated)?;
            if receipt.worker_id != request.worker_id || prior != request.expected_predecessor {
                return Err(storage(
                    "allocation receipt does not match the admitted request",
                ));
            }
            if successor(prior)? != allocated || active.is_none_or(|epoch| epoch < allocated) {
                return Err(storage("allocation receipt and current fence disagree"));
            }
            tx.commit().await.map_err(database)?;
            return Ok(if active == Some(allocated) {
                ExecutionAllocation::Current(allocated)
            } else {
                ExecutionAllocation::Superseded
            });
        }

        if active != request.expected_predecessor {
            return Err(storage("execution fence compare-and-set failed"));
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.agistack_agent_inbox_allocation_receipts_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
        )
        .bind(t)
        .bind(p)
        .bind(a)
        .bind(s)
        .bind(r)
        .fetch_one(&mut *tx)
        .await
        .map_err(database)?;
        if count >= MAX_ALLOCATION_RECEIPTS {
            return Err(storage("run allocation receipt limit reached"));
        }
        let next = successor(active)?;
        inbox.activate_epoch(next)?;
        self.write_inbox(&mut tx, inbox).await?;
        sqlx::query(
            "INSERT INTO public.agistack_agent_inbox_allocation_receipts_v1
              (tenant_id,project_id,account_id,session_id,run_id,request_id,worker_id,predecessor,allocated)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        )
        .bind(t)
        .bind(p)
        .bind(a)
        .bind(s)
        .bind(r)
        .bind(request.request_id)
        .bind(request.worker_id)
        .bind(active.map(|epoch| epoch.get().to_be_bytes().to_vec()))
        .bind(next.get().to_be_bytes().as_slice())
        .execute(&mut *tx)
        .await
        .map_err(database)?;
        tx.commit().await.map_err(database)?;
        Ok(ExecutionAllocation::Current(next))
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn decode_fence(bytes: &[u8]) -> CoreResult<NonZeroU64> {
    bytes
        .try_into()
        .ok()
        .map(u64::from_be_bytes)
        .and_then(NonZeroU64::new)
        .ok_or_else(|| storage("invalid stored execution fence"))
}

fn successor(active: Option<NonZeroU64>) -> CoreResult<NonZeroU64> {
    active
        .map_or(0, NonZeroU64::get)
        .checked_add(1)
        .and_then(NonZeroU64::new)
        .ok_or_else(|| storage("execution fence exhausted"))
}
