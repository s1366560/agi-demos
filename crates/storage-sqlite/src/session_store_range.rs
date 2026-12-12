//! Native O(tail) half-open range event loader `[start_seq, end_seq_exclusive)` for SQLite.

use agistack_core::agent::session::{SessionEventEnvelope, SessionSeq};
use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{params, Connection};

/// Load strictly events in `[start_seq, end_seq_exclusive)` across zero-copy segment
/// paths inside a single SQLite WAL read snapshot, skipping prefix segments entirely
/// via B-tree `MAX(offset_in_segment)` seeks.
pub(crate) fn load_events_range_on(
    conn: &Connection,
    session_id: &str,
    start_seq: SessionSeq,
    end_seq_exclusive: Option<SessionSeq>,
) -> CoreResult<Vec<SessionEventEnvelope>> {
    if end_seq_exclusive.is_some_and(|end| start_seq >= end) {
        return Ok(Vec::new());
    }

    let mut path_stmt = conn
        .prepare(
            "SELECT segment_id, event_limit
             FROM session_segment_paths
             WHERE session_id = ?1
             ORDER BY segment_order ASC",
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;
    let paths: Vec<(String, Option<i64>)> = path_stmt
        .query_map(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| CoreError::Storage(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CoreError::Storage(e.to_string()))?;

    let mut max_stmt = conn
        .prepare("SELECT MAX(offset_in_segment) FROM segment_events WHERE segment_id = ?1")
        .map_err(|e| CoreError::Storage(e.to_string()))?;
    let mut range_stmt = conn
        .prepare(
            "SELECT envelope_json FROM segment_events
             WHERE segment_id = ?1
               AND offset_in_segment >= ?2
               AND offset_in_segment < ?3
             ORDER BY offset_in_segment ASC",
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;

    let mut cursor: u64 = 0;
    let mut events = Vec::new();
    for (seg_id, limit) in paths {
        let max_offset: Option<i64> = max_stmt
            .query_row(params![&seg_id], |r| r.get(0))
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let seg_len = max_offset
            .and_then(|m| u64::try_from(m + 1).ok())
            .unwrap_or(0);
        let effective_len = limit.map_or(seg_len, |lim| seg_len.min(lim.max(0) as u64));
        let seg_start = cursor;
        let seg_end = cursor.saturating_add(effective_len);
        cursor = seg_end;

        if seg_end <= start_seq {
            continue;
        }
        if end_seq_exclusive.is_some_and(|end| seg_start >= end) {
            break;
        }
        let local_start = start_seq.saturating_sub(seg_start) as i64;
        let local_end = end_seq_exclusive.map_or(effective_len, |end| {
            end.min(seg_end).saturating_sub(seg_start)
        }) as i64;
        if local_start >= local_end {
            continue;
        }

        let jsons: Vec<String> = range_stmt
            .query_map(params![&seg_id, local_start, local_end], |r| r.get(0))
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        for raw in jsons {
            let ev: SessionEventEnvelope = serde_json::from_str(&raw)
                .map_err(|e| CoreError::Storage(format!("corrupt event json: {e}")))?;
            events.push(ev);
        }
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use agistack_core::agent::session::{
        ContentBlock, MessageSource, SessionEventPayload, SessionLog, SessionPersistencePort,
        SurfaceOp, TurnEndReason,
    };

    use crate::SqliteStore;

    #[tokio::test]
    async fn load_events_range_matches_full_load_across_single_and_forked_segments() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(&dir.path().join("range.db")).unwrap();
        let sessions = store.sessions();

        let mut parent = SessionLog::new("s-parent");
        for i in 0..5u64 {
            parent
                .append(
                    SessionEventPayload::UserMessage {
                        message_id: format!("p-{i}"),
                        content: vec![ContentBlock::Text {
                            text: format!("parent msg {i}"),
                        }],
                        source: MessageSource::User,
                    },
                    10 + i,
                    Some(SurfaceOp::Append),
                    vec![],
                    "g1",
                    false,
                )
                .unwrap();
        }
        parent
            .append(
                SessionEventPayload::TurnEnd {
                    turn: 1,
                    reason: TurnEndReason::Completed,
                },
                20,
                None,
                vec![],
                "g1",
                false,
            )
            .unwrap();
        sessions
            .append_events("s-parent", parent.events())
            .await
            .unwrap();

        // Zero-copy fork at inherited=4 (creates multi-segment path with event_limit = 4).
        assert!(sessions
            .fork_session_zero_copy("s-parent", "s-child", 4, 30)
            .await
            .unwrap());

        // Append 3 new events to child's own segment.
        let mut child_log =
            SessionLog::from_events("s-child", sessions.load_events("s-child").await.unwrap(), 4)
                .unwrap();
        let start_len = child_log.events().len();
        for j in 0..3u64 {
            child_log
                .append(
                    SessionEventPayload::UserMessage {
                        message_id: format!("c-{j}"),
                        content: vec![ContentBlock::Text {
                            text: format!("child msg {j}"),
                        }],
                        source: MessageSource::User,
                    },
                    40 + j,
                    Some(SurfaceOp::Append),
                    vec![],
                    "g2",
                    false,
                )
                .unwrap();
        }
        sessions
            .append_events("s-child", &child_log.events()[start_len..])
            .await
            .unwrap();

        for sid in ["s-parent", "s-child"] {
            let full = sessions.load_events(sid).await.unwrap();
            let total = full.len() as u64;
            for start in 0..=(total + 2) {
                let tail = sessions.load_events_range(sid, start, None).await.unwrap();
                let expected: Vec<_> = full.iter().filter(|e| e.seq >= start).cloned().collect();
                assert_eq!(tail, expected, "tail mismatch for {sid} start={start}");

                for end in 0..=(total + 2) {
                    let slice = sessions
                        .load_events_range(sid, start, Some(end))
                        .await
                        .unwrap();
                    let expected_slice: Vec<_> = full
                        .iter()
                        .filter(|e| e.seq >= start && e.seq < end)
                        .cloned()
                        .collect();
                    assert_eq!(
                        slice, expected_slice,
                        "slice mismatch for {sid} [{start}, {end})"
                    );
                }
            }
        }
    }
}
