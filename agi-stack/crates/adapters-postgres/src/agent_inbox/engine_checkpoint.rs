//! General checkpoint writes for an explicitly fenced ReAct engine. No live
//! host registration and no external effect exactly-once guarantee.

use std::{
    num::NonZeroU64,
    sync::atomic::{AtomicU64, Ordering},
};

use agistack_core::{
    agent::{
        inbox::{AgentInbox, InboxDisposition, InboxLane},
        ReActControl, Role, RunDirective, SessionState, SessionStatus, SteeringInstruction,
        TranscriptEntry,
    },
    ports::{CheckpointStore, CoreError, CoreResult},
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;

use super::{database, PgAgentInbox};

const MAX_CHECKPOINT_BYTES: usize = 32 * 1024 * 1024;

/// One driver handle for a host-authorized execution. The local revision
/// cannot be advanced by reads; reopen explicitly after a lost write receipt.
pub struct PgFencedCheckpointStore {
    inbox: PgAgentInbox,
    epoch: NonZeroU64,
    revision: AtomicU64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredCheckpoint {
    version: u32,
    scope: [String; 5],
    revision: u64,
    state: SessionState,
}

impl PgAgentInbox {
    /// Construct only after the host admits the exact run and claims its
    /// current epoch. Opening does not extend the allocated fence.
    pub async fn open_fenced_checkpoint(
        &self,
        epoch: NonZeroU64,
    ) -> CoreResult<PgFencedCheckpointStore> {
        let (mut tx, inbox) = self.lock_scope().await?;
        require_fence(inbox.active_epoch(), epoch)?;
        if self.read_checkpoint(&mut tx).await?.is_some() {
            return Err(error("separate steering checkpoint already installed"));
        }
        let stored = read(self, &mut tx).await?;
        let revision = stored.map_or(0, |checkpoint| checkpoint.revision);
        if !self.engine_checkpoint_open(&mut tx).await? {
            let [t, p, a, s, r] = self.scope.keys();
            let updated = sqlx::query(
                "UPDATE public.agistack_agent_inboxes_v1 SET engine_checkpoint_open=TRUE
                 WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
            )
            .bind(t).bind(p).bind(a).bind(s).bind(r).execute(&mut *tx).await.map_err(database)?;
            if updated.rows_affected() != 1 {
                return Err(error("could not select the engine checkpoint mode"));
            }
        }
        tx.commit().await.map_err(database)?;
        Ok(PgFencedCheckpointStore {
            inbox: self.clone(),
            epoch,
            revision: AtomicU64::new(revision),
        })
    }

    pub(super) async fn engine_checkpoint_open(&self, conn: &mut PgConnection) -> CoreResult<bool> {
        let [t, p, a, s, r] = self.scope.keys();
        sqlx::query_scalar(
            "SELECT engine_checkpoint_open FROM public.agistack_agent_inboxes_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
        ).bind(t).bind(p).bind(a).bind(s).bind(r)
         .fetch_one(conn).await.map_err(database)
    }
}

fn error(reason: &str) -> CoreError {
    CoreError::Checkpoint(format!("fenced ReAct checkpoint: {reason}"))
}

fn require_fence(active: Option<NonZeroU64>, epoch: NonZeroU64) -> CoreResult<()> {
    if active == Some(epoch) {
        Ok(())
    } else {
        Err(error("execution fence is no longer current"))
    }
}

fn require_identity(inbox: &PgAgentInbox, session: &str, project: Option<&str>) -> CoreResult<()> {
    let [_, expected_project, _, expected_session, _] = inbox.scope.keys();
    if session == expected_session && project == Some(expected_project) {
        Ok(())
    } else {
        Err(error("session or project does not match host binding"))
    }
}

async fn read(
    inbox: &PgAgentInbox,
    conn: &mut PgConnection,
) -> CoreResult<Option<StoredCheckpoint>> {
    let [t, p, a, s, r] = inbox.scope.keys();
    let raw: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT engine_checkpoint FROM public.agistack_agent_inboxes_v1
         WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
    )
    .bind(t)
    .bind(p)
    .bind(a)
    .bind(s)
    .bind(r)
    .fetch_one(conn)
    .await
    .map_err(database)?;
    let Some(raw) = raw else { return Ok(None) };
    let checkpoint: StoredCheckpoint =
        serde_json::from_slice(&raw).map_err(|_| error("invalid stored checkpoint encoding"))?;
    if checkpoint.version != 1
        || checkpoint.revision == 0
        || checkpoint.scope.each_ref().map(String::as_str) != inbox.scope.keys()
    {
        return Err(error("invalid stored checkpoint identity or revision"));
    }
    require_identity(
        inbox,
        &checkpoint.state.session_id,
        checkpoint.state.project_id.as_deref(),
    )?;
    Ok(Some(checkpoint))
}

impl PgFencedCheckpointStore {
    fn require_session(&self, session_id: &str) -> CoreResult<()> {
        let [_, project, _, _, _] = self.inbox.scope.keys();
        require_identity(&self.inbox, session_id, Some(project))
    }

    /// Ordinary checkpoint saves keep prior steering IDs. Adding one is
    /// admitted only if it is the precisely claimed Human transition.
    fn prepare_steering(
        &self,
        inbox: &mut AgentInbox,
        previous: Option<&StoredCheckpoint>,
        candidate: &SessionState,
    ) -> CoreResult<bool> {
        let ids = previous.map_or(&[][..], |before| {
            before.state.applied_steering_ids.as_slice()
        });
        let [id] = candidate
            .applied_steering_ids
            .as_slice()
            .strip_prefix(ids)
            .ok_or_else(|| error("existing steering IDs changed"))?
        else {
            if candidate.applied_steering_ids.as_slice() == ids {
                return Ok(false);
            }
            return Err(error("checkpoint may apply only one steering input"));
        };
        let claim = inbox
            .claimed_head(InboxLane::Steer, self.epoch)?
            .filter(|claimed| claimed.input().request_id() == id)
            .ok_or_else(|| error("no matching claimed steering input"))?;
        let mut expected = previous.map_or_else(
            || {
                SessionState::new(
                    &candidate.session_id,
                    &candidate.goal,
                    candidate.project_id.as_deref(),
                )
            },
            |before| before.state.clone(),
        );
        if expected.status != SessionStatus::Running {
            return Err(error("only running sessions can apply steering"));
        }
        expected.push_unique(TranscriptEntry::new(
            expected.round,
            Role::Human,
            claim.input().body(),
        ));
        expected.applied_steering_ids.push(id.to_owned());
        if expected != *candidate {
            return Err(error(
                "steering projection is not the expected Human transition",
            ));
        }
        inbox.settle(&claim, InboxDisposition::Applied)?;
        Ok(true)
    }

    fn require_revision(&self, stored: Option<&StoredCheckpoint>) -> CoreResult<u64> {
        let expected = self.revision.load(Ordering::Acquire);
        if expected == stored.map_or(0, |checkpoint| checkpoint.revision) {
            Ok(expected)
        } else {
            Err(error(
                "checkpoint revision changed; reopen under current authority",
            ))
        }
    }
}

#[async_trait]
impl CheckpointStore for PgFencedCheckpointStore {
    async fn save(&self, state: &SessionState) -> CoreResult<()> {
        require_identity(&self.inbox, &state.session_id, state.project_id.as_deref())?;
        let (mut tx, mut authority) = self.inbox.lock_scope().await?;
        require_fence(authority.active_epoch(), self.epoch)?;
        let before = read(&self.inbox, &mut tx).await?;
        let expected = self.require_revision(before.as_ref())?;
        let steering = self.prepare_steering(&mut authority, before.as_ref(), state)?;
        if before
            .as_ref()
            .is_some_and(|old| state.round < old.state.round)
        {
            return Err(error("checkpoint round cannot move backward"));
        }
        let revision = expected
            .checked_add(1)
            .ok_or_else(|| error("checkpoint revision exhausted"))?;
        let bytes = serde_json::to_vec(&StoredCheckpoint {
            version: 1,
            scope: self.inbox.scope.keys().map(str::to_owned),
            revision,
            state: state.clone(),
        })
        .map_err(|_| error("invalid checkpoint encoding"))?;
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(error("checkpoint exceeds its storage limit"));
        }
        let [t, p, a, s, r] = self.inbox.scope.keys();
        let updated = sqlx::query(
            "UPDATE public.agistack_agent_inboxes_v1 SET engine_checkpoint=$6
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND run_id=$5",
        )
        .bind(t).bind(p).bind(a).bind(s).bind(r).bind(bytes)
        .execute(&mut *tx).await.map_err(database)?;
        if updated.rows_affected() != 1 {
            return Err(error("checkpoint row did not update"));
        }
        if steering {
            self.inbox.write_inbox(&mut tx, authority).await?;
        }
        tx.commit().await.map_err(database)?;
        self.revision.fetch_max(revision, Ordering::AcqRel);
        Ok(())
    }

    async fn load(&self, session_id: &str) -> CoreResult<Option<SessionState>> {
        self.require_session(session_id)?;
        let (mut tx, authority) = self.inbox.lock_scope().await?;
        require_fence(authority.active_epoch(), self.epoch)?;
        let result = read(&self.inbox, &mut tx).await?;
        self.require_revision(result.as_ref())?;
        tx.commit().await.map_err(database)?;
        Ok(result.map(|checkpoint| checkpoint.state))
    }

    async fn delete(&self, _: &str) -> CoreResult<()> {
        Err(error("driver may not delete a durable run checkpoint"))
    }
}

#[async_trait]
impl ReActControl for PgFencedCheckpointStore {
    async fn directive(&self, session_id: &str, _: u64) -> CoreResult<RunDirective> {
        self.require_session(session_id)?;
        let pending = self.inbox.claim_next(InboxLane::Steer, self.epoch).await?;
        Ok(match pending {
            Some(claim) => RunDirective::Steer(SteeringInstruction {
                id: claim.input().request_id().to_owned(),
                content: claim.input().body().to_owned(),
            }),
            None => RunDirective::Continue,
        })
    }

    // ReAct calls this after save. The write already committed with the
    // inbox settlement; this check is read-only and cannot project twice.
    async fn acknowledge_steering(
        &self,
        session_id: &str,
        instruction_id: &str,
        round: u64,
    ) -> CoreResult<()> {
        self.require_session(session_id)?;
        let (mut tx, authority) = self.inbox.lock_scope().await?;
        require_fence(authority.active_epoch(), self.epoch)?;
        let checkpoint = read(&self.inbox, &mut tx).await?;
        self.require_revision(checkpoint.as_ref())?;
        let committed = checkpoint.is_some_and(|checkpoint| {
            checkpoint.state.round == round
                && checkpoint
                    .state
                    .applied_steering_ids
                    .iter()
                    .any(|id| id == instruction_id)
        });
        if !committed || authority.disposition(instruction_id) != Some(InboxDisposition::Applied) {
            return Err(error("steering receipt is not committed at this boundary"));
        }
        tx.commit().await.map_err(database)
    }
}
