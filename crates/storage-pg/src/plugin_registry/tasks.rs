//! Cluster-wide persistent FIFO task queue (`plugin_tasks`) with fenced lease takeover
//! and bounded audit log (`plugin_hub_logs`) (RFC 0001 Sections 5.3 & 6.2).

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{postgres::PgRow, Row};

use crate::sql_util::advisory_lock_key;

use super::{
    is_pg_unique_violation, PgPluginRegistryStore, PluginTaskOperation, PluginTaskStatus,
    MAX_HUB_LOG_ROWS, MAX_TASK_LOG_LINES,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginTaskRecord {
    pub task_id: String,
    pub project_id: String,
    pub profile_name: String,
    pub batch_id: Option<String>,
    pub plugin_id: String,
    pub operation: PluginTaskOperation,
    pub idempotency_key: Option<String>,
    pub expected_patch_revision: Option<i64>,
    pub request_json: Value,
    pub status: PluginTaskStatus,
    pub claimed_by_replica: Option<String>,
    pub lease_epoch: i64,
    pub lease_expires_at_ms: Option<i64>,
    pub attempt_count: i32,
    pub target_desired_revision: Option<i64>,
    pub result_json: Option<Value>,
    pub error_message: Option<String>,
    pub log_lines_json: Value,
    pub created_at_ms: i64,
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct EnqueuePluginTaskInput {
    pub task_id: String,
    pub batch_id: Option<String>,
    pub plugin_id: String,
    pub operation: PluginTaskOperation,
    pub idempotency_key: Option<String>,
    pub expected_patch_revision: Option<i64>,
    /// Strictly redacted request parameters (never contains secrets/credentials).
    pub request_json: Value,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueTaskOutcome {
    Enqueued(PluginTaskRecord),
    Deduplicated(PluginTaskRecord),
    ActivePluginConflict,
}

#[derive(Debug, Clone)]
pub struct FinishPluginTaskInput<'a> {
    pub task_id: &'a str,
    pub replica_id: &'a str,
    pub expected_epoch: i64,
    pub final_status: PluginTaskStatus,
    pub target_desired_revision: Option<i64>,
    pub result_json: Option<&'a Value>,
    pub error_message: Option<&'a str>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginHubLogRecord {
    pub seq: i64,
    pub project_id: String,
    pub profile_name: String,
    pub replica_id: String,
    pub plugin_id: Option<String>,
    pub action: String,
    pub level: String,
    pub message: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct NewPluginHubLog {
    pub replica_id: String,
    pub plugin_id: Option<String>,
    pub action: String,
    pub level: String,
    pub message: String,
    pub now_ms: i64,
}

fn map_task_row(row: &PgRow) -> CoreResult<PluginTaskRecord> {
    let op_raw: String = row.get("operation");
    let status_raw: String = row.get("status");
    Ok(PluginTaskRecord {
        task_id: row.get("task_id"),
        project_id: row.get("project_id"),
        profile_name: row.get("profile_name"),
        batch_id: row.get("batch_id"),
        plugin_id: row.get("plugin_id"),
        operation: PluginTaskOperation::parse(&op_raw)?,
        idempotency_key: row.get("idempotency_key"),
        expected_patch_revision: row.get("expected_patch_revision"),
        request_json: row.get("request_json"),
        status: PluginTaskStatus::parse(&status_raw)?,
        claimed_by_replica: row.get("claimed_by_replica"),
        lease_epoch: row.get("lease_epoch"),
        lease_expires_at_ms: row.get("lease_expires_at_ms"),
        attempt_count: row.get("attempt_count"),
        target_desired_revision: row.get("target_desired_revision"),
        result_json: row.get("result_json"),
        error_message: row.get("error_message"),
        log_lines_json: row.get("log_lines_json"),
        created_at_ms: row.get("created_at_ms"),
        started_at_ms: row.get("started_at_ms"),
        finished_at_ms: row.get("finished_at_ms"),
    })
}

fn map_hub_log_row(row: &PgRow) -> PluginHubLogRecord {
    PluginHubLogRecord {
        seq: row.get("seq"),
        project_id: row.get("project_id"),
        profile_name: row.get("profile_name"),
        replica_id: row.get("replica_id"),
        plugin_id: row.get("plugin_id"),
        action: row.get("action"),
        level: row.get("level"),
        message: row.get("message"),
        created_at_ms: row.get("created_at_ms"),
    }
}

/// Append a log line while bounding the JSON array strictly to [`MAX_TASK_LOG_LINES`].
pub(crate) fn push_bounded_task_log(existing: &Value, line: String) -> Value {
    let mut lines: Vec<Value> = existing.as_array().cloned().unwrap_or_default();
    lines.push(Value::String(line));
    if lines.len() > MAX_TASK_LOG_LINES {
        let drop_n = lines.len() - MAX_TASK_LOG_LINES;
        lines.drain(0..drop_n);
    }
    Value::Array(lines)
}

impl PgPluginRegistryStore {
    /// Enqueue a cluster plugin task, enforcing both `idempotency_key` deduplication and
    /// at-most-one active (`pending`/`running`) task per `(project_id, profile_name, plugin_id)`.
    pub async fn enqueue_task(
        &self,
        input: &EnqueuePluginTaskInput,
    ) -> CoreResult<EnqueueTaskOutcome> {
        if input.task_id.trim().is_empty() || input.plugin_id.trim().is_empty() {
            return Err(CoreError::Plan(
                "plugin task task_id and plugin_id must be non-empty".into(),
            ));
        }
        let clean_idem = input
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(idem) = clean_idem {
            if let Some(existing) = self.find_task_by_idempotency_key(idem).await? {
                if existing.plugin_id != input.plugin_id.trim()
                    || existing.operation != input.operation
                {
                    return Err(CoreError::Plan(format!(
                        "idempotency_key '{idem}' already bound to plugin '{}' ({})",
                        existing.plugin_id,
                        existing.operation.as_str()
                    )));
                }
                return Ok(EnqueueTaskOutcome::Deduplicated(existing));
            }
        }

        let res = sqlx::query(
            "INSERT INTO plugin_tasks (
                task_id, project_id, profile_name, batch_id, plugin_id,
                operation, idempotency_key, expected_patch_revision,
                request_json, status, created_at_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'pending', $10)
             RETURNING *",
        )
        .bind(input.task_id.trim())
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(input.batch_id.as_deref())
        .bind(input.plugin_id.trim())
        .bind(input.operation.as_str())
        .bind(clean_idem)
        .bind(input.expected_patch_revision)
        .bind(&input.request_json)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await;

        match res {
            Ok(row) => Ok(EnqueueTaskOutcome::Enqueued(map_task_row(&row)?)),
            Err(err) if is_pg_unique_violation(&err) => {
                if let Some(idem) = clean_idem {
                    if let Some(existing) = self.find_task_by_idempotency_key(idem).await? {
                        if existing.plugin_id != input.plugin_id.trim()
                            || existing.operation != input.operation
                        {
                            return Err(CoreError::Plan(format!(
                                "idempotency_key '{idem}' already bound to plugin '{}' ({})",
                                existing.plugin_id,
                                existing.operation.as_str()
                            )));
                        }
                        return Ok(EnqueueTaskOutcome::Deduplicated(existing));
                    }
                }
                let active_exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                        SELECT 1 FROM plugin_tasks
                        WHERE project_id = $1 AND profile_name = $2
                          AND plugin_id = $3 AND status IN ('pending', 'running')
                     )",
                )
                .bind(&self.project_id)
                .bind(&self.profile_name)
                .bind(input.plugin_id.trim())
                .fetch_one(&self.pool)
                .await
                .map_err(|e| CoreError::Storage(format!("pg check active plugin task: {e}")))?;
                if active_exists {
                    Ok(EnqueueTaskOutcome::ActivePluginConflict)
                } else {
                    Err(CoreError::Storage(format!(
                        "pg enqueue plugin task conflict: {err}"
                    )))
                }
            }
            Err(err) => Err(CoreError::Storage(format!("pg enqueue plugin task: {err}"))),
        }
    }

    async fn find_task_by_idempotency_key(
        &self,
        idempotency_key: &str,
    ) -> CoreResult<Option<PluginTaskRecord>> {
        let row = sqlx::query(
            "SELECT * FROM plugin_tasks
             WHERE project_id = $1 AND profile_name = $2 AND idempotency_key = $3",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg lookup task by idempotency_key: {e}")))?;
        row.as_ref().map(map_task_row).transpose()
    }

    fn task_queue_lock_key(&self) -> i64 {
        advisory_lock_key(
            &format!("plugin_tasks:{}", self.project_id),
            &self.profile_name,
        )
    }

    /// Claim the next eligible FIFO task for `(project_id, profile_name)` while preserving
    /// strict scoped serial execution (RFC 0001 Section 5.3):
    /// - Acquires a per-`(project_id, profile_name)` PG advisory transaction lock.
    /// - If a `running` task already exists in this scope:
    ///   - While its lease is live (`lease_expires_at_ms >= now_ms`), returns `Ok(None)` so no
    ///     subsequent pending task can execute out of order.
    ///   - When its lease has expired and `attempt_count < max_attempts`, reclaims that head task
    ///     in place (`lease_epoch + 1`, `attempt_count + 1`).
    ///   - When its lease has expired and `attempt_count >= max_attempts`, returns `Ok(None)`
    ///     until [`Self::fail_exhausted_expired_tasks`] transitions it to `failed`.
    /// - Only when zero `running` tasks exist does it claim the earliest `pending` task.
    pub async fn claim_next_task(
        &self,
        replica_id: &str,
        lease_ttl_ms: i64,
        max_attempts: i32,
        now_ms: i64,
    ) -> CoreResult<Option<PluginTaskRecord>> {
        if replica_id.trim().is_empty() || lease_ttl_ms <= 0 || max_attempts <= 0 {
            return Err(CoreError::Plan(
                "claim_next_task requires non-empty replica_id and positive lease_ttl_ms/max_attempts"
                    .into(),
            ));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg claim task tx: {e}")))?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.task_queue_lock_key())
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg lock plugin task queue: {e}")))?;

        let running_head: Option<(String, Option<i64>, i32)> = sqlx::query_as(
            "SELECT task_id, lease_expires_at_ms, attempt_count
             FROM plugin_tasks
             WHERE project_id = $1 AND profile_name = $2 AND status = 'running'
             ORDER BY created_at_ms ASC, task_id ASC
             LIMIT 1
             FOR UPDATE",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg inspect running task head: {e}")))?;

        let target_task_id = match running_head {
            Some((task_id, lease_expires_at_ms, attempt_count)) => {
                let lease_live = lease_expires_at_ms.is_some_and(|exp| exp >= now_ms);
                if lease_live || attempt_count >= max_attempts {
                    tx.commit().await.map_err(|e| {
                        CoreError::Storage(format!("pg close busy task queue tx: {e}"))
                    })?;
                    return Ok(None);
                }
                task_id
            }
            None => {
                let next_pending: Option<(String,)> = sqlx::query_as(
                    "SELECT task_id FROM plugin_tasks
                     WHERE project_id = $1 AND profile_name = $2 AND status = 'pending'
                     ORDER BY created_at_ms ASC, task_id ASC
                     LIMIT 1
                     FOR UPDATE",
                )
                .bind(&self.project_id)
                .bind(&self.profile_name)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| CoreError::Storage(format!("pg select pending task head: {e}")))?;
                let Some((task_id,)) = next_pending else {
                    tx.commit()
                        .await
                        .map_err(|e| CoreError::Storage(format!("pg close empty claim tx: {e}")))?;
                    return Ok(None);
                };
                task_id
            }
        };

        let expires_at_ms = now_ms.saturating_add(lease_ttl_ms);
        let claimed = sqlx::query(
            "UPDATE plugin_tasks
             SET status = 'running',
                 claimed_by_replica = $2,
                 lease_epoch = lease_epoch + 1,
                 lease_expires_at_ms = $3,
                 attempt_count = attempt_count + 1,
                 started_at_ms = COALESCE(started_at_ms, $4)
             WHERE task_id = $1
             RETURNING *",
        )
        .bind(&target_task_id)
        .bind(replica_id.trim())
        .bind(expires_at_ms)
        .bind(now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg claim task update: {e}")))?;

        let record = map_task_row(&claimed)?;
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit claim task: {e}")))?;
        Ok(Some(record))
    }

    /// Renew a running task lease strictly fenced by `(claimed_by_replica, lease_epoch)`.
    pub async fn renew_task_lease(
        &self,
        task_id: &str,
        replica_id: &str,
        expected_epoch: i64,
        lease_ttl_ms: i64,
        now_ms: i64,
    ) -> CoreResult<bool> {
        let expires_at_ms = now_ms.saturating_add(lease_ttl_ms.max(1));
        let done = sqlx::query(
            "UPDATE plugin_tasks
             SET lease_expires_at_ms = $6
             WHERE task_id = $1
               AND project_id = $2
               AND profile_name = $3
               AND status = 'running'
               AND claimed_by_replica = $4
               AND lease_epoch = $5",
        )
        .bind(task_id.trim())
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(replica_id.trim())
        .bind(expected_epoch)
        .bind(expires_at_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg renew task lease: {e}")))?;
        Ok(done.rows_affected() > 0)
    }

    /// Append a bounded progress log line (`<= 120` retained lines) under the active lease fence.
    pub async fn append_task_log(
        &self,
        task_id: &str,
        replica_id: &str,
        expected_epoch: i64,
        line: &str,
    ) -> CoreResult<bool> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg append task log tx: {e}")))?;
        let existing: Option<(Value,)> = sqlx::query_as(
            "SELECT log_lines_json FROM plugin_tasks
             WHERE task_id = $1
               AND project_id = $2
               AND profile_name = $3
               AND status = 'running'
               AND claimed_by_replica = $4
               AND lease_epoch = $5
             FOR UPDATE",
        )
        .bind(task_id.trim())
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(replica_id.trim())
        .bind(expected_epoch)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg lock task for log append: {e}")))?;

        let Some((current_logs,)) = existing else {
            tx.rollback()
                .await
                .map_err(|e| CoreError::Storage(format!("pg rollback task log: {e}")))?;
            return Ok(false);
        };
        let next_logs = push_bounded_task_log(&current_logs, line.to_string());
        sqlx::query("UPDATE plugin_tasks SET log_lines_json = $2 WHERE task_id = $1")
            .bind(task_id.trim())
            .bind(&next_logs)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg update task log_lines_json: {e}")))?;
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit task log: {e}")))?;
        Ok(true)
    }

    /// Transition a running task to a terminal status (`succeeded`, `failed`, or `cancelled`)
    /// strictly fenced by `(claimed_by_replica, lease_epoch)`.
    pub async fn finish_task(
        &self,
        input: &FinishPluginTaskInput<'_>,
    ) -> CoreResult<Option<PluginTaskRecord>> {
        if matches!(
            input.final_status,
            PluginTaskStatus::Pending | PluginTaskStatus::Running
        ) {
            return Err(CoreError::Plan(
                "finish_task requires a terminal status (succeeded, failed, cancelled)".into(),
            ));
        }
        let row = sqlx::query(
            "UPDATE plugin_tasks
             SET status = $6,
                 target_desired_revision = $7,
                 result_json = $8,
                 error_message = $9,
                 finished_at_ms = $10,
                 lease_expires_at_ms = NULL
             WHERE task_id = $1
               AND project_id = $2
               AND profile_name = $3
               AND status = 'running'
               AND claimed_by_replica = $4
               AND lease_epoch = $5
             RETURNING *",
        )
        .bind(input.task_id.trim())
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(input.replica_id.trim())
        .bind(input.expected_epoch)
        .bind(input.final_status.as_str())
        .bind(input.target_desired_revision)
        .bind(input.result_json)
        .bind(input.error_message)
        .bind(input.now_ms)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg finish plugin task: {e}")))?;
        row.as_ref().map(map_task_row).transpose()
    }

    /// Mark expired running tasks that exhausted `max_attempts` as `failed`.
    pub async fn fail_exhausted_expired_tasks(
        &self,
        max_attempts: i32,
        now_ms: i64,
        reason: &str,
    ) -> CoreResult<u64> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg fail exhausted tasks tx: {e}")))?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.task_queue_lock_key())
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg lock task queue for fail: {e}")))?;
        let done = sqlx::query(
            "UPDATE plugin_tasks
             SET status = 'failed',
                 error_message = $5,
                 finished_at_ms = $4,
                 lease_expires_at_ms = NULL
             WHERE project_id = $1 AND profile_name = $2
               AND status = 'running'
               AND lease_expires_at_ms IS NOT NULL
               AND lease_expires_at_ms < $4
               AND attempt_count >= $3",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(max_attempts)
        .bind(now_ms)
        .bind(reason)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg fail exhausted expired tasks: {e}")))?;
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit fail exhausted tasks: {e}")))?;
        Ok(done.rows_affected())
    }

    pub async fn get_task(&self, task_id: &str) -> CoreResult<Option<PluginTaskRecord>> {
        let row = sqlx::query(
            "SELECT * FROM plugin_tasks
             WHERE task_id = $1 AND project_id = $2 AND profile_name = $3",
        )
        .bind(task_id.trim())
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get plugin task: {e}")))?;
        row.as_ref().map(map_task_row).transpose()
    }

    pub async fn list_tasks(&self, limit: i64) -> CoreResult<Vec<PluginTaskRecord>> {
        let rows = sqlx::query(
            "SELECT * FROM plugin_tasks
             WHERE project_id = $1 AND profile_name = $2
             ORDER BY created_at_ms DESC, task_id DESC
             LIMIT $3",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(limit.clamp(1, 500))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list plugin tasks: {e}")))?;
        rows.iter().map(map_task_row).collect()
    }

    /// Append a cluster-visible audit entry to `plugin_hub_logs` and retain at most
    /// [`MAX_HUB_LOG_ROWS`] (`2,000`) entries for `(project_id, profile_name)`.
    pub async fn append_hub_log(&self, entry: &NewPluginHubLog) -> CoreResult<PluginHubLogRecord> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg append hub log tx: {e}")))?;
        let inserted = sqlx::query(
            "INSERT INTO plugin_hub_logs
                (project_id, profile_name, replica_id, plugin_id, action, level, message, created_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             RETURNING *",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(entry.replica_id.trim())
        .bind(entry.plugin_id.as_deref())
        .bind(entry.action.trim())
        .bind(entry.level.trim())
        .bind(&entry.message)
        .bind(entry.now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert plugin_hub_logs: {e}")))?;

        sqlx::query(
            "DELETE FROM plugin_hub_logs
             WHERE project_id = $1 AND profile_name = $2
               AND seq NOT IN (
                   SELECT seq FROM plugin_hub_logs
                   WHERE project_id = $1 AND profile_name = $2
                   ORDER BY seq DESC
                   LIMIT $3
               )",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(MAX_HUB_LOG_ROWS)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg trim plugin_hub_logs: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit plugin_hub_logs: {e}")))?;
        Ok(map_hub_log_row(&inserted))
    }

    pub async fn list_hub_logs(&self, limit: i64) -> CoreResult<Vec<PluginHubLogRecord>> {
        let rows = sqlx::query(
            "SELECT * FROM plugin_hub_logs
             WHERE project_id = $1 AND profile_name = $2
             ORDER BY seq DESC
             LIMIT $3",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(limit.clamp(1, MAX_HUB_LOG_ROWS))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list plugin_hub_logs: {e}")))?;
        Ok(rows.iter().map(map_hub_log_row).collect())
    }

    /// Construct a default redacted empty JSON object for task requests.
    pub fn empty_request_json() -> Value {
        json!({})
    }
}
