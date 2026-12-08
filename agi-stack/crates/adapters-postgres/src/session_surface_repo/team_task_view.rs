//! Bounded, read-only TeamTask view of the exact scoped journal. This is
//! not a signed route, session-authorization policy, or legacy plan adapter.

use std::num::NonZeroU64;

use agistack_core::agent::{
    session::{SessionEventEnvelope, SessionEventPayload, SessionLog, TeamTaskStatus},
    team_task_board::TeamTaskBoard,
};
use agistack_core::CoreResult;
use serde::Serialize;
use sqlx::{types::Json, PgConnection};

use super::{storage, PgSessionSurfaceStore};

const MAX_EVENTS: i64 = 10_000;
const MAX_JOURNAL_BYTES: i64 = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct TeamTaskForkProof<'a> {
    /// From an authorized host's durable fork descriptor, never a page or
    /// user-provided parent ID. Parent and child must both be authorized.
    pub parent_session_id: &'a str,
    pub inherited_event_count: NonZeroU64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TeamTaskRead {
    Available { view: TeamTaskReadView },
    JournalMissing,
    ForkProofRequired,
    JournalTooLarge,
}

#[derive(Debug, Serialize)]
pub struct TeamTaskReadView {
    pub source: &'static str,
    pub session_id: String,
    pub next_seq: u64,
    pub tasks: Vec<TeamTaskReadRow>,
}

#[derive(Debug, Serialize)]
pub struct TeamTaskReadRow {
    pub id: String,
    pub revision: u64,
    pub subject: String,
    pub status: TeamTaskStatus,
    pub blocked_by: Vec<String>,
    pub ready: bool,
}

enum BoundedPrefix {
    Complete(Vec<SessionEventEnvelope>),
    TooLarge,
}

impl PgSessionSurfaceStore {
    /// The host must authorize this session read (and the parent's prefix for
    /// a fork) before calling. This adapter only binds the existing scoped DB
    /// queries. Snapshot consistency is checked against the authoritative head;
    /// a missing or too-large journal is not disguised as an empty board.
    pub async fn read_team_task_view(
        &self,
        session: &str,
        fork: Option<TeamTaskForkProof<'_>>,
    ) -> CoreResult<TeamTaskRead> {
        validate_id(session)?;
        if let Some(proof) = fork {
            validate_id(proof.parent_session_id)?;
            if proof.parent_session_id == session {
                return Err(storage("a session cannot be its own parent"));
            }
        }
        let mut tx = self.pool.begin().await.map_err(storage)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        let Some(head) = self.task_view_head(&mut tx, session).await? else {
            return Ok(TeamTaskRead::JournalMissing);
        };
        let BoundedPrefix::Complete(events) =
            self.task_view_prefix(&mut tx, session, head, true).await?
        else {
            return Ok(TeamTaskRead::JournalTooLarge);
        };
        let marker = events
            .iter()
            .rev()
            .find(|event| {
                matches!(
                    event.payload,
                    SessionEventPayload::SessionEndSeed { inherited: true }
                )
            })
            .map(|event| event.seq);
        let inherited = match (marker, fork) {
            (Some(_), None) => return Ok(TeamTaskRead::ForkProofRequired),
            (None, None) => 0,
            (Some(mark), Some(proof)) if mark != 0 && mark == proof.inherited_event_count.get() => {
                let end = i64::try_from(mark).map_err(storage)?;
                let Some(parent_head) = self
                    .task_view_head(&mut tx, proof.parent_session_id)
                    .await?
                else {
                    return Err(storage("authorized fork parent journal is missing"));
                };
                if parent_head < end {
                    return Err(storage(
                        "authorized fork parent does not contain the full prefix",
                    ));
                }
                let BoundedPrefix::Complete(parent) = self
                    .task_view_prefix(&mut tx, proof.parent_session_id, end, false)
                    .await?
                else {
                    return Ok(TeamTaskRead::JournalTooLarge);
                };
                if parent != events[..parent.len()] {
                    return Err(storage("fork prefix differs from its authorized parent"));
                }
                if SessionLog::from_events(proof.parent_session_id, parent, 0)?.is_in_open_turn() {
                    return Err(storage("fork prefix ends in an open turn"));
                }
                mark
            }
            _ => return Err(storage("fork proof does not match the recorded boundary")),
        };
        let log = SessionLog::from_events(session, events, inherited)?;
        let board = TeamTaskBoard::from_authorized_session(&log)?;
        let tasks = board
            .visible()
            .map(|task| TeamTaskReadRow {
                id: task.id.clone(),
                revision: task.revision,
                subject: task.subject.clone(),
                status: task.status,
                blocked_by: task.blocked_by.clone(),
                ready: board.is_ready(&task.id),
            })
            .collect();
        tx.commit().await.map_err(storage)?;
        Ok(TeamTaskRead::Available {
            view: TeamTaskReadView {
                source: "session-journal-v1",
                session_id: session.to_owned(),
                next_seq: u64::try_from(head).map_err(storage)?,
                tasks,
            },
        })
    }

    async fn task_view_head(
        &self,
        conn: &mut PgConnection,
        session: &str,
    ) -> CoreResult<Option<i64>> {
        sqlx::query_scalar(
            "SELECT next_seq FROM public.agistack_session_surface_heads_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(&self.account_id)
        .bind(session)
        .fetch_optional(conn)
        .await
        .map_err(storage)
    }

    async fn task_view_prefix(
        &self,
        conn: &mut PgConnection,
        session: &str,
        end: i64,
        full_journal: bool,
    ) -> CoreResult<BoundedPrefix> {
        if !(0..=MAX_EVENTS).contains(&end) {
            return Ok(BoundedPrefix::TooLarge);
        }
        if full_journal {
            let unexpected: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM public.agistack_session_surface_events_v1
                 WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND seq >= $5)",
            )
            .bind(&self.tenant_id).bind(&self.project_id).bind(&self.account_id).bind(session).bind(end)
            .fetch_one(&mut *conn).await.map_err(storage)?;
            if unexpected {
                return Err(storage(
                    "journal contains events beyond its authoritative head",
                ));
            }
        }
        let (count, bytes): (i64, i64) = sqlx::query_as(
            "SELECT count(*), COALESCE(sum(octet_length(envelope_json::text)), 0)
             FROM public.agistack_session_surface_events_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND seq < $5",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(&self.account_id)
        .bind(session)
        .bind(end)
        .fetch_one(&mut *conn)
        .await
        .map_err(storage)?;
        if count != end {
            return Err(storage("journal prefix is incomplete"));
        }
        if bytes > MAX_JOURNAL_BYTES {
            return Ok(BoundedPrefix::TooLarge);
        }
        let rows = sqlx::query_as::<_, (i64, Json<SessionEventEnvelope>)>(
            "SELECT seq, envelope_json FROM public.agistack_session_surface_events_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND seq < $5
             ORDER BY seq",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(&self.account_id)
        .bind(session)
        .bind(end)
        .fetch_all(conn)
        .await
        .map_err(storage)?;
        let mut events = Vec::with_capacity(rows.len());
        for (index, (seq, Json(event))) in rows.into_iter().enumerate() {
            if i64::try_from(index).ok() != Some(seq) || event.seq != index as u64 {
                return Err(storage("journal prefix sequence is inconsistent"));
            }
            events.push(event);
        }
        Ok(BoundedPrefix::Complete(events))
    }
}

fn validate_id(id: &str) -> CoreResult<()> {
    if id.trim().is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return Err(storage("invalid authorized session identity"));
    }
    Ok(())
}
