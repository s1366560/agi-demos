-- Keep a monotonically increasing fence even after the last reference is
-- released. A stale CAS in another document cannot re-pin an earlier release.
CREATE TABLE session_document_bindings (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    revision BIGINT NOT NULL CHECK (revision > 0),
    artifact TEXT,
    PRIMARY KEY (tenant_id,project_id,session_id,plugin_id),
    FOREIGN KEY (tenant_id,project_id,session_id)
        REFERENCES session_headers (tenant_id,project_id,session_id) ON DELETE CASCADE
);
CREATE INDEX session_document_retained ON session_document_bindings(project_id,plugin_id,artifact)
    WHERE artifact IS NOT NULL;
