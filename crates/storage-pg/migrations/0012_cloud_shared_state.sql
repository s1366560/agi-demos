-- Multi-replica Cloud shared state tables:
-- 1. Cross-replica atomic single-use WebSocket/SSE auth tickets
-- 2. Attachment metadata (content-addressed blobs stored in S3)
-- 3. Tenant+plugin isolated ScopedStoragePort KV store
-- 4. Runtime audit events & deliverables
-- 5. Optional pgvector extension enablement when available on the PostgreSQL server

CREATE TABLE IF NOT EXISTS ws_tickets (
    ticket_hash TEXT PRIMARY KEY,
    principal_json JSONB NOT NULL,
    expires_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_ws_tickets_expires
    ON ws_tickets (expires_at_ms);

CREATE TABLE IF NOT EXISTS consumed_ws_tickets (
    ticket_hash TEXT PRIMARY KEY,
    consumed_at_ms BIGINT NOT NULL,
    expires_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_consumed_ws_tickets_expires
    ON consumed_ws_tickets (expires_at_ms);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    filename TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    byte_size BIGINT NOT NULL,
    sha256 TEXT NOT NULL,
    object_key TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_attachments_session
    ON attachments (project_id, session_id, created_at_ms DESC, id ASC);

CREATE TABLE IF NOT EXISTS plugin_scoped_kv (
    tenant_id TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value_json JSONB NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, plugin_id, key)
);

CREATE INDEX IF NOT EXISTS idx_plugin_scoped_kv_plugin
    ON plugin_scoped_kv (plugin_id);

CREATE TABLE IF NOT EXISTS runtime_audit_events (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    session_id TEXT,
    agent_id TEXT,
    tool_name TEXT,
    verdict TEXT NOT NULL,
    rationale TEXT NOT NULL,
    latency_ms BIGINT NOT NULL,
    payload_json JSONB NOT NULL,
    created_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_runtime_audit_events_recent
    ON runtime_audit_events (project_id, created_at_ms DESC, id ASC);

CREATE TABLE IF NOT EXISTS runtime_deliverables (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    title TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    path TEXT,
    created_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_runtime_deliverables_session
    ON runtime_deliverables (project_id, session_id, created_at_ms DESC);

-- Enable pgvector extension and HNSW cosine ANN index opportunistically when available.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'vector') THEN
        CREATE EXTENSION IF NOT EXISTS vector;
        IF to_regclass('memory_vectors') IS NOT NULL THEN
            EXECUTE 'ALTER TABLE memory_vectors ADD COLUMN IF NOT EXISTS embedding_vec vector(1536)';
            EXECUTE 'CREATE INDEX IF NOT EXISTS idx_memory_vectors_embedding_hnsw ON memory_vectors USING hnsw (embedding_vec vector_cosine_ops)';
        END IF;
    END IF;
EXCEPTION
    WHEN insufficient_privilege OR undefined_file OR undefined_object THEN
        NULL;
END $$;
