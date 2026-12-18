//! Single-file SQLite schema validation (`PRAGMA application_id`) and
//! transactional incremental `PRAGMA user_version` migrations up to v12.

use std::collections::BTreeSet;

use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{Connection, Transaction, TransactionBehavior};

pub(crate) use crate::schema_preflight::{preflight_file, validate_existing_db};

/// ASCII `"AGIS"` SQLite application identifier written to header bytes `68..72`.
pub const AGISTACK_APPLICATION_ID: u32 = 0x4147_4953;

/// Latest SQLite schema version supported by this binary.
pub const CURRENT_SCHEMA_VERSION: i64 = 12;

const CONNECTION_PRAGMAS_SQL: &str = r#"
PRAGMA busy_timeout = 5000;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA trusted_schema = OFF;
"#;

pub const BASE_SCHEMA_V3_SQL: &str = r#"
-- Session headers (mirrors cloud PG session_headers)
CREATE TABLE IF NOT EXISTS session_headers (
    session_id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL DEFAULT 'default',
    format_version INTEGER NOT NULL DEFAULT 3,
    parent_session_id TEXT,
    inherited_event_count INTEGER NOT NULL DEFAULT 0,
    agent_preset TEXT,
    title TEXT,
    workspace_root TEXT,
    pinned INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

-- DSH v3 zero-copy segment storage for O(1) session forking
CREATE TABLE IF NOT EXISTS session_segments (
    segment_id TEXT PRIMARY KEY NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS session_segment_paths (
    session_id TEXT NOT NULL,
    segment_order INTEGER NOT NULL,
    segment_id TEXT NOT NULL REFERENCES session_segments(segment_id),
    event_limit INTEGER,
    PRIMARY KEY (session_id, segment_order)
);

CREATE TABLE IF NOT EXISTS segment_events (
    segment_id TEXT NOT NULL REFERENCES session_segments(segment_id),
    offset_in_segment INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    timestamp_ms INTEGER NOT NULL,
    envelope_json TEXT NOT NULL,
    search_text TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (segment_id, offset_in_segment)
);

CREATE INDEX IF NOT EXISTS idx_segment_events_seq
    ON segment_events (segment_id, seq);

-- FTS5 index for sub-millisecond session search
CREATE VIRTUAL TABLE IF NOT EXISTS session_events_fts USING fts5(
    session_id UNINDEXED,
    seq UNINDEXED,
    search_text
);

-- Content-addressed spill blobs
CREATE TABLE IF NOT EXISTS spill_blobs (
    session_id TEXT NOT NULL,
    spill_id TEXT NOT NULL,
    content TEXT NOT NULL,
    byte_len INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (session_id, spill_id)
);

-- Semantic memories + vector embeddings
CREATE TABLE IF NOT EXISTS memories (
    id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memories_project
    ON memories (project_id, updated_at_ms DESC);

CREATE TABLE IF NOT EXISTS memory_vectors (
    project_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    vector_json TEXT NOT NULL,
    PRIMARY KEY (project_id, item_id)
);

-- Knowledge graph entities & relationships (SQL-backed)
CREATE TABLE IF NOT EXISTS graph_entities (
    project_id TEXT NOT NULL,
    uuid TEXT NOT NULL,
    name TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    summary TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    PRIMARY KEY (project_id, uuid)
);

CREATE TABLE IF NOT EXISTS graph_relationships (
    project_id TEXT NOT NULL,
    uuid TEXT NOT NULL,
    source_uuid TEXT NOT NULL,
    target_uuid TEXT NOT NULL,
    relation_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    PRIMARY KEY (project_id, uuid)
);

CREATE INDEX IF NOT EXISTS idx_graph_rel_source
    ON graph_relationships (project_id, source_uuid);

-- Scheduled reminders / recurring triggers
CREATE TABLE IF NOT EXISTS schedules (
    id TEXT PRIMARY KEY NOT NULL,
    scope_id TEXT NOT NULL,
    title TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    next_fire_at_ms INTEGER,
    active INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_schedules_scope
    ON schedules (scope_id, active, next_fire_at_ms);

-- Local content-addressed attachments (zero S3/MinIO dependency)
CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL,
    filename TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    blob_path TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_attachments_session
    ON attachments (session_id, created_at_ms DESC);

-- Durable runtime settings (zero restart loss)
CREATE TABLE IF NOT EXISTS runtime_settings (
    namespace TEXT PRIMARY KEY NOT NULL,
    value_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

-- Durable per-session execution mode & Plan Mode document
CREATE TABLE IF NOT EXISTS session_plans (
    session_id TEXT PRIMARY KEY NOT NULL,
    mode TEXT NOT NULL DEFAULT 'execute',
    version INTEGER NOT NULL DEFAULT 0,
    title TEXT,
    content_markdown TEXT,
    status TEXT,
    updated_at_ms INTEGER NOT NULL
);

-- Durable per-session live Todo checklist
CREATE TABLE IF NOT EXISTS session_todos (
    session_id TEXT PRIMARY KEY NOT NULL,
    items_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

-- Durable per-session Deliverables
CREATE TABLE IF NOT EXISTS session_deliverables (
    id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL,
    title TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    path TEXT,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_deliverables_session
    ON session_deliverables (session_id, created_at_ms ASC);

-- Durable per-session Active Goal
CREATE TABLE IF NOT EXISTS session_goals (
    session_id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    criteria_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

-- Durable declarative Workflows & execution history
CREATE TABLE IF NOT EXISTS workflow_definitions (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    steps_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS workflow_runs (
    run_id TEXT PRIMARY KEY NOT NULL,
    workflow_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    status TEXT NOT NULL,
    steps_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_workflow_runs_created
    ON workflow_runs (created_at_ms DESC);

-- Durable Agent-First Audit Ledger
CREATE TABLE IF NOT EXISTS audit_events (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    session_id TEXT,
    agent_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    verdict TEXT NOT NULL,
    rationale TEXT NOT NULL,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    payload_json TEXT NOT NULL DEFAULT '{}',
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_events_created
    ON audit_events (created_at_ms DESC);
"#;

const MIGRATION_V5_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS projection_checkpoints (
    session_id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL DEFAULT 1,
    next_seq INTEGER NOT NULL DEFAULT 0,
    checkpoint_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_session_headers_tenant
    ON session_headers (tenant_id, pinned DESC, updated_at_ms DESC, session_id ASC);

CREATE INDEX IF NOT EXISTS idx_attachments_sha256
    ON attachments (sha256);

CREATE INDEX IF NOT EXISTS idx_graph_entities_project_type
    ON graph_entities (project_id, entity_type, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_graph_rel_target
    ON graph_relationships (project_id, target_uuid);

CREATE INDEX IF NOT EXISTS idx_memory_vectors_project_dim
    ON memory_vectors (project_id, dimensions, updated_at_ms DESC, item_id ASC);

DELETE FROM runtime_settings
    WHERE namespace >= 'kv:' AND namespace < 'kv;' AND value_json = 'null';

UPDATE session_headers
    SET tenant_id = 'default'
    WHERE tenant_id IS NULL OR trim(tenant_id) = '';

PRAGMA user_version = 5;
"#;

/// Validate database compatibility, apply connection PRAGMAs, and run atomic
/// transactional incremental migrations up to [`CURRENT_SCHEMA_VERSION`].
pub fn init_schema(conn: &mut Connection) -> CoreResult<()> {
    let inspected = validate_existing_db(conn)?;

    // Connection-level PRAGMAs must execute outside explicit transactions.
    conn.execute_batch(CONNECTION_PRAGMAS_SQL)
        .map_err(|e| CoreError::Storage(format!("apply sqlite pragmas: {e}")))?;

    let mut version = inspected.user_version;

    if version < 3 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::Storage(format!("begin sqlite v3 migration: {e}")))?;
        if migration_advanced(&tx, version)? {
            drop(tx);
            return init_schema(conn);
        }
        tx.execute_batch(&format!(
            "PRAGMA application_id = 0x{AGISTACK_APPLICATION_ID:08X};"
        ))
        .map_err(|e| CoreError::Storage(format!("set sqlite application_id: {e}")))?;
        tx.execute_batch(BASE_SCHEMA_V3_SQL)
            .map_err(|e| CoreError::Storage(format!("apply base sqlite v3 schema: {e}")))?;
        ensure_session_header_columns(&tx, &["workspace_root", "pinned", "archived"])?;
        tx.execute_batch("PRAGMA user_version = 3;")
            .map_err(|e| CoreError::Storage(format!("bump sqlite user_version to 3: {e}")))?;
        tx.commit()
            .map_err(|e| CoreError::Storage(format!("commit sqlite v3 migration: {e}")))?;
        version = 3;
    }

    if version < 4 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::Storage(format!("begin sqlite v4 migration: {e}")))?;
        if migration_advanced(&tx, version)? {
            drop(tx);
            return init_schema(conn);
        }
        tx.execute_batch(&format!(
            "PRAGMA application_id = 0x{AGISTACK_APPLICATION_ID:08X};"
        ))
        .map_err(|e| CoreError::Storage(format!("set sqlite application_id: {e}")))?;
        tx.execute_batch(BASE_SCHEMA_V3_SQL).map_err(|e| {
            CoreError::Storage(format!("ensure base schema during v4 migration: {e}"))
        })?;
        ensure_session_header_columns(&tx, &["tenant_id", "workspace_root", "pinned", "archived"])?;
        tx.execute(
            "UPDATE session_headers
             SET tenant_id = 'default'
             WHERE tenant_id IS NULL OR trim(tenant_id) = ''",
            [],
        )
        .map_err(|e| CoreError::Storage(format!("normalize v4 tenant_id: {e}")))?;
        tx.execute(
            "CREATE INDEX IF NOT EXISTS idx_session_headers_tenant
             ON session_headers (tenant_id, pinned DESC, updated_at_ms DESC, session_id ASC)",
            [],
        )
        .map_err(|e| CoreError::Storage(format!("create v4 tenant index: {e}")))?;
        tx.execute_batch("PRAGMA user_version = 4;")
            .map_err(|e| CoreError::Storage(format!("bump sqlite user_version to 4: {e}")))?;
        tx.commit()
            .map_err(|e| CoreError::Storage(format!("commit sqlite v4 migration: {e}")))?;
        version = 4;
    }

    if version < 5 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::Storage(format!("begin sqlite v5 migration: {e}")))?;
        if migration_advanced(&tx, version)? {
            drop(tx);
            return init_schema(conn);
        }
        tx.execute_batch(&format!(
            "PRAGMA application_id = 0x{AGISTACK_APPLICATION_ID:08X};"
        ))
        .map_err(|e| CoreError::Storage(format!("set sqlite application_id: {e}")))?;
        tx.execute_batch(BASE_SCHEMA_V3_SQL).map_err(|e| {
            CoreError::Storage(format!("ensure base schema during v5 migration: {e}"))
        })?;
        ensure_session_header_columns(&tx, &["tenant_id", "workspace_root", "pinned", "archived"])?;
        ensure_memory_vector_v5_columns(&tx)?;
        tx.execute_batch(MIGRATION_V5_SQL)
            .map_err(|e| CoreError::Storage(format!("apply sqlite v5 migration: {e}")))?;
        tx.commit()
            .map_err(|e| CoreError::Storage(format!("commit sqlite v5 migration: {e}")))?;
    } else {
        if inspected.app_id == 0 {
            conn.execute_batch(&format!(
                "PRAGMA application_id = 0x{AGISTACK_APPLICATION_ID:08X};"
            ))
            .map_err(|e| CoreError::Storage(format!("set sqlite application_id: {e}")))?;
        }
        let has_blank_tenant: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session_headers WHERE tenant_id IS NULL OR trim(tenant_id) = '')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| CoreError::Storage(format!("check blank tenant_id: {e}")))?;
        if has_blank_tenant {
            conn.execute(
                "UPDATE session_headers
                 SET tenant_id = 'default'
                 WHERE tenant_id IS NULL OR trim(tenant_id) = ''",
                [],
            )
            .map_err(|e| CoreError::Storage(format!("normalize blank tenant_id: {e}")))?;
        }
    }

    if version < 6 {
        crate::journal::migrate(conn)?;
    }
    if version < 7 {
        crate::session_visibility::migrate(conn)
            .map_err(|e| CoreError::Storage(format!("migrate session visibility: {e}")))?;
    }

    if version < 8 {
        // Import a legacy namespace once. Existing scoped values win, and an
        // explicit deletion after upgrade cannot resurrect the old mounts.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::Storage(format!("begin sqlite v8 migration: {e}")))?;
        if !migration_advanced(&tx, 7)? {
            tx.execute_batch(
                "INSERT OR IGNORE INTO runtime_settings (namespace, value_json, updated_at_ms)
                 SELECT 'kv:default:agistack.dev-workspace:workspaces', value_json, updated_at_ms
                 FROM runtime_settings WHERE namespace = 'workspaces' AND value_json <> 'null';
                 PRAGMA user_version = 8;",
            )
            .map_err(|e| CoreError::Storage(format!("migrate workspace settings: {e}")))?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("commit sqlite v8 migration: {e}")))?;
        }
    }

    if version < 9 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::Storage(format!("begin sqlite v9 migration: {e}")))?;
        if !migration_advanced(&tx, 8)? {
            tx.execute_batch(include_str!("journal_v9.sql"))
                .map_err(|e| CoreError::Storage(format!("repair peer approval due times: {e}")))?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("commit sqlite v9 migration: {e}")))?;
        }
    }

    if version < 10 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::Storage(format!("begin sqlite v10 migration: {e}")))?;
        if !migration_advanced(&tx, 9)? {
            ensure_session_header_columns(&tx, &["workspace_binding"])?;
            tx.pragma_update(None, "user_version", 10)
                .map_err(|e| CoreError::Storage(format!("set sqlite schema version: {e}")))?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("commit sqlite v10 migration: {e}")))?;
        }
    }

    if version < 11 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::Storage(format!("begin sqlite v11 migration: {e}")))?;
        if !migration_advanced(&tx, 10)? {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS workflow_decision_receipts (
                    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id) ON DELETE CASCADE,
                    approval_call_id TEXT NOT NULL,
                    status TEXT NOT NULL,
                    steps_json TEXT NOT NULL,
                    PRIMARY KEY(run_id, approval_call_id)
                );
                PRAGMA user_version = 11;",
            )
            .map_err(|e| CoreError::Storage(format!("add workflow decision receipts: {e}")))?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("commit sqlite v11 migration: {e}")))?;
        }
    }
    if version < 12 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CoreError::Storage(format!("begin sqlite v12 migration: {e}")))?;
        if !migration_advanced(&tx, 11)? {
            tx.execute_batch(include_str!("session_documents.sql"))
                .map_err(|e| CoreError::Storage(format!("migrate session documents: {e}")))?;
            tx.commit()
                .map_err(|e| CoreError::Storage(format!("commit sqlite v12 migration: {e}")))?;
        }
    }
    Ok(())
}

// Another process may have finished migrating while this connection waited
// for the WAL writer. Never let a stale preflight reset the schema version.
fn migration_advanced(tx: &Transaction<'_>, expected: i64) -> CoreResult<bool> {
    tx.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .map(|version| version > expected)
        .map_err(|e| CoreError::Storage(format!("check migration version: {e}")))
}

fn table_columns(tx: &Transaction<'_>, table: &str) -> CoreResult<BTreeSet<String>> {
    let mut existing = BTreeSet::new();
    let mut stmt = tx
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| CoreError::Storage(format!("inspect {table} columns: {e}")))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| CoreError::Storage(format!("inspect {table} columns: {e}")))?;
    for col in rows {
        existing
            .insert(col.map_err(|e| CoreError::Storage(format!("inspect {table} columns: {e}")))?);
    }
    Ok(existing)
}

fn ensure_session_header_columns(tx: &Transaction<'_>, needed: &[&str]) -> CoreResult<()> {
    let existing = table_columns(tx, "session_headers")?;
    for (col, ddl) in [
        (
            "tenant_id",
            "ALTER TABLE session_headers ADD COLUMN tenant_id TEXT NOT NULL DEFAULT 'default'",
        ),
        (
            "workspace_root",
            "ALTER TABLE session_headers ADD COLUMN workspace_root TEXT",
        ),
        (
            "workspace_binding",
            "ALTER TABLE session_headers ADD COLUMN workspace_binding TEXT",
        ),
        (
            "pinned",
            "ALTER TABLE session_headers ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "archived",
            "ALTER TABLE session_headers ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if needed.contains(&col) && !existing.contains(col) {
            tx.execute(ddl, [])
                .map_err(|e| CoreError::Storage(format!("add session_headers.{col}: {e}")))?;
        }
    }
    Ok(())
}

fn ensure_memory_vector_v5_columns(tx: &Transaction<'_>) -> CoreResult<()> {
    let existing = table_columns(tx, "memory_vectors")?;
    for (col, ddl) in [
        (
            "dimensions",
            "ALTER TABLE memory_vectors ADD COLUMN dimensions INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "updated_at_ms",
            "ALTER TABLE memory_vectors ADD COLUMN updated_at_ms INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "vector_blob",
            "ALTER TABLE memory_vectors ADD COLUMN vector_blob BLOB",
        ),
    ] {
        if !existing.contains(col) {
            tx.execute(ddl, [])
                .map_err(|e| CoreError::Storage(format!("add memory_vectors.{col}: {e}")))?;
        }
    }
    Ok(())
}
