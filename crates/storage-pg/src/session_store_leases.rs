//! Shared locking, tenant-scope checks, and distributed writer lease SQL transactions
//! backing [`crate::PgSessionStore`].

use agistack_core::agent::session::SessionHeader;
use agistack_core::agent::session_lease::SessionLeaseToken;
use agistack_core::ports::{CoreError, CoreResult};
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::sql_util::{advisory_lock_key, normalize_tenant, RowLeaseState};

#[derive(Clone, Copy)]
pub(crate) struct PgScope<'a> {
    pub pool: &'a PgPool,
    pub tenant_scope: Option<&'a str>,
    pub project_id: &'a str,
}

#[derive(Debug, Clone)]
pub(crate) struct LockedHeaderRow {
    pub raw_tenant_id: String,
    pub tenant_id: String,
    pub lease: RowLeaseState,
}

pub(crate) async fn acquire_advisory_lock(
    tx: &mut Transaction<'_, Postgres>,
    key: i64,
) -> CoreResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(key)
        .execute(&mut **tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg advisory lock: {e}")))?;
    Ok(())
}

pub(crate) async fn lock_header_for_update(
    tx: &mut Transaction<'_, Postgres>,
    scope: PgScope<'_>,
    session_id: &str,
) -> CoreResult<Option<LockedHeaderRow>> {
    let mut rows = if let Some(tid) = scope.tenant_scope {
        sqlx::query(
            "SELECT tenant_id, lease_owner, lease_epoch, lease_expires_at_ms
             FROM session_headers
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
             FOR UPDATE",
        )
        .bind(tid)
        .bind(scope.project_id)
        .bind(session_id)
        .fetch_all(&mut **tx)
        .await
    } else {
        sqlx::query(
            "SELECT tenant_id, lease_owner, lease_epoch, lease_expires_at_ms
             FROM session_headers
             WHERE project_id = $1 AND session_id = $2
             ORDER BY tenant_id LIMIT 2 FOR UPDATE",
        )
        .bind(scope.project_id)
        .bind(session_id)
        .fetch_all(&mut **tx)
        .await
    }
    .map_err(|e| CoreError::Storage(format!("pg lock header: {e}")))?;

    if rows.len() > 1 {
        return Err(CoreError::Storage("ambiguous project session".into()));
    }
    Ok(rows.pop().map(|r| {
        let raw_tenant_id: String = r.get("tenant_id");
        let tenant_id = normalize_tenant(&raw_tenant_id);
        LockedHeaderRow {
            raw_tenant_id,
            tenant_id,
            lease: RowLeaseState {
                owner: r.get("lease_owner"),
                epoch: r.get("lease_epoch"),
                expires_at_ms: r.get("lease_expires_at_ms"),
            },
        }
    }))
}

pub(crate) fn check_scope_against_expected(
    tenant_scope: Option<&str>,
    expected_tenant: Option<&str>,
    session_id: &str,
) -> CoreResult<Option<String>> {
    let expected_norm = expected_tenant.map(normalize_tenant);
    if let (Some(scope), Some(exp)) = (tenant_scope, expected_norm.as_deref()) {
        if scope != exp {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' tenant ownership changed"
            )));
        }
    }
    Ok(expected_norm)
}

pub(crate) fn header_from_row(r: &sqlx::postgres::PgRow) -> CoreResult<SessionHeader> {
    Ok(SessionHeader {
        visibility: agistack_storage_migrations::decode(r.get("visibility")),
        session_id: r.get("session_id"),
        tenant_id: normalize_tenant(&r.get::<String, _>("tenant_id")),
        format_version: r.get::<i32, _>("format_version").max(0) as u32,
        parent_session_id: r.get("parent_session_id"),
        inherited_event_count: r.get::<i64, _>("inherited_event_count").max(0) as u64,
        agent_preset: r.get("agent_preset"),
        title: r.get("title"),
        workspace_root: r.get("workspace_root"),
        workspace_binding: r
            .try_get::<Option<sqlx::types::Json<_>>, _>("workspace_binding")
            .map_err(|e| CoreError::Storage(format!("pg decode workspace binding: {e}")))?
            .map(|binding| binding.0),
        pinned: r.get("pinned"),
        archived: r.get("archived"),
        created_at_ms: r.get::<i64, _>("created_at_ms").max(0) as u64,
        updated_at_ms: r.get::<i64, _>("updated_at_ms").max(0) as u64,
    })
}

/// Sample the shared clock *after* lock acquisition. Neither a fast contender
/// nor a request delayed in the pool may override the current writer's fence.
pub(crate) async fn lease_clock_ms(tx: &mut Transaction<'_, Postgres>) -> CoreResult<i64> {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint")
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg lease clock: {e}")))
}

pub(crate) async fn acquire_lease_tx(
    scope: PgScope<'_>,
    session_id: &str,
    expected_tenant: Option<&str>,
    owner: &str,
    now_ms: i64,
    ttl_ms: i64,
) -> CoreResult<Option<SessionLeaseToken>> {
    let expected_norm =
        check_scope_against_expected(scope.tenant_scope, expected_tenant, session_id)?;

    let mut tx = scope
        .pool
        .begin()
        .await
        .map_err(|e| CoreError::Storage(format!("pg lease tx begin: {e}")))?;
    acquire_advisory_lock(&mut tx, advisory_lock_key(scope.project_id, session_id)).await?;

    let locked = lock_header_for_update(&mut tx, scope, session_id).await?;
    // Compute the entire lease window on the storage clock, after waiting for
    // both locks. A slow pool or skewed host must not shorten or extend it.
    let admitted = lease_clock_ms(&mut tx).await?;
    let expires = admitted.saturating_add(ttl_ms.max(1000));
    let token = match locked {
        Some(row) => {
            if let Some(exp) = expected_norm.as_deref() {
                if row.tenant_id != exp {
                    return Err(CoreError::Storage(format!(
                        "session '{session_id}' tenant ownership changed"
                    )));
                }
            }
            if !row.lease.can_acquire(owner, now_ms.min(admitted)) {
                tx.commit()
                    .await
                    .map_err(|e| CoreError::Storage(format!("pg lease tx commit: {e}")))?;
                return Ok(None);
            }
            let updated = sqlx::query(
                "UPDATE session_headers
                 SET lease_owner = $4,
                     lease_epoch = lease_epoch + 1,
                     lease_expires_at_ms = $5,
                     updated_at_ms = GREATEST(updated_at_ms, $6)
                 WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
                 RETURNING lease_owner, lease_epoch, lease_expires_at_ms",
            )
            .bind(&row.raw_tenant_id)
            .bind(scope.project_id)
            .bind(session_id)
            .bind(owner)
            .bind(expires)
            .bind(now_ms)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("acquire pg lease: {e}")))?;

            SessionLeaseToken {
                session_id: session_id.to_string(),
                owner: updated.get("lease_owner"),
                epoch: updated.get("lease_epoch"),
                expires_at_ms: updated.get("lease_expires_at_ms"),
            }
        }
        None => {
            if expected_norm.is_some() {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' no longer exists"
                )));
            }
            let tenant_id = scope.tenant_scope.unwrap_or("default");
            let inserted = sqlx::query(
                "INSERT INTO session_headers
                 (tenant_id, project_id, session_id, format_version, inherited_event_count,
                  lease_owner, lease_epoch, lease_expires_at_ms, created_at_ms, updated_at_ms)
                 VALUES ($1, $2, $3, 3, 0, $4, 1, $5, $6, $6)
                 RETURNING lease_owner, lease_epoch, lease_expires_at_ms",
            )
            .bind(tenant_id)
            .bind(scope.project_id)
            .bind(session_id)
            .bind(owner)
            .bind(expires)
            .bind(now_ms)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("insert pg lease header: {e}")))?;

            SessionLeaseToken {
                session_id: session_id.to_string(),
                owner: inserted.get("lease_owner"),
                epoch: inserted.get("lease_epoch"),
                expires_at_ms: inserted.get("lease_expires_at_ms"),
            }
        }
    };

    tx.commit()
        .await
        .map_err(|e| CoreError::Storage(format!("pg lease commit: {e}")))?;
    Ok(Some(token))
}

pub(crate) async fn renew_lease_tx(
    scope: PgScope<'_>,
    session_id: &str,
    expected_tenant: Option<&str>,
    owner: &str,
    epoch: i64,
    now_ms: i64,
    ttl_ms: i64,
) -> CoreResult<Option<SessionLeaseToken>> {
    let expected_norm =
        check_scope_against_expected(scope.tenant_scope, expected_tenant, session_id)?;

    let mut tx = scope
        .pool
        .begin()
        .await
        .map_err(|e| CoreError::Storage(format!("pg renew tx begin: {e}")))?;
    acquire_advisory_lock(&mut tx, advisory_lock_key(scope.project_id, session_id)).await?;

    let Some(row) = lock_header_for_update(&mut tx, scope, session_id).await? else {
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg renew tx commit: {e}")))?;
        return Ok(None);
    };
    if let Some(exp) = expected_norm.as_deref() {
        if row.tenant_id != exp {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' tenant ownership changed"
            )));
        }
    }

    let expires = lease_clock_ms(&mut tx)
        .await?
        .saturating_add(ttl_ms.max(1000));
    let renewed = sqlx::query(
        "UPDATE session_headers
         SET lease_expires_at_ms = $6
         WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
           AND lease_owner = $4 AND lease_epoch = $5
           AND lease_expires_at_ms >= $7
           AND lease_expires_at_ms >= floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint
         RETURNING lease_owner, lease_epoch, lease_expires_at_ms",
    )
    .bind(&row.raw_tenant_id)
    .bind(scope.project_id)
    .bind(session_id)
    .bind(owner)
    .bind(epoch)
    .bind(expires)
    .bind(now_ms)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| CoreError::Storage(format!("renew pg lease: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| CoreError::Storage(format!("pg renew commit: {e}")))?;

    Ok(renewed.map(|r| SessionLeaseToken {
        session_id: session_id.to_string(),
        owner: r.get("lease_owner"),
        epoch: r.get("lease_epoch"),
        expires_at_ms: r.get("lease_expires_at_ms"),
    }))
}

pub(crate) async fn release_lease_tx(
    scope: PgScope<'_>,
    session_id: &str,
    expected_tenant: Option<&str>,
    owner: &str,
    epoch: i64,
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
             SET lease_owner = NULL, lease_expires_at_ms = NULL
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
               AND lease_owner = $4 AND lease_epoch = $5",
        )
        .bind(tid)
        .bind(scope.project_id)
        .bind(session_id)
        .bind(owner)
        .bind(epoch)
        .execute(scope.pool)
        .await
    } else {
        sqlx::query(
            "UPDATE session_headers
             SET lease_owner = NULL, lease_expires_at_ms = NULL
             WHERE project_id = $1 AND session_id = $2
               AND (SELECT COUNT(*) FROM session_headers WHERE project_id=$1 AND session_id=$2)=1
               AND lease_owner = $3 AND lease_epoch = $4",
        )
        .bind(scope.project_id)
        .bind(session_id)
        .bind(owner)
        .bind(epoch)
        .execute(scope.pool)
        .await
    }
    .map_err(|e| CoreError::Storage(format!("release pg lease: {e}")))?;
    Ok(res.rows_affected() > 0)
}
