-- An upsert leaves the identity alone. Delete/recreate always allocates a new
-- generation, including when two instances share a millisecond timestamp.
ALTER TABLE session_headers ADD COLUMN document_generation BIGINT GENERATED ALWAYS AS IDENTITY;

-- Each purpose has its own revision. A session cannot leave orphaned data
-- behind for a future session reusing the same identifier.
CREATE TABLE session_documents (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    purpose TEXT NOT NULL,
    revision BIGINT NOT NULL,
    payload JSONB,
    -- An unresolved legacy restriction contains no business data. A missing
    -- record and a blocked record must never have the same read semantics.
    CHECK ((revision = 0 AND payload IS NULL) OR (revision > 0 AND payload IS NOT NULL)),
    PRIMARY KEY (tenant_id, project_id, session_id, purpose),
    FOREIGN KEY (tenant_id, project_id, session_id)
        REFERENCES session_headers (tenant_id, project_id, session_id) ON DELETE CASCADE
);
