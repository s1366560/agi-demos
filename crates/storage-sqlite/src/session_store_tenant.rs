//! Atomic tenant-fenced SQLite mutations for [`SqliteSessionStore`].
//!
//! Every write checks `session_headers.tenant_id` inside the same `BEGIN IMMEDIATE`
//! transaction (or single `UPDATE ... WHERE session_id = ? AND tenant_id = ?`)
//! so concurrent `DELETE` + write or cross-tenant reclaim races can never
//! resurrect a deleted session under `'default'` or inject events/metadata into
//! another tenant's session.

use std::path::Path;

use agistack_core::agent::session::{SessionEventEnvelope, SessionMetaUpdate};
use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

use crate::session_store::{extract_search_text, normalize_tenant_id};
use crate::sql_util::is_valid_sha256_hex;

pub(crate) fn append_events_tx(
    conn: &mut Connection,
    session_id: &str,
    expected_tenant: Option<&str>,
    events: &[SessionEventEnvelope],
) -> CoreResult<()> {
    if expected_tenant.is_none() && events.is_empty() {
        return Ok(());
    }
    let target_tenant = expected_tenant.map(|t| normalize_tenant_id(Some(t.to_string())));

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| CoreError::Storage(e.to_string()))?;

    if let Some(target) = target_tenant.as_deref() {
        let owner_opt: Option<Option<String>> = tx
            .query_row(
                "SELECT tenant_id FROM session_headers WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let Some(owner_raw) = owner_opt else {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' no longer exists"
            )));
        };
        if normalize_tenant_id(owner_raw) != target {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' tenant ownership changed"
            )));
        }
        if events.is_empty() {
            tx.commit().map_err(|e| CoreError::Storage(e.to_string()))?;
            return Ok(());
        }
    }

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
            // Only legacy untyped callers (e.g., headerless unit tests) may lazily
            // create a `'default'` header; tenant-fenced writes already verified
            // the live header row above and MUST NEVER fabricate `'default'`.
            if target_tenant.is_none() {
                tx.execute(
                    "INSERT OR IGNORE INTO session_headers
                     (session_id, tenant_id, format_version, inherited_event_count, created_at_ms, updated_at_ms)
                     VALUES (?1, 'default', 3, 0, ?2, ?2)",
                    params![session_id, now_ms],
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            }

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

    if let Some(target) = target_tenant.as_deref() {
        let updated = tx
            .execute(
                "UPDATE session_headers SET updated_at_ms = ?1 WHERE session_id = ?2 AND tenant_id = ?3",
                params![now_ms, session_id, target],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        if updated == 0 {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' tenant ownership changed"
            )));
        }
    } else {
        tx.execute(
            "UPDATE session_headers SET updated_at_ms = ?1 WHERE session_id = ?2",
            params![now_ms, session_id],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;
    }

    tx.commit().map_err(|e| CoreError::Storage(e.to_string()))?;
    Ok(())
}

pub(crate) fn update_session_meta_tx(
    conn: &Connection,
    session_id: &str,
    expected_tenant: Option<&str>,
    update: &SessionMetaUpdate,
    now_ms: u64,
) -> CoreResult<bool> {
    let pinned_val = update.pinned.map(i64::from);
    let archived_val = update.archived.map(i64::from);
    let unpin_on_archive = update.archived == Some(true);
    let effective_pinned = if unpin_on_archive {
        Some(0i64)
    } else {
        pinned_val
    };

    let changed = if let Some(raw_expected) = expected_tenant {
        let target = normalize_tenant_id(Some(raw_expected.to_string()));
        conn.execute(
            "UPDATE session_headers
             SET title = COALESCE(?2, title),
                 workspace_root = COALESCE(?3, workspace_root),
                 pinned = COALESCE(?4, pinned),
                 archived = COALESCE(?5, archived),
                 updated_at_ms = ?6
             WHERE session_id = ?1 AND tenant_id = ?7
               AND (?3 IS NULL OR workspace_binding IS NULL)",
            params![
                session_id,
                update.title.as_deref(),
                update.workspace_root.as_deref(),
                effective_pinned,
                archived_val,
                now_ms as i64,
                target,
            ],
        )
        .map_err(|e| CoreError::Storage(format!("update session meta: {e}")))?
    } else {
        conn.execute(
            "UPDATE session_headers
             SET title = COALESCE(?2, title),
                 workspace_root = COALESCE(?3, workspace_root),
                 pinned = COALESCE(?4, pinned),
                 archived = COALESCE(?5, archived),
                 updated_at_ms = ?6
             WHERE session_id = ?1 AND (?3 IS NULL OR workspace_binding IS NULL)",
            params![
                session_id,
                update.title.as_deref(),
                update.workspace_root.as_deref(),
                effective_pinned,
                archived_val,
                now_ms as i64,
            ],
        )
        .map_err(|e| CoreError::Storage(format!("update session meta: {e}")))?
    };
    Ok(changed > 0)
}

pub(crate) fn rename_session_tx(
    conn: &Connection,
    session_id: &str,
    expected_tenant: Option<&str>,
    title: &str,
    now_ms: u64,
) -> CoreResult<bool> {
    let changed = if let Some(raw_expected) = expected_tenant {
        let target = normalize_tenant_id(Some(raw_expected.to_string()));
        conn.execute(
            "UPDATE session_headers
             SET title = ?2, updated_at_ms = ?3
             WHERE session_id = ?1 AND tenant_id = ?4",
            params![session_id, title, now_ms as i64, target],
        )
        .map_err(|e| CoreError::Storage(format!("rename session: {e}")))?
    } else {
        conn.execute(
            "UPDATE session_headers
             SET title = ?2, updated_at_ms = ?3
             WHERE session_id = ?1",
            params![session_id, title, now_ms as i64],
        )
        .map_err(|e| CoreError::Storage(format!("rename session: {e}")))?
    };
    Ok(changed > 0)
}

pub(crate) fn delete_session_tx(
    conn: &mut Connection,
    session_id: &str,
    expected_tenant: Option<&str>,
    blobs_dir: Option<&Path>,
) -> CoreResult<bool> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| CoreError::Storage(format!("delete session tx: {e}")))?;

    if let Some(raw_expected) = expected_tenant {
        let target = normalize_tenant_id(Some(raw_expected.to_string()));
        let owner_opt: Option<Option<String>> = tx
            .query_row(
                "SELECT tenant_id FROM session_headers WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let Some(owner_raw) = owner_opt else {
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("delete session commit: {e}")))?;
            return Ok(false);
        };
        if normalize_tenant_id(owner_raw) != target {
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("delete session commit: {e}")))?;
            return Ok(false);
        }
    }

    // Capture distinct content-addressed blob digests before deleting rows.
    let candidate_digests: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT DISTINCT sha256 FROM attachments WHERE session_id = ?1")
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![session_id], |r| r.get::<_, String>(0))
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| CoreError::Storage(e.to_string()))?);
        }
        out
    };

    let removed = tx
        .execute(
            "DELETE FROM session_headers WHERE session_id = ?1",
            params![session_id],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;
    if expected_tenant.is_some() && removed == 0 {
        tx.commit()
            .map_err(|e| CoreError::Storage(format!("delete session commit: {e}")))?;
        return Ok(false);
    }

    for sql in [
        "DELETE FROM session_segment_paths WHERE session_id = ?1",
        "DELETE FROM session_events_fts WHERE session_id = ?1",
        "DELETE FROM spill_blobs WHERE session_id = ?1",
        "DELETE FROM attachments WHERE session_id = ?1",
        "DELETE FROM projection_checkpoints WHERE session_id = ?1",
        "DELETE FROM session_plans WHERE session_id = ?1",
        "DELETE FROM session_todos WHERE session_id = ?1",
        "DELETE FROM session_deliverables WHERE session_id = ?1",
        "DELETE FROM session_goals WHERE session_id = ?1",
        "DELETE FROM audit_events WHERE session_id = ?1",
        "DELETE FROM workflow_runs WHERE session_id = ?1",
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

    // Determine which candidate digests now have zero remaining references across all live sessions.
    let mut orphan_digests = Vec::new();
    for digest in candidate_digests {
        let still_referenced = tx
            .query_row(
                "SELECT 1 FROM attachments WHERE sha256 = ?1 LIMIT 1",
                params![&digest],
                |_| Ok(()),
            )
            .optional()
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .is_some();
        if !still_referenced && is_valid_sha256_hex(&digest) {
            orphan_digests.push(digest);
        }
    }

    tx.commit()
        .map_err(|e| CoreError::Storage(format!("delete session commit: {e}")))?;

    // Unlink validated orphan blobs strictly AFTER DB commit (still serialized under writer mutex).
    if let Some(dir) = blobs_dir {
        for digest in &orphan_digests {
            if !is_valid_sha256_hex(digest) {
                continue;
            }
            let path = dir.join(digest);
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {}
            }
        }
    }

    Ok(removed > 0)
}

pub(crate) fn fork_session_tx(
    conn: &mut Connection,
    parent_session_id: &str,
    expected_tenant: Option<&str>,
    child_session_id: &str,
    inherited_event_count: u64,
    now_ms: i64,
) -> CoreResult<()> {
    let target_tenant = expected_tenant.map(|t| normalize_tenant_id(Some(t.to_string())));
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| CoreError::Storage(format!("sqlite tx begin: {e}")))?;

    let parent_row: Option<Option<String>> = tx
        .query_row(
            "SELECT tenant_id FROM session_headers WHERE session_id = ?1",
            params![parent_session_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| CoreError::Storage(e.to_string()))?;

    let Some(parent_tenant_raw) = parent_row else {
        return Err(CoreError::Storage(if target_tenant.is_some() {
            format!("session '{parent_session_id}' no longer exists")
        } else {
            format!("cannot fork missing parent session '{parent_session_id}'")
        }));
    };
    let parent_tenant = normalize_tenant_id(parent_tenant_raw);
    if let Some(target) = target_tenant.as_deref() {
        if parent_tenant != target {
            return Err(CoreError::Storage(format!(
                "session '{parent_session_id}' tenant ownership changed"
            )));
        }
    }

    let child_exists: bool = tx
        .query_row(
            "SELECT 1 FROM session_headers WHERE session_id = ?1",
            params![child_session_id],
            |_| Ok(()),
        )
        .optional()
        .map_err(|e| CoreError::Storage(e.to_string()))?
        .is_some();
    if child_exists {
        return Err(CoreError::Storage(format!(
            "session_id '{child_session_id}' already exists"
        )));
    }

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

    let mut seg_takes: Vec<(String, i64)> = Vec::new();
    let mut remaining = inherited_event_count as i64;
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
        if take > 0 {
            seg_takes.push((seg_id, take));
            remaining -= take;
        }
    }
    if target_tenant.is_some() && remaining > 0 {
        return Err(CoreError::Storage(format!(
            "parent session '{parent_session_id}' no longer has {inherited_event_count} events to fork"
        )));
    }

    tx.execute(
        "INSERT INTO session_headers
         (session_id, tenant_id, format_version, parent_session_id, inherited_event_count, workspace_root, created_at_ms, updated_at_ms, visibility, workspace_binding)
         SELECT ?1, ?2, 3, ?3, ?4, workspace_root, ?5, ?5, visibility, workspace_binding
         FROM session_headers WHERE session_id = ?3",
        params![
            child_session_id,
            &parent_tenant,
            parent_session_id,
            inherited_event_count as i64,
            now_ms
        ],
    )
    .map_err(|e| CoreError::Storage(format!("insert child header: {e}")))?;

    let mut next_order = 0i64;
    for (seg_id, take) in seg_takes {
        tx.execute(
            "INSERT INTO session_segment_paths (session_id, segment_order, segment_id, event_limit)
             VALUES (?1, ?2, ?3, ?4)",
            params![child_session_id, next_order, &seg_id, take],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;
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

    // Share parent's attachment references with the forked child (zero disk copy)
    // so deleting EITHER parent or child preserves blobs still needed by the survivor.
    let parent_atts: Vec<(String, String, i64, String, String, i64)> = {
        let mut stmt = tx
            .prepare(
                "SELECT filename, mime_type, byte_size, sha256, blob_path, created_at_ms
                 FROM attachments
                 WHERE session_id = ?1
                 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(|e| CoreError::Storage(format!("query parent attachments: {e}")))?;
        let rows = stmt
            .query_map(params![parent_session_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .map_err(|e| CoreError::Storage(format!("read parent attachments: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(
                row.map_err(|e| CoreError::Storage(format!("decode parent attachments: {e}")))?,
            );
        }
        out
    };
    for (filename, mime_type, byte_size, sha256, blob_path, created_at_ms) in parent_atts {
        let child_att_id = format!("att-{}", &Uuid::new_v4().simple().to_string()[..16]);
        tx.execute(
            "INSERT INTO attachments
                (id, session_id, filename, mime_type, byte_size, sha256, blob_path, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                child_att_id,
                child_session_id,
                filename,
                mime_type,
                byte_size,
                sha256,
                blob_path,
                created_at_ms
            ],
        )
        .map_err(|e| CoreError::Storage(format!("copy forked attachment ref: {e}")))?;
    }

    tx.commit()
        .map_err(|e| CoreError::Storage(format!("sqlite fork commit: {e}")))?;
    Ok(())
}

#[cfg(test)]
#[path = "session_store_tenant_tests.rs"]
mod tests;
