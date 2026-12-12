-- AGI Stack PostgreSQL Migration 0002
-- Idempotent tenant isolation, projection checkpoints, and standalone vector index.
-- Never modifies 0001_initial_schema.sql; safe to run on both fresh and pre-existing databases.

-- 1. Defensive session_headers metadata & lease columns + composite lookup/ordering indexes.
ALTER TABLE session_headers ADD COLUMN IF NOT EXISTS workspace_root TEXT;
ALTER TABLE session_headers ADD COLUMN IF NOT EXISTS pinned BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE session_headers ADD COLUMN IF NOT EXISTS archived BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE session_headers ADD COLUMN IF NOT EXISTS lease_owner TEXT;
ALTER TABLE session_headers ADD COLUMN IF NOT EXISTS lease_epoch BIGINT NOT NULL DEFAULT 0;
ALTER TABLE session_headers ADD COLUMN IF NOT EXISTS lease_expires_at_ms BIGINT;

CREATE INDEX IF NOT EXISTS idx_session_headers_tenant_order
    ON session_headers (tenant_id, project_id, pinned DESC, updated_at_ms DESC, session_id ASC);

CREATE INDEX IF NOT EXISTS idx_session_headers_project_session
    ON session_headers (project_id, session_id);

-- 2. Normalize blank/padded tenant_id rows symmetrically and safely upgrade memories PK
--    from (id) to (tenant_id, id) respecting search_path, preserving all existing rows,
--    and remaining 100% idempotent on repeated execution.
UPDATE memories
SET tenant_id = CASE WHEN btrim(tenant_id) = '' THEN 'default' ELSE btrim(tenant_id) END
WHERE tenant_id <> CASE WHEN btrim(tenant_id) = '' THEN 'default' ELSE btrim(tenant_id) END;

DO $$
DECLARE
    memories_rel REGCLASS;
    pk_name TEXT;
    pk_cols TEXT[];
BEGIN
    memories_rel := to_regclass('memories');
    IF memories_rel IS NULL THEN
        RAISE EXCEPTION 'memories table not found in search_path';
    END IF;

    SELECT c.conname,
           ARRAY(
               SELECT a.attname::text
               FROM unnest(c.conkey) WITH ORDINALITY AS k(attnum, ord)
               JOIN pg_attribute a
                 ON a.attrelid = c.conrelid AND a.attnum = k.attnum
               ORDER BY k.ord
           )
    INTO pk_name, pk_cols
    FROM pg_constraint c
    WHERE c.conrelid = memories_rel
      AND c.contype = 'p';

    IF pk_cols IS DISTINCT FROM ARRAY['tenant_id', 'id']::text[] THEN
        IF pk_name IS NOT NULL THEN
            EXECUTE format(
                'ALTER TABLE %s DROP CONSTRAINT %I',
                memories_rel,
                pk_name
            );
        END IF;
        EXECUTE format(
            'ALTER TABLE %s ADD CONSTRAINT memories_pkey PRIMARY KEY (tenant_id, id)',
            memories_rel
        );
    END IF;
END $$;

-- 3. Durable incremental projection checkpoints for O(tail) session resume.
CREATE TABLE IF NOT EXISTS projection_checkpoints (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    schema_version INTEGER NOT NULL DEFAULT 1,
    next_seq BIGINT NOT NULL DEFAULT 0,
    checkpoint_json JSONB NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, session_id)
);

CREATE INDEX IF NOT EXISTS idx_projection_checkpoints_project_session
    ON projection_checkpoints (project_id, session_id);

-- 4. Standalone multi-tenant vector index table + idempotent backfill from memories.embedding.
CREATE TABLE IF NOT EXISTS memory_vectors (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    dimensions INTEGER NOT NULL DEFAULT 0,
    embedding REAL[] NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, item_id)
);

CREATE INDEX IF NOT EXISTS idx_memory_vectors_scope_dim
    ON memory_vectors (tenant_id, project_id, dimensions, updated_at_ms DESC, item_id ASC);

INSERT INTO memory_vectors (tenant_id, project_id, item_id, dimensions, embedding, updated_at_ms)
SELECT
    CASE WHEN btrim(tenant_id) = '' THEN 'default' ELSE btrim(tenant_id) END,
    project_id,
    id,
    COALESCE(array_length(embedding, 1), 0),
    embedding,
    updated_at_ms
FROM memories
WHERE embedding IS NOT NULL
  AND COALESCE(array_length(embedding, 1), 0) > 0
ON CONFLICT (tenant_id, project_id, item_id) DO NOTHING;
