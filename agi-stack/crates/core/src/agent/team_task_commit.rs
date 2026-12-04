//! Compare-and-append of a TeamTask snapshot into the existing append-only
//! authoritative scoped journal. No second task store or new grants.

use crate::{CoreError, CoreResult};

use super::{
    session::{
        SessionEventPayload, SessionLog, SessionPersistencePort, SessionSeq, TeamTaskSnapshot,
    },
    team_task_board::TeamTaskBoard,
};

pub struct TeamTaskCommitRequest<'a> {
    pub session_id: &'a str,
    /// Verified metadata from the host's durable fork descriptor, or zero
    /// for a root session. The recorded fork seed is corroborated on replay.
    pub inherited_event_count: u64,
    pub expected_revision: Option<u64>,
    pub snapshot: &'a TeamTaskSnapshot,
    pub generation_digest: &'a str,
    pub timestamp_ms: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TeamTaskCommit {
    Appended { seq: SessionSeq },
    AlreadyCommitted { seq: SessionSeq },
}

fn invalid(reason: &str) -> CoreError {
    CoreError::Plan(format!("team task commit: {reason}"))
}

/// Invoke with an already-authorized scoped journal and trusted generation.
/// The journal's atomic tail compare-and-append is the only write commit
/// point. Reading a newer tail never retries an ambiguous write on its own.
pub async fn commit_team_task(
    journal: &dyn SessionPersistencePort,
    request: TeamTaskCommitRequest<'_>,
) -> CoreResult<TeamTaskCommit> {
    if request.session_id.trim().is_empty()
        || request.session_id.len() > 256
        || request.session_id.chars().any(char::is_control)
        || request.generation_digest.trim().is_empty()
        || request.generation_digest.len() > 256
        || request.generation_digest.chars().any(char::is_control)
        || request
            .expected_revision
            .map_or(Some(1), |old| old.checked_add(1))
            != Some(request.snapshot.revision)
    {
        return Err(invalid("invalid authored session, generation, or revision"));
    }
    let (mut log, mut board) = read(journal, &request).await?;
    if let Some(seq) = recorded(&log, &request)? {
        return Ok(TeamTaskCommit::AlreadyCommitted { seq });
    }
    board.compare_and_set(request.expected_revision, request.snapshot.clone())?;
    let event = log.append(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: request.snapshot.clone(),
        },
        request.timestamp_ms,
        None,
        vec![],
        request.generation_digest,
        false,
    )?;
    match journal
        .append_events(request.session_id, std::slice::from_ref(&event))
        .await
    {
        Ok(()) => Ok(TeamTaskCommit::Appended { seq: event.seq }),
        Err(failure) => {
            // The response might have been lost after commit, or another
            // identical writer won. Return only a verified immutable receipt.
            // A failed recovery read proves nothing and must not rewrite.
            let Ok((after, _)) = read(journal, &request).await else {
                return Err(failure);
            };
            match recorded(&after, &request)? {
                Some(seq) => Ok(TeamTaskCommit::AlreadyCommitted { seq }),
                None => Err(failure),
            }
        }
    }
}

async fn read(
    journal: &dyn SessionPersistencePort,
    request: &TeamTaskCommitRequest<'_>,
) -> CoreResult<(SessionLog, TeamTaskBoard)> {
    let log = SessionLog::from_events(
        request.session_id,
        journal.load_events(request.session_id).await?,
        request.inherited_event_count,
    )?;
    let board = TeamTaskBoard::from_authorized_session(&log)?;
    Ok((log, board))
}

fn recorded(
    log: &SessionLog,
    request: &TeamTaskCommitRequest<'_>,
) -> CoreResult<Option<SessionSeq>> {
    for event in log
        .iter_events()
        .filter(|event| event.seq >= log.inherited_event_count())
    {
        if let SessionEventPayload::TeamTaskUpdated { snapshot } = &event.payload {
            if snapshot.id == request.snapshot.id && snapshot.revision == request.snapshot.revision
            {
                if snapshot == request.snapshot
                    && event.generation_digest == request.generation_digest
                {
                    return Ok(Some(event.seq));
                }
                return Err(invalid(
                    "task revision was committed with different content or generation",
                ));
            }
        }
    }
    Ok(None)
}
