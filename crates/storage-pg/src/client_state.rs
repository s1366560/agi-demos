//! Multi-replica PostgreSQL stores for browser client ES module asset tickets
//! (`client_asset_tickets`) and UI panel/session leases (`client_ui_leases`)
//! (`0013_cloud_multi_replica_state.sql`).

use std::collections::BTreeSet;

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::{
    plugin_registry::artifacts::{lock_active_artifacts_for_admission, ArtifactAdmissionError},
    sql_util::{advisory_lock_key, normalize_project},
};

/// Persisted browser ES module cookie ticket (`client_asset_tickets`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgAssetTicketRow {
    pub ticket_hash: String,
    pub session_json: Value,
    pub user_id: String,
    pub session_id: String,
    pub lease_id: Option<String>,
    pub revisions_json: Value,
    pub valid_until_secs: i64,
}

/// PostgreSQL-backed browser client asset ticket store shared across Cloud replicas.
#[derive(Clone)]
pub struct PgAssetTicketStore {
    pool: PgPool,
}

impl PgAssetTicketStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn insert(&self, row: &PgAssetTicketRow) -> CoreResult<()> {
        if row.ticket_hash.trim().is_empty()
            || row.user_id.trim().is_empty()
            || row.session_id.trim().is_empty()
        {
            return Err(CoreError::Plan(
                "asset ticket hash, user_id, and session_id cannot be empty".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO client_asset_tickets
                (ticket_hash, session_json, user_id, session_id, lease_id, revisions_json, valid_until_secs)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (ticket_hash) DO UPDATE SET
               session_json = EXCLUDED.session_json,
               user_id = EXCLUDED.user_id,
               session_id = EXCLUDED.session_id,
               lease_id = EXCLUDED.lease_id,
               revisions_json = EXCLUDED.revisions_json,
               valid_until_secs = EXCLUDED.valid_until_secs",
        )
        .bind(row.ticket_hash.trim())
        .bind(&row.session_json)
        .bind(row.user_id.trim())
        .bind(row.session_id.trim())
        .bind(row.lease_id.as_deref())
        .bind(&row.revisions_json)
        .bind(row.valid_until_secs)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert asset ticket: {e}")))?;
        Ok(())
    }

    /// Insert a ticket and opportunistically prune expired tickets relative to `now_secs`.
    pub async fn insert_and_prune(&self, row: &PgAssetTicketRow, now_secs: i64) -> CoreResult<()> {
        let _ = self.prune_expired(now_secs).await;
        self.insert(row).await
    }

    pub async fn lookup(
        &self,
        ticket_hash: &str,
        now_secs: i64,
    ) -> CoreResult<Option<PgAssetTicketRow>> {
        let clean_hash = ticket_hash.trim();
        if clean_hash.is_empty() {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT ticket_hash, session_json, user_id, session_id, lease_id, revisions_json, valid_until_secs
             FROM client_asset_tickets
             WHERE ticket_hash = $1 AND valid_until_secs > $2",
        )
        .bind(clean_hash)
        .bind(now_secs)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg lookup asset ticket: {e}")))?;
        Ok(row.as_ref().map(map_asset_ticket))
    }

    pub async fn revoke_by_lease(&self, lease_id: &str) -> CoreResult<u64> {
        let clean_lease = lease_id.trim();
        if clean_lease.is_empty() {
            return Ok(0);
        }
        let done = sqlx::query("DELETE FROM client_asset_tickets WHERE lease_id = $1")
            .bind(clean_lease)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg revoke asset ticket by lease: {e}")))?;
        Ok(done.rows_affected())
    }

    pub async fn revoke_by_session(&self, user_id: &str, session_id: &str) -> CoreResult<u64> {
        let clean_user = user_id.trim();
        let clean_session = session_id.trim();
        if clean_user.is_empty() || clean_session.is_empty() {
            return Ok(0);
        }
        let done =
            sqlx::query("DELETE FROM client_asset_tickets WHERE user_id = $1 AND session_id = $2")
                .bind(clean_user)
                .bind(clean_session)
                .execute(&self.pool)
                .await
                .map_err(|e| {
                    CoreError::Storage(format!("pg revoke asset ticket by session: {e}"))
                })?;
        Ok(done.rows_affected())
    }

    /// Revoke tickets matching `(user_id, session_id)` (and optional `tenant_id` / `lease_id`),
    /// returning the distinct `lease_id` cookie scopes whose cookies should be cleared.
    ///
    /// When `lease_id` is `None` (session logout), omits any lease ID still held by another
    /// active login so a transferred lease cookie is not prematurely cleared.
    pub async fn revoke_for_session(
        &self,
        user_id: &str,
        session_id: &str,
        tenant_id: Option<&str>,
        lease_id: Option<&str>,
        now_secs: i64,
    ) -> CoreResult<Vec<Option<String>>> {
        let clean_user = user_id.trim();
        let clean_session = session_id.trim();
        if clean_user.is_empty() || clean_session.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg revoke_for_session tx: {e}")))?;

        let deleted_leases: Vec<(Option<String>,)> = match (tenant_id, lease_id) {
            (Some(tid), Some(lid)) => {
                sqlx::query_as(
                    "DELETE FROM client_asset_tickets
                     WHERE user_id = $1
                       AND session_id = $2
                       AND session_json->>'tenant_id' = $3
                       AND lease_id = $4
                     RETURNING lease_id",
                )
                .bind(clean_user)
                .bind(clean_session)
                .bind(tid)
                .bind(lid)
                .fetch_all(&mut *tx)
                .await
            }
            (Some(tid), None) => {
                sqlx::query_as(
                    "DELETE FROM client_asset_tickets
                     WHERE user_id = $1
                       AND session_id = $2
                       AND session_json->>'tenant_id' = $3
                     RETURNING lease_id",
                )
                .bind(clean_user)
                .bind(clean_session)
                .bind(tid)
                .fetch_all(&mut *tx)
                .await
            }
            (None, Some(lid)) => {
                sqlx::query_as(
                    "DELETE FROM client_asset_tickets
                     WHERE user_id = $1
                       AND session_id = $2
                       AND lease_id = $3
                     RETURNING lease_id",
                )
                .bind(clean_user)
                .bind(clean_session)
                .bind(lid)
                .fetch_all(&mut *tx)
                .await
            }
            (None, None) => {
                sqlx::query_as(
                    "DELETE FROM client_asset_tickets
                     WHERE user_id = $1
                       AND session_id = $2
                     RETURNING lease_id",
                )
                .bind(clean_user)
                .bind(clean_session)
                .fetch_all(&mut *tx)
                .await
            }
        }
        .map_err(|e| CoreError::Storage(format!("pg revoke_for_session delete: {e}")))?;

        let mut expired: BTreeSet<Option<String>> = BTreeSet::new();
        expired.insert(lease_id.map(str::to_owned));
        for (lid,) in deleted_leases {
            expired.insert(lid);
        }

        if lease_id.is_none() {
            let candidate_leases: Vec<String> = expired
                .iter()
                .filter_map(|lid| lid.as_ref().cloned())
                .collect();
            if !candidate_leases.is_empty() {
                let still_live: Vec<(String,)> = sqlx::query_as(
                    "SELECT DISTINCT lease_id
                     FROM client_asset_tickets
                     WHERE lease_id = ANY($1) AND valid_until_secs > $2",
                )
                .bind(&candidate_leases)
                .bind(now_secs)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| {
                    CoreError::Storage(format!("pg revoke_for_session live check: {e}"))
                })?;
                for (live_lid,) in still_live {
                    expired.remove(&Some(live_lid));
                }
            }
        }

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg revoke_for_session commit: {e}")))?;
        Ok(expired.into_iter().collect())
    }

    pub async fn prune_expired(&self, now_secs: i64) -> CoreResult<u64> {
        let done = sqlx::query("DELETE FROM client_asset_tickets WHERE valid_until_secs <= $1")
            .bind(now_secs)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg prune expired asset tickets: {e}")))?;
        Ok(done.rows_affected())
    }
}

/// Persisted UI panel/session lease row (`client_ui_leases`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgUiLeaseRow {
    pub lease_id: String,
    pub owner_tenant: String,
    pub owner_user: String,
    pub plugin_id: String,
    pub payload_json: Value,
    pub expires_at_ms: i64,
}

/// PostgreSQL-backed UI panel/session lease store scoped to `project_id`.
#[derive(Clone)]
pub struct PgUiLeaseStore {
    pool: PgPool,
    project_id: String,
}

impl PgUiLeaseStore {
    pub fn new(pool: PgPool, project_id: &str) -> Self {
        Self {
            pool,
            project_id: normalize_project(project_id),
        }
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub async fn upsert(&self, row: &PgUiLeaseRow) -> CoreResult<()> {
        if row.lease_id.trim().is_empty() || row.plugin_id.trim().is_empty() {
            return Err(CoreError::Plan(
                "ui lease id and plugin_id cannot be empty".into(),
            ));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg upsert ui lease tx: {e}")))?;
        let pins = extract_ui_lease_pins(std::iter::once(row));
        lock_active_artifacts_for_admission(&mut tx, &self.project_id, &pins)
            .await
            .map_err(|e| map_ui_lease_admission_err("pg upsert ui lease", e))?;
        sqlx::query(
            "INSERT INTO client_ui_leases
                (lease_id, project_id, owner_tenant, owner_user, plugin_id, payload_json, expires_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (project_id, lease_id) DO UPDATE SET
               owner_tenant = EXCLUDED.owner_tenant,
               owner_user = EXCLUDED.owner_user,
               plugin_id = EXCLUDED.plugin_id,
               payload_json = EXCLUDED.payload_json,
               expires_at_ms = EXCLUDED.expires_at_ms",
        )
        .bind(row.lease_id.trim())
        .bind(&self.project_id)
        .bind(&row.owner_tenant)
        .bind(&row.owner_user)
        .bind(row.plugin_id.trim())
        .bind(&row.payload_json)
        .bind(row.expires_at_ms)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg upsert ui lease: {e}")))?;
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg upsert ui lease commit: {e}")))?;
        Ok(())
    }

    pub async fn get(&self, lease_id: &str, now_ms: i64) -> CoreResult<Option<PgUiLeaseRow>> {
        let clean_id = lease_id.trim();
        if clean_id.is_empty() {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT lease_id, owner_tenant, owner_user, plugin_id, payload_json, expires_at_ms
             FROM client_ui_leases
             WHERE project_id = $1 AND lease_id = $2 AND expires_at_ms > $3",
        )
        .bind(&self.project_id)
        .bind(clean_id)
        .bind(now_ms)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get ui lease: {e}")))?;
        Ok(row.as_ref().map(map_ui_lease))
    }

    pub async fn load_active(&self, now_ms: i64) -> CoreResult<Vec<PgUiLeaseRow>> {
        let rows = sqlx::query(
            "SELECT lease_id, owner_tenant, owner_user, plugin_id, payload_json, expires_at_ms
             FROM client_ui_leases
             WHERE project_id = $1 AND expires_at_ms > $2
             ORDER BY lease_id ASC",
        )
        .bind(&self.project_id)
        .bind(now_ms)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg load active ui leases: {e}")))?;
        Ok(rows.iter().map(map_ui_lease).collect())
    }

    pub async fn load_all(&self) -> CoreResult<Vec<PgUiLeaseRow>> {
        let rows = sqlx::query(
            "SELECT lease_id, owner_tenant, owner_user, plugin_id, payload_json, expires_at_ms
             FROM client_ui_leases
             WHERE project_id = $1
             ORDER BY lease_id ASC",
        )
        .bind(&self.project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg load all ui leases: {e}")))?;
        Ok(rows.iter().map(map_ui_lease).collect())
    }

    pub async fn delete(&self, lease_id: &str) -> CoreResult<bool> {
        let clean_id = lease_id.trim();
        if clean_id.is_empty() {
            return Ok(false);
        }
        let done =
            sqlx::query("DELETE FROM client_ui_leases WHERE project_id = $1 AND lease_id = $2")
                .bind(&self.project_id)
                .bind(clean_id)
                .execute(&self.pool)
                .await
                .map_err(|e| CoreError::Storage(format!("pg delete ui lease: {e}")))?;
        Ok(done.rows_affected() > 0)
    }

    /// Atomically replace the entire UI lease table for this `project_id` under a
    /// project-scoped transaction advisory lock.
    pub async fn replace_all(&self, rows: &[PgUiLeaseRow]) -> CoreResult<()> {
        for row in rows {
            if row.lease_id.trim().is_empty() || row.plugin_id.trim().is_empty() {
                return Err(CoreError::Plan(
                    "ui lease id and plugin_id cannot be empty".into(),
                ));
            }
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg replace_all ui leases tx: {e}")))?;

        let lock_key = advisory_lock_key("client_ui_leases", &self.project_id);
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(lock_key)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg replace_all ui leases lock: {e}")))?;

        let pins = extract_ui_lease_pins(rows.iter());
        lock_active_artifacts_for_admission(&mut tx, &self.project_id, &pins)
            .await
            .map_err(|e| map_ui_lease_admission_err("pg replace_all ui leases", e))?;

        sqlx::query("DELETE FROM client_ui_leases WHERE project_id = $1")
            .bind(&self.project_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg replace_all ui leases clear: {e}")))?;

        for row in rows {
            sqlx::query(
                "INSERT INTO client_ui_leases
                    (lease_id, project_id, owner_tenant, owner_user, plugin_id, payload_json, expires_at_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (project_id, lease_id) DO UPDATE SET
                   owner_tenant = EXCLUDED.owner_tenant,
                   owner_user = EXCLUDED.owner_user,
                   plugin_id = EXCLUDED.plugin_id,
                   payload_json = EXCLUDED.payload_json,
                   expires_at_ms = EXCLUDED.expires_at_ms",
            )
            .bind(row.lease_id.trim())
            .bind(&self.project_id)
            .bind(&row.owner_tenant)
            .bind(&row.owner_user)
            .bind(row.plugin_id.trim())
            .bind(&row.payload_json)
            .bind(row.expires_at_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg replace_all ui lease insert: {e}")))?;
        }

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg replace_all ui leases commit: {e}")))?;
        Ok(())
    }

    /// Execute an atomic read-modify-write transaction over all UI leases for
    /// this `project_id` under a project-scoped `pg_advisory_xact_lock`.
    ///
    /// Reads execute strictly *after* acquiring the advisory lock, and only
    /// deleted, inserted, or modified rows are written back before committing.
    pub async fn transact<F, R>(&self, mutate: F) -> CoreResult<R>
    where
        F: FnOnce(Vec<PgUiLeaseRow>) -> CoreResult<(Option<Vec<PgUiLeaseRow>>, R)>,
    {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg transact ui leases tx: {e}")))?;

        let lock_key = advisory_lock_key("client_ui_leases", &self.project_id);
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(lock_key)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg transact ui leases lock: {e}")))?;

        let raw_rows = sqlx::query(
            "SELECT lease_id, owner_tenant, owner_user, plugin_id, payload_json, expires_at_ms
             FROM client_ui_leases
             WHERE project_id = $1
             ORDER BY lease_id ASC",
        )
        .bind(&self.project_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg transact ui leases select: {e}")))?;

        let current: Vec<PgUiLeaseRow> = raw_rows.iter().map(map_ui_lease).collect();
        let current_by_id: std::collections::BTreeMap<String, PgUiLeaseRow> = current
            .iter()
            .map(|r| (r.lease_id.clone(), r.clone()))
            .collect();

        let (updated_opt, result) = mutate(current)?;
        let Some(updated) = updated_opt else {
            return Ok(result);
        };

        for row in &updated {
            if row.lease_id.trim().is_empty() || row.plugin_id.trim().is_empty() {
                return Err(CoreError::Plan(
                    "ui lease id and plugin_id cannot be empty".into(),
                ));
            }
        }

        let changed_rows: Vec<&PgUiLeaseRow> = updated
            .iter()
            .filter(|row| current_by_id.get(row.lease_id.trim()) != Some(*row))
            .collect();
        let pins = extract_ui_lease_pins(changed_rows.iter().copied());
        lock_active_artifacts_for_admission(&mut tx, &self.project_id, &pins)
            .await
            .map_err(|e| map_ui_lease_admission_err("pg transact ui leases", e))?;

        let next_ids: std::collections::HashSet<&str> =
            updated.iter().map(|r| r.lease_id.trim()).collect();

        for old_id in current_by_id.keys() {
            if !next_ids.contains(old_id.as_str()) {
                sqlx::query("DELETE FROM client_ui_leases WHERE project_id = $1 AND lease_id = $2")
                    .bind(&self.project_id)
                    .bind(old_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| CoreError::Storage(format!("pg transact ui lease delete: {e}")))?;
            }
        }

        for row in &updated {
            let clean_id = row.lease_id.trim();
            if current_by_id.get(clean_id) == Some(row) {
                continue;
            }
            sqlx::query(
                "INSERT INTO client_ui_leases
                    (lease_id, project_id, owner_tenant, owner_user, plugin_id, payload_json, expires_at_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (project_id, lease_id) DO UPDATE SET
                   owner_tenant = EXCLUDED.owner_tenant,
                   owner_user = EXCLUDED.owner_user,
                   plugin_id = EXCLUDED.plugin_id,
                   payload_json = EXCLUDED.payload_json,
                   expires_at_ms = EXCLUDED.expires_at_ms",
            )
            .bind(clean_id)
            .bind(&self.project_id)
            .bind(&row.owner_tenant)
            .bind(&row.owner_user)
            .bind(row.plugin_id.trim())
            .bind(&row.payload_json)
            .bind(row.expires_at_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg transact ui lease upsert: {e}")))?;
        }

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg transact ui leases commit: {e}")))?;
        Ok(result)
    }

    pub async fn prune_expired(&self, now_ms: i64) -> CoreResult<u64> {
        let done = sqlx::query(
            "DELETE FROM client_ui_leases WHERE project_id = $1 AND expires_at_ms <= $2",
        )
        .bind(&self.project_id)
        .bind(now_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg prune expired ui leases: {e}")))?;
        Ok(done.rows_affected())
    }

    pub async fn delete_by_plugin(&self, plugin_id: &str) -> CoreResult<u64> {
        let clean_plugin = plugin_id.trim();
        if clean_plugin.is_empty() {
            return Ok(0);
        }
        let done =
            sqlx::query("DELETE FROM client_ui_leases WHERE project_id = $1 AND plugin_id = $2")
                .bind(&self.project_id)
                .bind(clean_plugin)
                .execute(&self.pool)
                .await
                .map_err(|e| CoreError::Storage(format!("pg delete ui leases by plugin: {e}")))?;
        Ok(done.rows_affected())
    }
}

fn map_asset_ticket(row: &sqlx::postgres::PgRow) -> PgAssetTicketRow {
    PgAssetTicketRow {
        ticket_hash: row.get("ticket_hash"),
        session_json: row.get("session_json"),
        user_id: row.get("user_id"),
        session_id: row.get("session_id"),
        lease_id: row.get("lease_id"),
        revisions_json: row.get("revisions_json"),
        valid_until_secs: row.get("valid_until_secs"),
    }
}

fn extract_ui_lease_pins<'a>(
    rows: impl IntoIterator<Item = &'a PgUiLeaseRow>,
) -> Vec<(&'a str, &'a str)> {
    let mut pins = Vec::new();
    for row in rows {
        if let Some(pin_map) = row.payload_json.get("pins").and_then(Value::as_object) {
            for (plugin_id, pin_val) in pin_map {
                if let Some(artifact) = pin_val.get("artifact").and_then(Value::as_str) {
                    if !artifact.is_empty() {
                        pins.push((plugin_id.as_str(), artifact));
                    }
                }
            }
        }
    }
    pins
}

fn map_ui_lease_admission_err(context: &str, err: ArtifactAdmissionError) -> CoreError {
    match err {
        ArtifactAdmissionError::NotActive {
            plugin_id,
            artifact,
        } => CoreError::Plan(format!(
            "{context}: pinned artifact '{artifact}' for plugin '{plugin_id}' is no longer active"
        )),
        ArtifactAdmissionError::Storage(sql_err) => {
            CoreError::Storage(format!("{context} artifact lock: {sql_err}"))
        }
    }
}

fn map_ui_lease(row: &sqlx::postgres::PgRow) -> PgUiLeaseRow {
    PgUiLeaseRow {
        lease_id: row.get("lease_id"),
        owner_tenant: row.get("owner_tenant"),
        owner_user: row.get("owner_user"),
        plugin_id: row.get("plugin_id"),
        payload_json: row.get("payload_json"),
        expires_at_ms: row.get("expires_at_ms"),
    }
}
