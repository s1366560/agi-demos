-- Durable write-ahead inbox table backing PgDurableInboxStore for Cloud PG+S3 mode.
CREATE TABLE IF NOT EXISTS durable_inbox_wal (
    project_id TEXT NOT NULL,
    entry_key TEXT NOT NULL,
    session_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    payload_json JSONB NOT NULL,
    created_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, entry_key)
);

CREATE INDEX IF NOT EXISTS idx_durable_inbox_wal_session
    ON durable_inbox_wal (project_id, session_id, entry_key);
