//! Transactional PostgreSQL event, header, fork, FTS search, metadata, and delete
//! operations backing [`crate::PgSessionStore`].

use agistack_core::agent::session::{
    SessionEventEnvelope, SessionHeader, SessionMetaUpdate, SessionSeq,
};
use agistack_core::agent::session_lease::SessionLeaseToken;
use agistack_core::ports::{CoreError, CoreResult};
use sqlx::Row;

use crate::session_store_leases::{
    acquire_advisory_lock, check_scope_against_expected, lease_clock_ms, lock_header_for_update,
    PgScope,
};
use crate::sql_util::{
    advisory_lock_key, canonical_advisory_lock_pair, effective_meta_pinned, extract_search_text,
    normalize_tenant, sanitize_tsquery_input, validate_write_lease,
};

pub(crate) async fn append_events_tx(
    scope: PgScope<'_>,
    session_id: &str,
    expected_tenant: Option<&str>,
    caller_lease: Option<&SessionLeaseToken>,
    lease_now_ms: i64,
    events: &[SessionEventEnvelope],
) -> CoreResult<()> {
    if expected_tenant.is_none() && caller_lease.is_none() && events.is_empty() {
        return Ok(());
    }
    let expected_norm =
        check_scope_against_expected(scope.tenant_scope, expected_tenant, session_id)?;

    let mut tx = scope
        .pool
        .begin()
        .await
        .map_err(|e| CoreError::Storage(format!("pg tx begin: {e}")))?;
    acquire_advisory_lock(&mut tx, advisory_lock_key(scope.project_id, session_id)).await?;

    let now_ms = events
        .last()
        .map(|e| e.timestamp_ms as i64)
        .unwrap_or(lease_now_ms);

    let locked = lock_header_for_update(&mut tx, scope, session_id).await?;
    let active_tenant = match locked {
        Some(row) => {
            if let Some(exp) = expected_norm.as_deref() {
                if row.tenant_id != exp {
                    return Err(CoreError::Storage(format!(
                        "session '{session_id}' tenant ownership changed"
                    )));
                }
            }
            let checked_at = if row.lease.owner.is_none() {
                lease_now_ms
            } else if caller_lease.is_some() {
                lease_now_ms.max(lease_clock_ms(&mut tx).await?)
            } else {
                lease_now_ms.min(lease_clock_ms(&mut tx).await?)
            };
            validate_write_lease(session_id, &row.lease, caller_lease, checked_at)?;
            row.raw_tenant_id
        }
        None => {
            if expected_norm.is_some() || caller_lease.is_some() {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' no longer exists"
                )));
            }
            let fallback_tenant = scope.tenant_scope.unwrap_or("default").to_string();
            sqlx::query(
                "INSERT INTO session_headers
                 (tenant_id, project_id, session_id, format_version, inherited_event_count, created_at_ms, updated_at_ms)
                 VALUES ($1, $2, $3, 3, 0, $4, $4)
                 ON CONFLICT (tenant_id, project_id, session_id) DO NOTHING",
            )
            .bind(&fallback_tenant)
            .bind(scope.project_id)
            .bind(session_id)
            .bind(now_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg upsert header: {e}")))?;
            fallback_tenant
        }
    };

    if events.is_empty() {
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit: {e}")))?;
        return Ok(());
    }

    let next_expected: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq) + 1, 0) FROM session_events
         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
    )
    .bind(&active_tenant)
    .bind(scope.project_id)
    .bind(session_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("pg tail seq: {e}")))?;

    for (idx, event) in events.iter().enumerate() {
        let expected = next_expected as u64 + idx as u64;
        if event.seq != expected {
            return Err(CoreError::Storage(format!(
                "expected seq {expected} for session {session_id}, got {}",
                event.seq
            )));
        }
    }

    for event in events {
        let envelope_json = serde_json::to_value(event)
            .map_err(|e| CoreError::Storage(format!("serialize event: {e}")))?;
        let search_text = extract_search_text(&event.payload);
        sqlx::query(
            "INSERT INTO session_events
             (tenant_id, project_id, session_id, seq, timestamp_ms, envelope_json, search_text)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&active_tenant)
        .bind(scope.project_id)
        .bind(session_id)
        .bind(event.seq as i64)
        .bind(event.timestamp_ms as i64)
        .bind(envelope_json)
        .bind(search_text)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert event: {e}")))?;
    }

    // A long batch can outlast its lease. Keep the row lock throughout
    // and roll back every inserted event if the writer expired mid-batch.
    let touched = sqlx::query(
        "UPDATE session_headers SET updated_at_ms = $4
         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
           AND ($5 OR lease_expires_at_ms >= floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint)",
    )
    .bind(&active_tenant)
    .bind(scope.project_id)
    .bind(session_id)
    .bind(now_ms)
    .bind(caller_lease.is_none())
    .execute(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("pg touch header: {e}")))?;
    if touched.rows_affected() != 1 {
        return Err(CoreError::Storage(
            "lease expired while appending events".into(),
        ));
    }

    tx.commit()
        .await
        .map_err(|e| CoreError::Storage(format!("pg commit: {e}")))?;
    Ok(())
}

pub(crate) async fn load_events_range_query(
    scope: PgScope<'_>,
    session_id: &str,
    start_seq: SessionSeq,
    end_seq_exclusive: Option<SessionSeq>,
) -> CoreResult<Vec<SessionEventEnvelope>> {
    if end_seq_exclusive.is_some_and(|end| end <= start_seq) {
        return Ok(Vec::new());
    }
    let start_i64 = i64::try_from(start_seq).unwrap_or(i64::MAX);
    let end_i64 = end_seq_exclusive.map(|e| i64::try_from(e).unwrap_or(i64::MAX));

    let rows = match (scope.tenant_scope, end_i64) {
        (Some(tid), Some(end)) => {
            sqlx::query(
                "SELECT envelope_json FROM session_events
                 WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
                   AND seq >= $4 AND seq < $5
                 ORDER BY seq ASC",
            )
            .bind(tid)
            .bind(scope.project_id)
            .bind(session_id)
            .bind(start_i64)
            .bind(end)
            .fetch_all(scope.pool)
            .await
        }
        (Some(tid), None) => {
            sqlx::query(
                "SELECT envelope_json FROM session_events
                 WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
                   AND seq >= $4
                 ORDER BY seq ASC",
            )
            .bind(tid)
            .bind(scope.project_id)
            .bind(session_id)
            .bind(start_i64)
            .fetch_all(scope.pool)
            .await
        }
        // Resolve the owner and read the stream in one snapshot. The left
        // join returns an ambiguity marker even for an empty event range.
        (None, end) => {
            sqlx::query(
                "WITH candidates AS (
                    SELECT tenant_id FROM session_headers
                    WHERE project_id=$1 AND session_id=$2 LIMIT 2
                 ), resolved AS (
                    SELECT MIN(tenant_id) AS tenant_id, COUNT(*)>1 AS ambiguous FROM candidates
                 )
                 SELECT r.ambiguous, e.envelope_json FROM resolved r
                 LEFT JOIN session_events e ON NOT r.ambiguous
                   AND e.tenant_id=r.tenant_id AND e.project_id=$1 AND e.session_id=$2
                   AND e.seq >= $3 AND ($4::bigint IS NULL OR e.seq < $4)
                 WHERE r.ambiguous OR e.seq IS NOT NULL
                 ORDER BY e.seq ASC",
            )
            .bind(scope.project_id)
            .bind(session_id)
            .bind(start_i64)
            .bind(end)
            .fetch_all(scope.pool)
            .await
        }
    }
    .map_err(|e| CoreError::Storage(format!("pg load events range: {e}")))?;

    if scope.tenant_scope.is_none()
        && rows
            .first()
            .is_some_and(|row| row.get::<bool, _>("ambiguous"))
    {
        return Err(CoreError::Storage("ambiguous project session".into()));
    }
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        let val: serde_json::Value = row.get("envelope_json");
        let env: SessionEventEnvelope = serde_json::from_value(val)
            .map_err(|e| CoreError::Storage(format!("corrupt pg event json: {e}")))?;
        events.push(env);
    }
    Ok(events)
}

pub(crate) async fn write_header_tx(scope: PgScope<'_>, header: &SessionHeader) -> CoreResult<()> {
    let desired_tenant = scope
        .tenant_scope
        .map(str::to_string)
        .unwrap_or_else(|| normalize_tenant(&header.tenant_id));

    let mut tx = scope
        .pool
        .begin()
        .await
        .map_err(|e| CoreError::Storage(format!("pg write header tx begin: {e}")))?;
    acquire_advisory_lock(
        &mut tx,
        advisory_lock_key(scope.project_id, &header.session_id),
    )
    .await?;

    if let Some(row) = lock_header_for_update(&mut tx, scope, &header.session_id).await? {
        sqlx::query(
            "UPDATE session_headers
             SET format_version = $4,
                 parent_session_id = COALESCE(parent_session_id, $5),
                 inherited_event_count = CASE
                     WHEN inherited_event_count > 0 THEN inherited_event_count
                     ELSE $6
                 END,
                 agent_preset = COALESCE($7, agent_preset),
                 title = COALESCE($8, title),
                 workspace_root = COALESCE(workspace_root, $9),
                 updated_at_ms = $10
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
        )
        .bind(&row.raw_tenant_id)
        .bind(scope.project_id)
        .bind(&header.session_id)
        .bind(header.format_version as i32)
        .bind(&header.parent_session_id)
        .bind(header.inherited_event_count as i64)
        .bind(&header.agent_preset)
        .bind(&header.title)
        .bind(&header.workspace_root)
        .bind(header.updated_at_ms as i64)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg update header: {e}")))?;
    } else {
        sqlx::query(
            "INSERT INTO session_headers
             (tenant_id, project_id, session_id, format_version, parent_session_id,
              inherited_event_count, agent_preset, title, workspace_root, pinned, archived,
              created_at_ms, updated_at_ms, visibility, workspace_binding)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        )
        .bind(&desired_tenant)
        .bind(scope.project_id)
        .bind(&header.session_id)
        .bind(header.format_version as i32)
        .bind(&header.parent_session_id)
        .bind(header.inherited_event_count as i64)
        .bind(&header.agent_preset)
        .bind(&header.title)
        .bind(&header.workspace_root)
        .bind(header.pinned)
        .bind(header.archived)
        .bind(header.created_at_ms as i64)
        .bind(header.updated_at_ms as i64)
        .bind(agistack_storage_migrations::encode(&header.visibility))
        .bind(header.workspace_binding.as_ref().map(sqlx::types::Json))
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert header: {e}")))?;
    }

    tx.commit()
        .await
        .map_err(|e| CoreError::Storage(format!("pg write header commit: {e}")))?;
    Ok(())
}

pub(crate) async fn create_header_if_absent_tx(
    scope: PgScope<'_>,
    header: &SessionHeader,
) -> CoreResult<bool> {
    let desired_tenant = scope
        .tenant_scope
        .map(str::to_string)
        .unwrap_or_else(|| normalize_tenant(&header.tenant_id));

    let mut tx = scope
        .pool
        .begin()
        .await
        .map_err(|e| CoreError::Storage(format!("pg create header tx begin: {e}")))?;
    acquire_advisory_lock(
        &mut tx,
        advisory_lock_key(scope.project_id, &header.session_id),
    )
    .await?;

    if lock_header_for_update(&mut tx, scope, &header.session_id)
        .await?
        .is_some()
    {
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg create header commit: {e}")))?;
        return Ok(false);
    }

    let res = sqlx::query(
        "INSERT INTO session_headers
         (tenant_id, project_id, session_id, format_version, parent_session_id,
          inherited_event_count, agent_preset, title, workspace_root, pinned, archived,
          created_at_ms, updated_at_ms, visibility, workspace_binding)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (tenant_id, project_id, session_id) DO NOTHING",
    )
    .bind(&desired_tenant)
    .bind(scope.project_id)
    .bind(&header.session_id)
    .bind(header.format_version as i32)
    .bind(&header.parent_session_id)
    .bind(header.inherited_event_count as i64)
    .bind(&header.agent_preset)
    .bind(&header.title)
    .bind(&header.workspace_root)
    .bind(header.pinned)
    .bind(header.archived)
    .bind(header.created_at_ms as i64)
    .bind(header.updated_at_ms as i64)
    .bind(agistack_storage_migrations::encode(&header.visibility))
    .bind(header.workspace_binding.as_ref().map(sqlx::types::Json))
    .execute(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("pg create header if absent: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| CoreError::Storage(format!("pg create header commit: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub(crate) async fn fork_session_tx(
    scope: PgScope<'_>,
    parent_id: &str,
    expected_tenant: Option<&str>,
    child_id: &str,
    inherited_event_count: u64,
    now_ms: u64,
) -> CoreResult<bool> {
    if parent_id == child_id {
        return Err(CoreError::Storage(format!(
            "cannot fork session '{parent_id}' onto itself"
        )));
    }
    let expected_norm =
        check_scope_against_expected(scope.tenant_scope, expected_tenant, parent_id)?;

    let mut tx = scope
        .pool
        .begin()
        .await
        .map_err(|e| CoreError::Storage(format!("pg fork tx begin: {e}")))?;
    let (lock_lo, lock_hi) = canonical_advisory_lock_pair(scope.project_id, parent_id, child_id);
    acquire_advisory_lock(&mut tx, lock_lo).await?;
    if lock_hi != lock_lo {
        acquire_advisory_lock(&mut tx, lock_hi).await?;
    }

    let Some(parent) = lock_header_for_update(&mut tx, scope, parent_id).await? else {
        return Err(CoreError::Storage(if expected_norm.is_some() {
            format!("session '{parent_id}' no longer exists")
        } else {
            format!("cannot fork missing parent session '{parent_id}'")
        }));
    };
    if let Some(exp) = expected_norm.as_deref() {
        if parent.tenant_id != exp {
            return Err(CoreError::Storage(format!(
                "session '{parent_id}' tenant ownership changed"
            )));
        }
    }

    if lock_header_for_update(&mut tx, scope, child_id)
        .await?
        .is_some()
    {
        return Err(CoreError::Storage(format!(
            "session_id '{child_id}' already exists"
        )));
    }

    let available: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_events
         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3 AND seq < $4",
    )
    .bind(&parent.raw_tenant_id)
    .bind(scope.project_id)
    .bind(parent_id)
    .bind(inherited_event_count as i64)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("pg fork count parent events: {e}")))?;

    if (available as u64) < inherited_event_count {
        return Err(CoreError::Storage(format!(
            "parent session '{parent_id}' no longer has {inherited_event_count} events to fork"
        )));
    }

    sqlx::query(
        "INSERT INTO session_headers
         (tenant_id, project_id, session_id, format_version, parent_session_id,
          inherited_event_count, workspace_root, created_at_ms, updated_at_ms, visibility, workspace_binding)
         SELECT $1, $2, $3, 3, $4, $5, workspace_root, $6, $6, visibility, workspace_binding
         FROM session_headers WHERE tenant_id = $7 AND project_id = $2 AND session_id = $4",
    )
    .bind(&parent.tenant_id)
    .bind(scope.project_id)
    .bind(child_id)
    .bind(parent_id)
    .bind(inherited_event_count as i64)
    .bind(now_ms as i64)
    .bind(&parent.raw_tenant_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("pg fork insert child header: {e}")))?;

    if inherited_event_count > 0 {
        sqlx::query(
            "INSERT INTO session_events
             (tenant_id, project_id, session_id, seq, timestamp_ms, envelope_json, search_text)
             SELECT $6, project_id, $4, seq, timestamp_ms, envelope_json, ''
             FROM session_events
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3 AND seq < $5
             ORDER BY seq ASC",
        )
        .bind(&parent.raw_tenant_id)
        .bind(scope.project_id)
        .bind(parent_id)
        .bind(child_id)
        .bind(inherited_event_count as i64)
        .bind(&parent.tenant_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg fork copy events: {e}")))?;
    }

    tx.commit()
        .await
        .map_err(|e| CoreError::Storage(format!("pg fork commit: {e}")))?;
    Ok(true)
}

pub(crate) async fn search_sessions_query(
    scope: PgScope<'_>,
    query: &str,
    tenant_filter: Option<&str>,
    limit: usize,
) -> CoreResult<Vec<(String, u64, String)>> {
    let cleaned = sanitize_tsquery_input(query);
    if cleaned.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let effective_tenant = match (scope.tenant_scope, tenant_filter.map(normalize_tenant)) {
        (Some(tid), Some(req)) if tid != req => return Ok(Vec::new()),
        (Some(tid), _) => Some(tid.to_string()),
        (None, Some(req)) => Some(req),
        (None, None) => None,
    };
    let lim = i64::try_from(limit).unwrap_or(i64::MAX).max(1);
    let rows = sqlx::query(
        "SELECT session_id, seq,
                ts_headline(
                    'simple',
                    search_text,
                    plainto_tsquery('simple', $3),
                    'StartSel=[, StopSel=], MaxWords=24, MinWords=4, ShortWord=1'
                ) AS headline
         FROM session_events
         WHERE project_id = $1
           AND ($2::text IS NULL OR tenant_id = $2)
           AND EXISTS (SELECT 1 FROM session_headers h WHERE h.tenant_id=session_events.tenant_id
             AND h.project_id=session_events.project_id AND h.session_id=session_events.session_id AND h.visibility='')
           AND ($5 OR NOT EXISTS (SELECT 1 FROM session_headers peer
             WHERE peer.project_id=session_events.project_id AND peer.session_id=session_events.session_id
               AND peer.tenant_id<>session_events.tenant_id))
           AND search_tsv @@ plainto_tsquery('simple', $3)
         ORDER BY timestamp_ms DESC, seq DESC
         LIMIT $4",
    )
    .bind(scope.project_id)
    .bind(effective_tenant)
    .bind(&cleaned)
    .bind(lim)
    .bind(scope.tenant_scope.is_some())
    .fetch_all(scope.pool)
    .await
    .map_err(|e| CoreError::Storage(format!("pg session search: {e}")))?;

    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get("session_id"),
                r.get::<i64, _>("seq").max(0) as u64,
                r.get("headline"),
            )
        })
        .collect())
}

pub(crate) async fn rename_session_tx(
    scope: PgScope<'_>,
    session_id: &str,
    expected_tenant: Option<&str>,
    title: &str,
    now_ms: u64,
) -> CoreResult<bool> {
    let expected_norm =
        match check_scope_against_expected(scope.tenant_scope, expected_tenant, session_id) {
            Ok(v) => v,
            Err(_) => return Ok(false),
        };
    let effective_tenant = scope.tenant_scope.or(expected_norm.as_deref());
    let res = if let Some(tid) = effective_tenant {
        sqlx::query(
            "UPDATE session_headers
             SET title = $4, updated_at_ms = $5
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
        )
        .bind(tid)
        .bind(scope.project_id)
        .bind(session_id)
        .bind(title)
        .bind(now_ms as i64)
        .execute(scope.pool)
        .await
    } else {
        sqlx::query(
            "UPDATE session_headers
             SET title = $3, updated_at_ms = $4
             WHERE project_id = $1 AND session_id = $2
               AND (SELECT COUNT(*) FROM session_headers WHERE project_id=$1 AND session_id=$2)=1",
        )
        .bind(scope.project_id)
        .bind(session_id)
        .bind(title)
        .bind(now_ms as i64)
        .execute(scope.pool)
        .await
    }
    .map_err(|e| CoreError::Storage(format!("pg rename session: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub(crate) async fn update_session_meta_tx(
    scope: PgScope<'_>,
    session_id: &str,
    expected_tenant: Option<&str>,
    update: &SessionMetaUpdate,
    now_ms: u64,
) -> CoreResult<bool> {
    let expected_norm =
        match check_scope_against_expected(scope.tenant_scope, expected_tenant, session_id) {
            Ok(v) => v,
            Err(_) => return Ok(false),
        };
    let effective_pinned = effective_meta_pinned(update);
    let effective_tenant = scope.tenant_scope.or(expected_norm.as_deref());

    let res = if let Some(tid) = effective_tenant {
        sqlx::query(
            "UPDATE session_headers
             SET title = COALESCE($4, title),
                 workspace_root = COALESCE($5, workspace_root),
                 pinned = COALESCE($6, pinned),
                 archived = COALESCE($7, archived),
                 updated_at_ms = $8
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
               AND ($5 IS NULL OR workspace_binding IS NULL)",
        )
        .bind(tid)
        .bind(scope.project_id)
        .bind(session_id)
        .bind(update.title.as_deref())
        .bind(update.workspace_root.as_deref())
        .bind(effective_pinned)
        .bind(update.archived)
        .bind(now_ms as i64)
        .execute(scope.pool)
        .await
    } else {
        sqlx::query(
            "UPDATE session_headers
             SET title = COALESCE($3, title),
                 workspace_root = COALESCE($4, workspace_root),
                 pinned = COALESCE($5, pinned),
                 archived = COALESCE($6, archived),
                 updated_at_ms = $7
             WHERE project_id = $1 AND session_id = $2
               AND ($4 IS NULL OR workspace_binding IS NULL)
               AND (SELECT COUNT(*) FROM session_headers WHERE project_id=$1 AND session_id=$2)=1",
        )
        .bind(scope.project_id)
        .bind(session_id)
        .bind(update.title.as_deref())
        .bind(update.workspace_root.as_deref())
        .bind(effective_pinned)
        .bind(update.archived)
        .bind(now_ms as i64)
        .execute(scope.pool)
        .await
    }
    .map_err(|e| CoreError::Storage(format!("pg update session meta: {e}")))?;
    Ok(res.rows_affected() > 0)
}

pub(crate) async fn delete_session_tx(
    scope: PgScope<'_>,
    session_id: &str,
    expected_tenant: Option<&str>,
) -> CoreResult<bool> {
    let expected_norm =
        match check_scope_against_expected(scope.tenant_scope, expected_tenant, session_id) {
            Ok(v) => v,
            Err(_) => return Ok(false),
        };

    let mut tx = scope
        .pool
        .begin()
        .await
        .map_err(|e| CoreError::Storage(format!("pg delete tx begin: {e}")))?;
    acquire_advisory_lock(&mut tx, advisory_lock_key(scope.project_id, session_id)).await?;

    let Some(row) = lock_header_for_update(&mut tx, scope, session_id).await? else {
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete commit: {e}")))?;
        return Ok(false);
    };
    if let Some(exp) = expected_norm.as_deref() {
        if row.tenant_id != exp {
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg delete commit: {e}")))?;
            return Ok(false);
        }
    }

    sqlx::query(
        "DELETE FROM projection_checkpoints
         WHERE tenant_id IN ($1, $4) AND project_id = $2 AND session_id = $3",
    )
    .bind(&row.raw_tenant_id)
    .bind(scope.project_id)
    .bind(session_id)
    .bind(&row.tenant_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("pg delete projection checkpoint: {e}")))?;

    sqlx::query(
        "DELETE FROM spill_reservations
         WHERE tenant_id IN ($1, $4) AND project_id = $2 AND session_id = $3",
    )
    .bind(&row.raw_tenant_id)
    .bind(scope.project_id)
    .bind(session_id)
    .bind(&row.tenant_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("pg delete spill reservations: {e}")))?;

    let removed = sqlx::query(
        "DELETE FROM session_headers
         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
    )
    .bind(&row.raw_tenant_id)
    .bind(scope.project_id)
    .bind(session_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("pg delete session header: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| CoreError::Storage(format!("pg delete commit: {e}")))?;
    Ok(removed.rows_affected() > 0)
}
