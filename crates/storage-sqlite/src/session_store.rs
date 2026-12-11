//! Zero-copy segmented `SessionPersistencePort` + FTS5 session query over SQLite.
//!
//! Each session owns an ordered list of segment references in
//! `session_segment_paths`. Forking a session at `inherited_event_count`
//! copies only the parent's segment-path rows (capping the final segment with
//! `event_limit`) and attaches a fresh writable tail segment for the child —
//! duplicating zero event rows.

use std::sync::{Arc, Mutex};

use agistack_core::agent::session::{
    ContentBlock, SessionEventEnvelope, SessionEventPayload, SessionHeader, SessionMetaUpdate,
    SessionPersistencePort, SessionSeq,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchHit {
    pub session_id: String,
    pub seq: SessionSeq,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqliteSessionHeader {
    pub session_id: String,
    pub format_version: u32,
    pub parent_session_id: Option<String>,
    pub inherited_event_count: u64,
    pub agent_preset: Option<String>,
    pub title: Option<String>,
    pub workspace_root: Option<String>,
    pub pinned: bool,
    pub archived: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone)]
pub struct SqliteSessionStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSessionStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }

    /// Zero-copy fork: creates `child_session_id` referencing the parent's
    /// segments up to `inherited_event_count` without copying event payloads.
    pub fn fork_session(
        &self,
        parent_session_id: &str,
        child_session_id: &str,
        inherited_event_count: u64,
        now_ms: i64,
    ) -> CoreResult<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let tx = conn
            .transaction()
            .map_err(|e| CoreError::Storage(format!("sqlite tx begin: {e}")))?;

        let parent_paths: Vec<(i64, String, Option<i64>)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT segment_order, segment_id, event_limit
                     FROM session_segment_paths
                     WHERE session_id = ?1
                     ORDER BY segment_order ASC",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![parent_session_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| CoreError::Storage(e.to_string()))?);
            }
            out
        };

        let parent_workspace: Option<String> = tx
            .query_row(
                "SELECT workspace_root FROM session_headers WHERE session_id = ?1",
                params![parent_session_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .flatten();

        tx.execute(
            "INSERT INTO session_headers
             (session_id, format_version, parent_session_id, inherited_event_count, workspace_root, created_at_ms, updated_at_ms)
             VALUES (?1, 3, ?2, ?3, ?4, ?5, ?5)",
            params![
                child_session_id,
                parent_session_id,
                inherited_event_count as i64,
                parent_workspace,
                now_ms
            ],
        )
        .map_err(|e| CoreError::Storage(format!("insert child header: {e}")))?;

        let mut remaining = inherited_event_count as i64;
        let mut next_order = 0i64;
        for (_, seg_id, existing_limit) in parent_paths {
            if remaining <= 0 {
                break;
            }
            let seg_count: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM segment_events WHERE segment_id = ?1",
                    params![&seg_id],
                    |r| r.get(0),
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let effective = existing_limit.map_or(seg_count, |lim| lim.min(seg_count));
            let take = remaining.min(effective);
            tx.execute(
                "INSERT INTO session_segment_paths (session_id, segment_order, segment_id, event_limit)
                 VALUES (?1, ?2, ?3, ?4)",
                params![child_session_id, next_order, &seg_id, take],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
            remaining -= take;
            next_order += 1;
        }

        // Attach a fresh writable tail segment for the child's own events.
        let tail_seg = format!("seg-{}", Uuid::new_v4());
        tx.execute(
            "INSERT INTO session_segments (segment_id, created_at_ms) VALUES (?1, ?2)",
            params![&tail_seg, now_ms],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO session_segment_paths (session_id, segment_order, segment_id, event_limit)
             VALUES (?1, ?2, ?3, NULL)",
            params![child_session_id, next_order, &tail_seg],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;

        tx.commit()
            .map_err(|e| CoreError::Storage(format!("sqlite fork commit: {e}")))?;
        Ok(())
    }

    pub fn read_header(&self, session_id: &str) -> CoreResult<Option<SqliteSessionHeader>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        conn.query_row(
            "SELECT session_id, format_version, parent_session_id, inherited_event_count,
                    agent_preset, title, workspace_root, pinned, archived, created_at_ms, updated_at_ms
             FROM session_headers WHERE session_id = ?1",
            params![session_id],
            |r| {
                Ok(SqliteSessionHeader {
                    session_id: r.get(0)?,
                    format_version: r.get::<_, i64>(1)? as u32,
                    parent_session_id: r.get(2)?,
                    inherited_event_count: r.get::<_, i64>(3)? as u64,
                    agent_preset: r.get(4)?,
                    title: r.get(5)?,
                    workspace_root: r.get(6)?,
                    pinned: r.get::<_, i64>(7)? != 0,
                    archived: r.get::<_, i64>(8)? != 0,
                    created_at_ms: r.get(9)?,
                    updated_at_ms: r.get(10)?,
                })
            },
        )
        .optional()
        .map_err(|e| CoreError::Storage(e.to_string()))
    }

    /// Full-text search across session events via SQLite FTS5 (safely escaping user syntax).
    pub fn search_sessions(&self, query: &str, limit: usize) -> CoreResult<Vec<SessionSearchHit>> {
        let escaped = escape_fts5_query(query);
        if escaped.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT session_id, seq, snippet(session_events_fts, 2, '[', ']', '...', 16)
                 FROM session_events_fts
                 WHERE session_events_fts MATCH ?1
                 LIMIT ?2",
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![escaped, limit.max(1) as i64], |r| {
                Ok(SessionSearchHit {
                    session_id: r.get(0)?,
                    seq: r.get::<_, i64>(1)? as u64,
                    snippet: r.get(2)?,
                })
            })
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let mut hits = Vec::new();
        for row in rows {
            hits.push(row.map_err(|e| CoreError::Storage(e.to_string()))?);
        }
        Ok(hits)
    }
}

fn escape_fts5_query(raw: &str) -> String {
    raw.split_whitespace()
        .filter(|tok| !tok.is_empty())
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_search_text(payload: &SessionEventPayload) -> String {
    let blocks: &[ContentBlock] = match payload {
        SessionEventPayload::UserMessage { content, .. }
        | SessionEventPayload::AssistantMessage { content, .. }
        | SessionEventPayload::SystemMessage { content, .. }
        | SessionEventPayload::ToolResult { content, .. } => content,
        SessionEventPayload::ToolCall {
            name,
            raw_arguments,
            ..
        } => return format!("{name} {raw_arguments}"),
        _ => return String::new(),
    };
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            ContentBlock::SpillPreview { preview, .. } => Some(preview.as_str()),
            ContentBlock::ImageRef { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[async_trait]
impl SessionPersistencePort for SqliteSessionStore {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        if events.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let tx = conn
            .transaction()
            .map_err(|e| CoreError::Storage(e.to_string()))?;

        let now_ms = events.last().map(|e| e.timestamp_ms as i64).unwrap_or(0);

        // Determine current total event count across the session's segment path.
        let (tail_seg_id, current_len, tail_offset): (String, u64, i64) = {
            let paths: Vec<(i64, String, Option<i64>)> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT segment_order, segment_id, event_limit
                         FROM session_segment_paths
                         WHERE session_id = ?1
                         ORDER BY segment_order ASC",
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let rows = stmt
                    .query_map(params![session_id], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r.map_err(|e| CoreError::Storage(e.to_string()))?);
                }
                out
            };

            if paths.is_empty() {
                tx.execute(
                    "INSERT OR IGNORE INTO session_headers
                     (session_id, format_version, inherited_event_count, created_at_ms, updated_at_ms)
                     VALUES (?1, 3, 0, ?2, ?2)",
                    params![session_id, now_ms],
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;

                let seg_id = format!("seg-{}", Uuid::new_v4());
                tx.execute(
                    "INSERT INTO session_segments (segment_id, created_at_ms) VALUES (?1, ?2)",
                    params![&seg_id, now_ms],
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
                tx.execute(
                    "INSERT INTO session_segment_paths (session_id, segment_order, segment_id, event_limit)
                     VALUES (?1, 0, ?2, NULL)",
                    params![session_id, &seg_id],
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
                (seg_id, 0, 0)
            } else {
                let mut total = 0i64;
                let mut last_seg = String::new();
                let mut last_count = 0i64;
                for (_, seg_id, lim) in &paths {
                    let count: i64 = tx
                        .query_row(
                            "SELECT COUNT(*) FROM segment_events WHERE segment_id = ?1",
                            params![seg_id],
                            |r| r.get(0),
                        )
                        .map_err(|e| CoreError::Storage(e.to_string()))?;
                    let effective = lim.map_or(count, |l| l.min(count));
                    total += effective;
                    last_seg = seg_id.clone();
                    last_count = count;
                }
                // Ensure the last segment is writable (event_limit IS NULL).
                if paths.last().is_some_and(|(_, _, lim)| lim.is_some()) {
                    let next_ord = paths.last().map_or(0, |(o, _, _)| o + 1);
                    let seg_id = format!("seg-{}", Uuid::new_v4());
                    tx.execute(
                        "INSERT INTO session_segments (segment_id, created_at_ms) VALUES (?1, ?2)",
                        params![&seg_id, now_ms],
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                    tx.execute(
                        "INSERT INTO session_segment_paths (session_id, segment_order, segment_id, event_limit)
                         VALUES (?1, ?2, ?3, NULL)",
                        params![session_id, next_ord, &seg_id],
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                    (seg_id, total as u64, 0)
                } else {
                    (last_seg, total as u64, last_count)
                }
            }
        };

        for (idx, event) in events.iter().enumerate() {
            let expected = current_len + idx as u64;
            if event.seq != expected {
                return Err(CoreError::Storage(format!(
                    "expected seq {expected} for session {session_id}, got {}",
                    event.seq
                )));
            }
        }

        for (idx, event) in events.iter().enumerate() {
            let json = serde_json::to_string(event)
                .map_err(|e| CoreError::Storage(format!("serialize event: {e}")))?;
            let search_text = extract_search_text(&event.payload);
            let offset = tail_offset + idx as i64;
            tx.execute(
                "INSERT INTO segment_events
                 (segment_id, offset_in_segment, seq, timestamp_ms, envelope_json, search_text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    &tail_seg_id,
                    offset,
                    event.seq as i64,
                    event.timestamp_ms as i64,
                    &json,
                    &search_text
                ],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;

            if !search_text.is_empty() {
                tx.execute(
                    "INSERT INTO session_events_fts (session_id, seq, search_text) VALUES (?1, ?2, ?3)",
                    params![session_id, event.seq as i64, &search_text],
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            }
        }

        tx.execute(
            "UPDATE session_headers SET updated_at_ms = ?1 WHERE session_id = ?2",
            params![now_ms, session_id],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;

        tx.commit().map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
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

        let mut events = Vec::new();
        for (seg_id, limit) in paths {
            let mut ev_stmt = match limit {
                Some(_) => conn
                    .prepare(
                        "SELECT envelope_json FROM segment_events
                         WHERE segment_id = ?1
                         ORDER BY offset_in_segment ASC
                         LIMIT ?2",
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?,
                None => conn
                    .prepare(
                        "SELECT envelope_json FROM segment_events
                         WHERE segment_id = ?1
                         ORDER BY offset_in_segment ASC",
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?,
            };
            let jsons: Vec<String> = match limit {
                Some(lim) => ev_stmt
                    .query_map(params![&seg_id, lim], |r| r.get(0))
                    .map_err(|e| CoreError::Storage(e.to_string()))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| CoreError::Storage(e.to_string()))?,
                None => ev_stmt
                    .query_map(params![&seg_id], |r| r.get(0))
                    .map_err(|e| CoreError::Storage(e.to_string()))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| CoreError::Storage(e.to_string()))?,
            };
            for raw in jsons {
                let ev: SessionEventEnvelope = serde_json::from_str(&raw)
                    .map_err(|e| CoreError::Storage(format!("corrupt event json: {e}")))?;
                events.push(ev);
            }
        }
        Ok(events)
    }

    async fn read_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
        Ok(
            SqliteSessionStore::read_header(self, session_id)?.map(|h| SessionHeader {
                session_id: h.session_id,
                format_version: h.format_version,
                parent_session_id: h.parent_session_id,
                inherited_event_count: h.inherited_event_count,
                agent_preset: h.agent_preset,
                title: h.title,
                workspace_root: h.workspace_root,
                pinned: h.pinned,
                archived: h.archived,
                created_at_ms: h.created_at_ms.max(0) as u64,
                updated_at_ms: h.updated_at_ms.max(0) as u64,
            }),
        )
    }

    async fn write_header(&self, header: &SessionHeader) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        conn.execute(
            "INSERT INTO session_headers
             (session_id, format_version, parent_session_id, inherited_event_count,
              agent_preset, title, workspace_root, pinned, archived, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(session_id) DO UPDATE SET
               format_version = excluded.format_version,
               parent_session_id = COALESCE(session_headers.parent_session_id, excluded.parent_session_id),
               inherited_event_count = CASE
                 WHEN session_headers.inherited_event_count > 0 THEN session_headers.inherited_event_count
                 ELSE excluded.inherited_event_count
               END,
               agent_preset = COALESCE(excluded.agent_preset, session_headers.agent_preset),
               title = COALESCE(excluded.title, session_headers.title),
               workspace_root = COALESCE(session_headers.workspace_root, excluded.workspace_root),
               updated_at_ms = excluded.updated_at_ms",
            params![
                &header.session_id,
                header.format_version as i64,
                &header.parent_session_id,
                header.inherited_event_count as i64,
                &header.agent_preset,
                &header.title,
                &header.workspace_root,
                i64::from(header.pinned),
                i64::from(header.archived),
                header.created_at_ms as i64,
                header.updated_at_ms as i64,
            ],
        )
        .map_err(|e| CoreError::Storage(format!("write session header: {e}")))?;
        Ok(())
    }

    async fn fork_session_zero_copy(
        &self,
        parent_id: &str,
        child_id: &str,
        inherited_event_count: u64,
        now_ms: u64,
    ) -> CoreResult<bool> {
        self.fork_session(parent_id, child_id, inherited_event_count, now_ms as i64)?;
        Ok(true)
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let mut stmt = conn
            .prepare("SELECT session_id FROM session_headers ORDER BY pinned DESC, updated_at_ms DESC, session_id ASC")
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let ids = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .collect::<Result<Vec<String>, _>>()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(ids)
    }

    async fn search_sessions(
        &self,
        query: &str,
        limit: usize,
    ) -> CoreResult<Vec<(String, u64, String)>> {
        let hits = SqliteSessionStore::search_sessions(self, query, limit)?;
        Ok(hits
            .into_iter()
            .map(|h| (h.session_id, h.seq, h.snippet))
            .collect())
    }

    async fn rename_session(&self, session_id: &str, title: &str, now_ms: u64) -> CoreResult<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let changed = conn
            .execute(
                "UPDATE session_headers SET title = ?1, updated_at_ms = ?2 WHERE session_id = ?3",
                params![title, now_ms as i64, session_id],
            )
            .map_err(|e| CoreError::Storage(format!("rename session: {e}")))?;
        Ok(changed > 0)
    }

    async fn update_session_meta(
        &self,
        session_id: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        // Ensure a header row exists even for sessions created before their first turn.
        conn.execute(
            "INSERT INTO session_headers
             (session_id, format_version, inherited_event_count, created_at_ms, updated_at_ms)
             VALUES (?1, 3, 0, ?2, ?2)
             ON CONFLICT(session_id) DO NOTHING",
            params![session_id, now_ms as i64],
        )
        .map_err(|e| CoreError::Storage(format!("ensure session header: {e}")))?;

        let pinned_val = update.pinned.map(i64::from);
        let archived_val = update.archived.map(i64::from);
        let unpin_on_archive = update.archived == Some(true);
        let effective_pinned = if unpin_on_archive {
            Some(0i64)
        } else {
            pinned_val
        };
        let changed = conn
            .execute(
                "UPDATE session_headers
                 SET title = COALESCE(?1, title),
                     workspace_root = COALESCE(?2, workspace_root),
                     pinned = COALESCE(?3, pinned),
                     archived = COALESCE(?4, archived),
                     updated_at_ms = ?5
                 WHERE session_id = ?6",
                params![
                    update.title.as_deref(),
                    update.workspace_root.as_deref(),
                    effective_pinned,
                    archived_val,
                    now_ms as i64,
                    session_id,
                ],
            )
            .map_err(|e| CoreError::Storage(format!("update session meta: {e}")))?;
        Ok(changed > 0)
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let tx = conn
            .transaction()
            .map_err(|e| CoreError::Storage(format!("delete session tx: {e}")))?;
        let removed = tx
            .execute(
                "DELETE FROM session_headers WHERE session_id = ?1",
                params![session_id],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        for sql in [
            "DELETE FROM session_segment_paths WHERE session_id = ?1",
            "DELETE FROM session_events_fts WHERE session_id = ?1",
            "DELETE FROM spill_blobs WHERE session_id = ?1",
            "DELETE FROM attachments WHERE session_id = ?1",
            "DELETE FROM session_plans WHERE session_id = ?1",
            "DELETE FROM session_todos WHERE session_id = ?1",
            "DELETE FROM session_deliverables WHERE session_id = ?1",
            "DELETE FROM session_goals WHERE session_id = ?1",
        ] {
            tx.execute(sql, params![session_id])
                .map_err(|e| CoreError::Storage(e.to_string()))?;
        }
        // Reclaim segments no longer referenced by any active or forked session.
        tx.execute(
            "DELETE FROM segment_events
             WHERE segment_id NOT IN (SELECT DISTINCT segment_id FROM session_segment_paths)",
            [],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;
        tx.execute(
            "DELETE FROM session_segments
             WHERE segment_id NOT IN (SELECT DISTINCT segment_id FROM session_segment_paths)",
            [],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| CoreError::Storage(format!("delete session commit: {e}")))?;
        Ok(removed > 0)
    }

    async fn list_session_headers(&self) -> CoreResult<Vec<SessionHeader>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT session_id, format_version, parent_session_id, inherited_event_count,
                        agent_preset, title, workspace_root, pinned, archived, created_at_ms, updated_at_ms
                 FROM session_headers
                 ORDER BY pinned DESC, updated_at_ms DESC, session_id ASC",
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SessionHeader {
                    session_id: r.get(0)?,
                    format_version: r.get::<_, i64>(1)? as u32,
                    parent_session_id: r.get(2)?,
                    inherited_event_count: r.get::<_, i64>(3)?.max(0) as u64,
                    agent_preset: r.get(4)?,
                    title: r.get(5)?,
                    workspace_root: r.get(6)?,
                    pinned: r.get::<_, i64>(7)? != 0,
                    archived: r.get::<_, i64>(8)? != 0,
                    created_at_ms: r.get::<_, i64>(9)?.max(0) as u64,
                    updated_at_ms: r.get::<_, i64>(10)?.max(0) as u64,
                })
            })
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(rows)
    }
}

#[cfg(test)]
mod security_and_local_tests {
    use super::*;
    use agistack_core::agent::session::{
        ContentBlock, MessageSource, SessionEventPayload, SessionLog, SurfaceOp,
    };

    #[test]
    fn fts5_search_escapes_special_syntax_and_delete_session_gcs_orphan_segments() {
        futures::executor::block_on(async {
            let db = crate::SqliteStore::open_in_memory().unwrap();
            let store = db.sessions();
            let mut log = SessionLog::new("sess-fts-1");
            log.append(
                SessionEventPayload::UserMessage {
                    message_id: "m1".into(),
                    content: vec![ContentBlock::Text {
                        text: "hello foo:bar (test) world".into(),
                    }],
                    source: MessageSource::User,
                },
                1000,
                Some(SurfaceOp::Append),
                vec![],
                "g1",
                false,
            )
            .unwrap();
            store
                .append_events("sess-fts-1", log.events())
                .await
                .unwrap();

            // Malformed FTS5 syntax must not raise a SQL syntax error.
            let _ = store
                .search_sessions(r#"foo:bar "unclosed OR NOT (test) *"#, 10)
                .unwrap();
            let hits = store.search_sessions("foo:bar (test)", 10).unwrap();
            assert!(!hits.is_empty());

            // Deleting the session must GC its unreferenced segments and events.
            assert!(store.delete_session("sess-fts-1").await.unwrap());
            let conn = store.conn.lock().unwrap();
            let remaining_segs: i64 = conn
                .query_row("SELECT COUNT(*) FROM session_segments", [], |r| r.get(0))
                .unwrap();
            let remaining_events: i64 = conn
                .query_row("SELECT COUNT(*) FROM segment_events", [], |r| r.get(0))
                .unwrap();
            assert_eq!(remaining_segs, 0);
            assert_eq!(remaining_events, 0);
        });
    }
}
