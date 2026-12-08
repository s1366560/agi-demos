//! Single-file SQLite schema initialization (WAL, foreign keys, zero-copy
//! DSH v3 segment paths, FTS5 full-text session search, Spill, Memories, Graph,
//! and Schedules).

use rusqlite::Connection;

pub const SCHEMA_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA trusted_schema = OFF;

-- Session headers (mirrors cloud PG session_headers)
CREATE TABLE IF NOT EXISTS session_headers (
    session_id TEXT PRIMARY KEY NOT NULL,
    format_version INTEGER NOT NULL DEFAULT 3,
    parent_session_id TEXT,
    inherited_event_count INTEGER NOT NULL DEFAULT 0,
    agent_preset TEXT,
    title TEXT,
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
"#;

pub fn init_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(SCHEMA_SQL)
}
