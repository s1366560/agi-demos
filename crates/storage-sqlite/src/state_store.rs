//! Durable single-file SQLite state store for runtime settings, per-session
//! Plan Mode & Plans, Live Todos, Deliverables, Active Goals, and declarative
//! Workflow definitions & run history (zero state loss across host restarts).

use std::sync::{Arc, Mutex};

use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::pool::SqliteDb;

mod workflows;

fn normalize_state_tenant(raw: Option<String>) -> String {
    match raw {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => "default".to_string(),
    }
}

fn session_owned_by_tenant(
    tx: &Transaction<'_>,
    session_id: &str,
    expected_tenant: &str,
) -> CoreResult<bool> {
    let target = normalize_state_tenant(Some(expected_tenant.to_string()));
    let owner_opt: Option<Option<String>> = tx
        .query_row(
            "SELECT tenant_id FROM session_headers WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| CoreError::Storage(format!("verify session owner: {e}")))?;
    Ok(owner_opt.is_some_and(|raw| normalize_state_tenant(raw) == target))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSettingRow {
    pub namespace: String,
    pub value_json: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPlanRow {
    pub session_id: String,
    pub mode: String,
    pub version: u32,
    pub title: Option<String>,
    pub content_markdown: Option<String>,
    pub status: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTodosRow {
    pub session_id: String,
    pub items_json: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredDeliverableRow {
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub kind: String,
    pub content: String,
    pub path: Option<String>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGoalRow {
    pub session_id: String,
    pub title: String,
    pub criteria_json: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredWorkflowRow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub steps_json: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredWorkflowRunRow {
    pub run_id: String,
    pub workflow_id: String,
    pub session_id: String,
    pub status: String,
    pub steps_json: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAuditRow {
    pub id: String,
    pub kind: String,
    pub session_id: Option<String>,
    pub agent_id: String,
    pub tool_name: String,
    pub verdict: String,
    pub rationale: String,
    pub latency_ms: u64,
    pub payload_json: String,
    pub created_at_ms: i64,
}

#[derive(Clone)]
pub struct SqliteStateStore {
    pub(crate) db: SqliteDb,
}

impl SqliteStateStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            db: SqliteDb::from_writer(conn),
        }
    }

    pub(crate) fn from_db(db: SqliteDb) -> Self {
        Self { db }
    }

    pub fn save_plan(&self, row: &StoredPlanRow) -> CoreResult<()> {
        self.db.write_sync(|conn| Self::upsert_plan_on(conn, row))
    }

    /// Legacy Cloud writes have neither a project nor an authoritative owner.
    /// Only identify restrictions here. No plan payload may be exported by ID.
    /// Prefer the current document, since an imported row can later be resolved.
    pub fn restricted_plan_sessions(&self) -> CoreResult<Vec<String>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "WITH current_plans AS (
                        SELECT i.session_id,d.payload FROM session_documents d
                        JOIN session_document_instances i USING(generation) WHERE d.purpose='plans'
                     )
                     SELECT session_id FROM current_plans
                     WHERE json_extract(payload,'$.mode') IS NOT 'execute'
                        OR json_extract(payload,'$.plan.status') = 'pending_approval'
                        OR json_extract(payload,'$.outbox.status') IN ('pending','unknown')
                     UNION ALL
                     SELECT session_id FROM session_plans p
                     WHERE (mode <> 'execute' OR status = 'pending_approval')
                       AND NOT EXISTS (SELECT 1 FROM current_plans c WHERE c.session_id=p.session_id)",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| r.get(0))
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            rows.collect::<Result<_, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))
        })
    }

    pub fn save_plan_for_tenant(
        &self,
        row: &StoredPlanRow,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.db.write_sync(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| CoreError::Storage(format!("save plan tx: {e}")))?;
            if !session_owned_by_tenant(&tx, &row.session_id, expected_tenant)? {
                return Ok(false);
            }
            Self::upsert_plan_on(&tx, row)?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("save plan commit: {e}")))?;
            Ok(true)
        })
    }

    pub fn delete_plan(&self, session_id: &str) -> CoreResult<()> {
        self.db.write_sync(|conn| {
            conn.execute(
                "DELETE FROM session_plans WHERE session_id = ?1",
                params![session_id],
            )
            .map_err(|e| CoreError::Storage(format!("delete session plan: {e}")))?;
            Ok(())
        })
    }

    fn upsert_plan_on(conn: &Connection, row: &StoredPlanRow) -> CoreResult<()> {
        conn.execute(
            "INSERT INTO session_plans
             (session_id, mode, version, title, content_markdown, status, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id) DO UPDATE SET
               mode = excluded.mode,
               version = excluded.version,
               title = excluded.title,
               content_markdown = excluded.content_markdown,
               status = excluded.status,
               updated_at_ms = excluded.updated_at_ms",
            params![
                row.session_id,
                row.mode,
                row.version as i64,
                row.title,
                row.content_markdown,
                row.status,
                row.updated_at_ms,
            ],
        )
        .map_err(|e| CoreError::Storage(format!("save session plan: {e}")))?;
        Ok(())
    }

    pub fn load_plans(&self) -> CoreResult<Vec<StoredPlanRow>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT session_id, mode, version, title, content_markdown, status, updated_at_ms
                     FROM session_plans",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(StoredPlanRow {
                        session_id: r.get(0)?,
                        mode: r.get(1)?,
                        version: r.get::<_, i64>(2)?.max(0) as u32,
                        title: r.get(3)?,
                        content_markdown: r.get(4)?,
                        status: r.get(5)?,
                        updated_at_ms: r.get(6)?,
                    })
                })
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
    }

    pub fn save_todos(
        &self,
        session_id: &str,
        items_json: &str,
        updated_at_ms: i64,
    ) -> CoreResult<()> {
        self.db
            .write_sync(|conn| Self::upsert_todos_on(conn, session_id, items_json, updated_at_ms))
    }

    pub fn save_todos_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        items_json: &str,
        updated_at_ms: i64,
    ) -> CoreResult<bool> {
        self.db.write_sync(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| CoreError::Storage(format!("save todos tx: {e}")))?;
            if !session_owned_by_tenant(&tx, session_id, expected_tenant)? {
                return Ok(false);
            }
            Self::upsert_todos_on(&tx, session_id, items_json, updated_at_ms)?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("save todos commit: {e}")))?;
            Ok(true)
        })
    }

    pub fn delete_todos(&self, session_id: &str) -> CoreResult<()> {
        self.db.write_sync(|conn| {
            conn.execute(
                "DELETE FROM session_todos WHERE session_id = ?1",
                params![session_id],
            )
            .map_err(|e| CoreError::Storage(format!("delete session todos: {e}")))?;
            Ok(())
        })
    }

    fn upsert_todos_on(
        conn: &Connection,
        session_id: &str,
        items_json: &str,
        updated_at_ms: i64,
    ) -> CoreResult<()> {
        conn.execute(
            "INSERT INTO session_todos (session_id, items_json, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id) DO UPDATE SET
               items_json = excluded.items_json,
               updated_at_ms = excluded.updated_at_ms",
            params![session_id, items_json, updated_at_ms],
        )
        .map_err(|e| CoreError::Storage(format!("save session todos: {e}")))?;
        Ok(())
    }

    pub fn load_todos(&self) -> CoreResult<Vec<StoredTodosRow>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare("SELECT session_id, items_json, updated_at_ms FROM session_todos")
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(StoredTodosRow {
                        session_id: r.get(0)?,
                        items_json: r.get(1)?,
                        updated_at_ms: r.get(2)?,
                    })
                })
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
    }

    pub fn insert_deliverable(&self, row: &StoredDeliverableRow) -> CoreResult<()> {
        self.db
            .write_sync(|conn| Self::insert_deliverable_on(conn, row))
    }

    pub fn insert_deliverable_for_tenant(
        &self,
        row: &StoredDeliverableRow,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.db.write_sync(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| CoreError::Storage(format!("insert deliverable tx: {e}")))?;
            if !session_owned_by_tenant(&tx, &row.session_id, expected_tenant)? {
                return Ok(false);
            }
            Self::insert_deliverable_on(&tx, row)?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("insert deliverable commit: {e}")))?;
            Ok(true)
        })
    }

    pub fn delete_deliverables(&self, session_id: &str) -> CoreResult<()> {
        self.db.write_sync(|conn| {
            conn.execute(
                "DELETE FROM session_deliverables WHERE session_id = ?1",
                params![session_id],
            )
            .map_err(|e| CoreError::Storage(format!("delete deliverables: {e}")))?;
            Ok(())
        })
    }

    fn insert_deliverable_on(conn: &Connection, row: &StoredDeliverableRow) -> CoreResult<()> {
        conn.execute(
            "INSERT OR REPLACE INTO session_deliverables
             (id, session_id, title, kind, content, path, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                row.id,
                row.session_id,
                row.title,
                row.kind,
                row.content,
                row.path,
                row.created_at_ms,
            ],
        )
        .map_err(|e| CoreError::Storage(format!("insert deliverable: {e}")))?;
        Ok(())
    }

    pub fn load_deliverables(&self) -> CoreResult<Vec<StoredDeliverableRow>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, session_id, title, kind, content, path, created_at_ms
                     FROM session_deliverables
                     ORDER BY created_at_ms ASC",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(StoredDeliverableRow {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        title: r.get(2)?,
                        kind: r.get(3)?,
                        content: r.get(4)?,
                        path: r.get(5)?,
                        created_at_ms: r.get(6)?,
                    })
                })
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
    }

    pub fn save_goal(&self, row: &StoredGoalRow) -> CoreResult<()> {
        self.db.write_sync(|conn| Self::upsert_goal_on(conn, row))
    }

    pub fn save_goal_for_tenant(
        &self,
        row: &StoredGoalRow,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.db.write_sync(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| CoreError::Storage(format!("save goal tx: {e}")))?;
            if !session_owned_by_tenant(&tx, &row.session_id, expected_tenant)? {
                return Ok(false);
            }
            Self::upsert_goal_on(&tx, row)?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("save goal commit: {e}")))?;
            Ok(true)
        })
    }

    fn upsert_goal_on(conn: &Connection, row: &StoredGoalRow) -> CoreResult<()> {
        conn.execute(
            "INSERT INTO session_goals (session_id, title, criteria_json, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id) DO UPDATE SET
               title = excluded.title,
               criteria_json = excluded.criteria_json,
               updated_at_ms = excluded.updated_at_ms",
            params![
                row.session_id,
                row.title,
                row.criteria_json,
                row.updated_at_ms
            ],
        )
        .map_err(|e| CoreError::Storage(format!("save goal: {e}")))?;
        Ok(())
    }

    pub fn delete_goal(&self, session_id: &str) -> CoreResult<()> {
        self.db.write_sync(|conn| {
            conn.execute(
                "DELETE FROM session_goals WHERE session_id = ?1",
                params![session_id],
            )
            .map_err(|e| CoreError::Storage(format!("delete goal: {e}")))?;
            Ok(())
        })
    }

    pub fn load_goals(&self) -> CoreResult<Vec<StoredGoalRow>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT session_id, title, criteria_json, updated_at_ms FROM session_goals",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(StoredGoalRow {
                        session_id: r.get(0)?,
                        title: r.get(1)?,
                        criteria_json: r.get(2)?,
                        updated_at_ms: r.get(3)?,
                    })
                })
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
    }

    pub fn save_workflow(&self, row: &StoredWorkflowRow) -> CoreResult<()> {
        self.db.write_sync(|conn| {
            conn.execute(
                "INSERT INTO workflow_definitions (id, name, description, steps_json, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                   name = excluded.name,
                   description = excluded.description,
                   steps_json = excluded.steps_json,
                   updated_at_ms = excluded.updated_at_ms",
                params![
                    row.id,
                    row.name,
                    row.description,
                    row.steps_json,
                    row.updated_at_ms
                ],
            )
            .map_err(|e| CoreError::Storage(format!("save workflow: {e}")))?;
            Ok(())
        })
    }

    pub fn load_workflows(&self) -> CoreResult<Vec<StoredWorkflowRow>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, name, description, steps_json, updated_at_ms
                     FROM workflow_definitions ORDER BY id ASC",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(StoredWorkflowRow {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        description: r.get(2)?,
                        steps_json: r.get(3)?,
                        updated_at_ms: r.get(4)?,
                    })
                })
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
    }

    pub fn insert_audit_event(&self, row: &StoredAuditRow) -> CoreResult<()> {
        self.db.write_sync(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO audit_events
                 (id, kind, session_id, agent_id, tool_name, verdict, rationale, latency_ms, payload_json, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    row.id,
                    row.kind,
                    row.session_id,
                    row.agent_id,
                    row.tool_name,
                    row.verdict,
                    row.rationale,
                    row.latency_ms as i64,
                    row.payload_json,
                    row.created_at_ms
                ],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(())
        })
    }

    pub fn load_audit_events(
        &self,
        kind_filter: Option<&str>,
        session_filter: Option<&str>,
        limit: usize,
    ) -> CoreResult<Vec<StoredAuditRow>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, kind, session_id, agent_id, tool_name, verdict, rationale, latency_ms, payload_json, created_at_ms
                     FROM audit_events
                     WHERE (?1 IS NULL OR kind = ?1)
                       AND (?2 IS NULL OR session_id = ?2)
                     ORDER BY created_at_ms DESC
                     LIMIT ?3",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(
                    params![kind_filter, session_filter, limit.clamp(1, 500) as i64],
                    |r| {
                        Ok(StoredAuditRow {
                            id: r.get(0)?,
                            kind: r.get(1)?,
                            session_id: r.get(2)?,
                            agent_id: r.get(3)?,
                            tool_name: r.get(4)?,
                            verdict: r.get(5)?,
                            rationale: r.get(6)?,
                            latency_ms: r.get::<_, i64>(7)?.max(0) as u64,
                            payload_json: r.get(8)?,
                            created_at_ms: r.get(9)?,
                        })
                    },
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
    }

    pub async fn insert_audit_event_async(&self, row: StoredAuditRow) -> CoreResult<()> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.insert_audit_event(&row))
            .await
            .map_err(|e| CoreError::Storage(format!("spawn_blocking audit write: {e}")))?
    }

    pub async fn load_audit_events_async(
        &self,
        kind_filter: Option<String>,
        session_filter: Option<String>,
        limit: usize,
    ) -> CoreResult<Vec<StoredAuditRow>> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            store.load_audit_events(kind_filter.as_deref(), session_filter.as_deref(), limit)
        })
        .await
        .map_err(|e| CoreError::Storage(format!("spawn_blocking audit read: {e}")))?
    }
}

#[cfg(test)]
#[path = "state_store_tests.rs"]
mod tests;
