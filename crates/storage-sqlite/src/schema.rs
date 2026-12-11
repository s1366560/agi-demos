//! Single-file SQLite schema initialization (WAL, foreign keys, zero-copy
//! DSH v3 segment paths, FTS5 full-text session search, Spill, Memories, Graph,
//! and Schedules).

use rusqlite::Connection;

pub const CURRENT_SCHEMA_VERSION: i64 = 4;

pub const SCHEMA_SQL: &str = r#"
PRAGMA busy_timeout = 5000;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA trusted_schema = OFF;
PRAGMA application_id = 0x41474953;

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

-- Knowledge graph entities & relationships (traversed via petgraph)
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

-- Durable Agent-First Audit Ledger (AutoBroker routing, LlmSupervisor verdicts, distillation, workspace switches)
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

pub fn init_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    let current_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    conn.execute_batch(SCHEMA_SQL)?;
    ensure_session_header_columns(conn)?;
    conn.execute(
        "UPDATE session_headers
         SET tenant_id = 'default'
         WHERE tenant_id IS NULL OR trim(tenant_id) = ''",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_session_headers_tenant
         ON session_headers (tenant_id, pinned DESC, updated_at_ms DESC, session_id ASC)",
        [],
    )?;
    if current_version < CURRENT_SCHEMA_VERSION {
        conn.execute_batch(&format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"))?;
    }
    Ok(())
}

fn ensure_session_header_columns(conn: &Connection) -> Result<(), rusqlite::Error> {
    let mut existing = std::collections::BTreeSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(session_headers)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in rows {
            existing.insert(col?);
        }
    }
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
            "pinned",
            "ALTER TABLE session_headers ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "archived",
            "ALTER TABLE session_headers ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !existing.contains(col) {
            conn.execute(ddl, [])?;
        }
    }
    Ok(())
}
