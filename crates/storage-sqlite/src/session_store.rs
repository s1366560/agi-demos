//! Zero-copy segmented `SessionPersistencePort` + FTS5 session query over SQLite.
//!
//! Each session owns an ordered list of segment references in
//! `session_segment_paths`. Forking a session at `inherited_event_count`
//! copies only the parent's segment-path rows (capping the final segment with
//! `event_limit`) and attaches a fresh writable tail segment for the child —
//! duplicating zero event rows.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agistack_core::agent::session::{
    ContentBlock, SessionEventEnvelope, SessionEventPayload, SessionHeader, SessionMetaUpdate,
    SessionPersistencePort, SessionSeq, SessionWorkspaceBinding,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::pool::SqliteDb;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchHit {
    pub session_id: String,
    pub seq: SessionSeq,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqliteSessionHeader {
    #[serde(default)]
    pub visibility: agistack_core::agent::session::SessionVisibility,
    pub session_id: String,
    pub tenant_id: String,
    pub format_version: u32,
    pub parent_session_id: Option<String>,
    pub inherited_event_count: u64,
    pub agent_preset: Option<String>,
    pub title: Option<String>,
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub workspace_binding: Option<SessionWorkspaceBinding>,
    pub pinned: bool,
    pub archived: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

pub(crate) fn normalize_tenant_id(raw: Option<String>) -> String {
    match raw {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => "default".to_string(),
    }
}

fn map_sqlite_header(r: &rusqlite::Row<'_>) -> rusqlite::Result<SqliteSessionHeader> {
    Ok(SqliteSessionHeader {
        visibility: agistack_storage_migrations::decode(&r.get::<_, String>(12)?),
        session_id: r.get(0)?,
        tenant_id: normalize_tenant_id(r.get::<_, Option<String>>(1)?),
        format_version: r.get::<_, i64>(2)? as u32,
        parent_session_id: r.get(3)?,
        inherited_event_count: r.get::<_, i64>(4)?.max(0) as u64,
        agent_preset: r.get(5)?,
        title: r.get(6)?,
        workspace_root: r.get(7)?,
        workspace_binding: r
            .get::<_, Option<String>>(13)?
            .map(|raw| {
                serde_json::from_str(&raw).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        13,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })
            })
            .transpose()?,
        pinned: r.get::<_, i64>(8)? != 0,
        archived: r.get::<_, i64>(9)? != 0,
        created_at_ms: r.get(10)?,
        updated_at_ms: r.get(11)?,
    })
}

impl From<SqliteSessionHeader> for SessionHeader {
    fn from(h: SqliteSessionHeader) -> Self {
        Self {
            visibility: h.visibility,
            session_id: h.session_id,
            tenant_id: h.tenant_id,
            format_version: h.format_version,
            parent_session_id: h.parent_session_id,
            inherited_event_count: h.inherited_event_count,
            agent_preset: h.agent_preset,
            title: h.title,
            workspace_root: h.workspace_root,
            workspace_binding: h.workspace_binding,
            pinned: h.pinned,
            archived: h.archived,
            created_at_ms: h.created_at_ms.max(0) as u64,
            updated_at_ms: h.updated_at_ms.max(0) as u64,
        }
    }
}

#[derive(Clone)]
pub struct SqliteSessionStore {
    db: SqliteDb,
    blobs_dir: Option<PathBuf>,
}

impl SqliteSessionStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            db: SqliteDb::from_writer(conn),
            blobs_dir: None,
        }
    }

    pub(crate) fn from_db(db: SqliteDb, blobs_dir: Option<PathBuf>) -> Self {
        Self { db, blobs_dir }
    }

    pub fn with_blobs_dir(mut self, blobs_dir: PathBuf) -> Self {
        self.blobs_dir = Some(blobs_dir);
        self
    }

    #[cfg(test)]
    pub(crate) fn conn(&self) -> &Arc<Mutex<Connection>> {
        self.db.writer()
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
        self.db.write_sync(|conn| {
            crate::session_store_tenant::fork_session_tx(
                conn,
                parent_session_id,
                None,
                child_session_id,
                inherited_event_count,
                now_ms,
            )
        })
    }

    pub fn read_header(&self, session_id: &str) -> CoreResult<Option<SqliteSessionHeader>> {
        self.db.read_sync(|conn| read_header_on(conn, session_id))
    }

    /// Full-text search across session events via SQLite FTS5 (safely escaping user syntax).
    pub fn search_sessions(&self, query: &str, limit: usize) -> CoreResult<Vec<SessionSearchHit>> {
        self.db
            .read_sync(|conn| search_sessions_on(conn, query, None, limit))
    }

    /// Full-text search restricted to sessions owned by `tenant_id`.
    pub fn search_sessions_for_tenant(
        &self,
        query: &str,
        tenant_id: &str,
        limit: usize,
    ) -> CoreResult<Vec<SessionSearchHit>> {
        let target = normalize_tenant_id(Some(tenant_id.to_string()));
        self.db
            .read_sync(|conn| search_sessions_on(conn, query, Some(&target), limit))
    }
}

fn read_header_on(conn: &Connection, session_id: &str) -> CoreResult<Option<SqliteSessionHeader>> {
    conn.query_row(
        "SELECT session_id, tenant_id, format_version, parent_session_id, inherited_event_count,
                agent_preset, title, workspace_root, pinned, archived, created_at_ms, updated_at_ms, visibility, workspace_binding
         FROM session_headers WHERE session_id = ?1",
        params![session_id],
        map_sqlite_header,
    )
    .optional()
    .map_err(|e| CoreError::Storage(e.to_string()))
}

fn search_sessions_on(
    conn: &Connection,
    query: &str,
    tenant_id: Option<&str>,
    limit: usize,
) -> CoreResult<Vec<SessionSearchHit>> {
    let escaped = escape_fts5_query(query);
    if escaped.is_empty() {
        return Ok(Vec::new());
    }
    let lim = limit.max(1) as i64;
    let map_hit = |r: &rusqlite::Row<'_>| -> rusqlite::Result<SessionSearchHit> {
        Ok(SessionSearchHit {
            session_id: r.get(0)?,
            seq: r.get::<_, i64>(1)? as u64,
            snippet: r.get(2)?,
        })
    };
    let hits = if let Some(tid) = tenant_id {
        let mut stmt = conn
            .prepare(
                "SELECT session_events_fts.session_id, session_events_fts.seq,
                        snippet(session_events_fts, 2, '[', ']', '...', 16)
                 FROM session_events_fts
                 INNER JOIN session_headers ON session_headers.session_id = session_events_fts.session_id
                 WHERE session_events_fts MATCH ?1 AND session_headers.tenant_id = ?2 AND session_headers.visibility = ''
                 LIMIT ?3",
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![escaped, tid, lim], map_hit)
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        rows
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT session_id, seq, snippet(session_events_fts, 2, '[', ']', '...', 16)
                 FROM session_events_fts
                 WHERE session_events_fts MATCH ?1
                  AND EXISTS(SELECT 1 FROM session_headers h WHERE h.session_id=session_events_fts.session_id AND h.visibility='')
                 LIMIT ?2",
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![escaped, lim], map_hit)
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        rows
    };
    Ok(hits)
}

fn escape_fts5_query(raw: &str) -> String {
    let cleaned = raw.replace('\0', "");
    cleaned
        .split_whitespace()
        .filter(|tok| !tok.is_empty())
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn extract_search_text(payload: &SessionEventPayload) -> String {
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
            ContentBlock::ImageRef { .. } | ContentBlock::Thinking { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn exec_header_insert(
    conn: &Connection,
    sql: &str,
    header: &SessionHeader,
) -> rusqlite::Result<usize> {
    let tenant_id = normalize_tenant_id(Some(header.tenant_id.clone()));
    conn.execute(
        sql,
        params![
            &header.session_id,
            &tenant_id,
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
            agistack_storage_migrations::encode(&header.visibility),
            header
                .workspace_binding
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?,
        ],
    )
}

#[async_trait]
impl SessionPersistencePort for SqliteSessionStore {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        let session_id = session_id.to_string();
        let events = events.to_vec();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::append_events_tx(conn, &session_id, None, &events)
            })
            .await
    }

    async fn append_events_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        let session_id = session_id.to_string();
        let expected_tenant = expected_tenant.to_string();
        let events = events.to_vec();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::append_events_tx(
                    conn,
                    &session_id,
                    Some(&expected_tenant),
                    &events,
                )
            })
            .await
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        let session_id = session_id.to_string();
        self.db
            .read_snapshot_async(move |conn| {
                let mut path_stmt = conn
                    .prepare(
                        "SELECT segment_id, event_limit
                         FROM session_segment_paths
                         WHERE session_id = ?1
                         ORDER BY segment_order ASC",
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let paths: Vec<(String, Option<i64>)> = path_stmt
                    .query_map(params![&session_id], |r| Ok((r.get(0)?, r.get(1)?)))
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
            })
            .await
    }

    async fn load_events_range(
        &self,
        session_id: &str,
        start_seq: agistack_core::agent::session::SessionSeq,
        end_seq_exclusive: Option<agistack_core::agent::session::SessionSeq>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        let session_id = session_id.to_string();
        self.db
            .read_snapshot_async(move |conn| {
                crate::session_store_range::load_events_range_on(
                    conn,
                    &session_id,
                    start_seq,
                    end_seq_exclusive,
                )
            })
            .await
    }

    async fn read_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
        let session_id = session_id.to_string();
        self.db
            .read_async(move |conn| Ok(read_header_on(conn, &session_id)?.map(SessionHeader::from)))
            .await
    }

    async fn write_header(&self, header: &SessionHeader) -> CoreResult<()> {
        let header = header.clone();
        self.db
            .write_async(move |conn| {
                exec_header_insert(
                    conn,
                    "INSERT INTO session_headers
                     (session_id, tenant_id, format_version, parent_session_id, inherited_event_count,
                      agent_preset, title, workspace_root, pinned, archived, created_at_ms, updated_at_ms, visibility, workspace_binding)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                     ON CONFLICT(session_id) DO UPDATE SET
                       tenant_id = CASE
                         WHEN trim(session_headers.tenant_id) = '' THEN excluded.tenant_id
                         ELSE session_headers.tenant_id
                       END,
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
                    &header,
                )
                .map_err(|e| CoreError::Storage(format!("write session header: {e}")))?;
                Ok(())
            })
            .await
    }

    async fn create_header_if_absent(&self, header: &SessionHeader) -> CoreResult<bool> {
        let header = header.clone();
        self.db
            .write_async(move |conn| {
                let rows_changed = exec_header_insert(
                    conn,
                    "INSERT INTO session_headers
                     (session_id, tenant_id, format_version, parent_session_id, inherited_event_count,
                      agent_preset, title, workspace_root, pinned, archived, created_at_ms, updated_at_ms, visibility, workspace_binding)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                     ON CONFLICT(session_id) DO NOTHING",
                    &header,
                )
                .map_err(|e| CoreError::Storage(format!("create session header: {e}")))?;
                Ok(rows_changed > 0)
            })
            .await
    }

    async fn fork_session_zero_copy(
        &self,
        parent_id: &str,
        child_id: &str,
        inherited_event_count: u64,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let parent_id = parent_id.to_string();
        let child_id = child_id.to_string();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::fork_session_tx(
                    conn,
                    &parent_id,
                    None,
                    &child_id,
                    inherited_event_count,
                    now_ms as i64,
                )?;
                Ok(true)
            })
            .await
    }

    async fn fork_session_zero_copy_for_tenant(
        &self,
        parent_session_id: &str,
        expected_tenant: &str,
        child_session_id: &str,
        inherited_event_count: u64,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let parent_session_id = parent_session_id.to_string();
        let expected_tenant = expected_tenant.to_string();
        let child_session_id = child_session_id.to_string();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::fork_session_tx(
                    conn,
                    &parent_session_id,
                    Some(&expected_tenant),
                    &child_session_id,
                    inherited_event_count,
                    now_ms as i64,
                )?;
                Ok(true)
            })
            .await
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        self.db
            .read_async(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT session_id FROM session_headers WHERE visibility=''
                         ORDER BY pinned DESC, updated_at_ms DESC, session_id ASC",
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let ids = stmt
                    .query_map([], |r| r.get(0))
                    .map_err(|e| CoreError::Storage(e.to_string()))?
                    .collect::<Result<Vec<String>, _>>()
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                Ok(ids)
            })
            .await
    }

    async fn search_sessions(
        &self,
        query: &str,
        limit: usize,
    ) -> CoreResult<Vec<(String, u64, String)>> {
        let query = query.to_string();
        self.db
            .read_async(move |conn| {
                let hits = search_sessions_on(conn, &query, None, limit)?;
                Ok(hits
                    .into_iter()
                    .map(|h| (h.session_id, h.seq, h.snippet))
                    .collect())
            })
            .await
    }

    async fn search_sessions_for_tenant(
        &self,
        query: &str,
        tenant_id: &str,
        limit: usize,
    ) -> CoreResult<Vec<(String, u64, String)>> {
        let query = query.to_string();
        let target = normalize_tenant_id(Some(tenant_id.to_string()));
        self.db
            .read_async(move |conn| {
                let hits = search_sessions_on(conn, &query, Some(&target), limit)?;
                Ok(hits
                    .into_iter()
                    .map(|h| (h.session_id, h.seq, h.snippet))
                    .collect())
            })
            .await
    }

    async fn rename_session(&self, session_id: &str, title: &str, now_ms: u64) -> CoreResult<bool> {
        let session_id = session_id.to_string();
        let title = title.to_string();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::rename_session_tx(
                    conn,
                    &session_id,
                    None,
                    &title,
                    now_ms,
                )
            })
            .await
    }

    async fn rename_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        title: &str,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let session_id = session_id.to_string();
        let expected_tenant = expected_tenant.to_string();
        let title = title.to_string();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::rename_session_tx(
                    conn,
                    &session_id,
                    Some(&expected_tenant),
                    &title,
                    now_ms,
                )
            })
            .await
    }

    async fn update_session_meta(
        &self,
        session_id: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let session_id = session_id.to_string();
        let update = update.clone();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::update_session_meta_tx(
                    conn,
                    &session_id,
                    None,
                    &update,
                    now_ms,
                )
            })
            .await
    }

    async fn update_session_meta_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let session_id = session_id.to_string();
        let expected_tenant = expected_tenant.to_string();
        let update = update.clone();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::update_session_meta_tx(
                    conn,
                    &session_id,
                    Some(&expected_tenant),
                    &update,
                    now_ms,
                )
            })
            .await
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        let session_id = session_id.to_string();
        let blobs_dir = self.blobs_dir.clone();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::delete_session_tx(
                    conn,
                    &session_id,
                    None,
                    blobs_dir.as_deref(),
                )
            })
            .await
    }

    async fn delete_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        let session_id = session_id.to_string();
        let expected_tenant = expected_tenant.to_string();
        let blobs_dir = self.blobs_dir.clone();
        self.db
            .write_async(move |conn| {
                crate::session_store_tenant::delete_session_tx(
                    conn,
                    &session_id,
                    Some(&expected_tenant),
                    blobs_dir.as_deref(),
                )
            })
            .await
    }

    async fn list_session_headers(&self) -> CoreResult<Vec<SessionHeader>> {
        self.db
            .read_async(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT session_id, tenant_id, format_version, parent_session_id, inherited_event_count,
                                agent_preset, title, workspace_root, pinned, archived, created_at_ms, updated_at_ms, visibility, workspace_binding
                         FROM session_headers WHERE visibility=''
                         ORDER BY pinned DESC, updated_at_ms DESC, session_id ASC",
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let rows = stmt
                    .query_map([], map_sqlite_header)
                    .map_err(|e| CoreError::Storage(e.to_string()))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                Ok(rows.into_iter().map(SessionHeader::from).collect())
            })
            .await
    }
}
