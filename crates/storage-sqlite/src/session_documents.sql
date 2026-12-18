-- A SQLite file is a single local project. The autoincrement identity can
-- never be reused after deletion, including in the same millisecond.
CREATE TABLE IF NOT EXISTS session_document_instances (
    generation INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL UNIQUE REFERENCES session_headers(session_id) ON DELETE CASCADE
);
CREATE TRIGGER IF NOT EXISTS session_document_create AFTER INSERT ON session_headers
BEGIN
    INSERT INTO session_document_instances(session_id) VALUES (NEW.session_id);
END;
CREATE TRIGGER IF NOT EXISTS session_document_reassign AFTER UPDATE OF tenant_id ON session_headers
WHEN NEW.tenant_id IS NOT OLD.tenant_id
BEGIN
    DELETE FROM session_document_instances WHERE session_id=OLD.session_id;
    INSERT INTO session_document_instances(session_id) VALUES (NEW.session_id);
END;
INSERT OR IGNORE INTO session_document_instances(session_id) SELECT session_id FROM session_headers;

CREATE TABLE IF NOT EXISTS session_documents (
    generation INTEGER NOT NULL REFERENCES session_document_instances(generation) ON DELETE CASCADE,
    purpose TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision>0),
    payload TEXT NOT NULL,
    PRIMARY KEY(generation,purpose)
);
CREATE TABLE IF NOT EXISTS session_document_bindings (
    generation INTEGER NOT NULL REFERENCES session_document_instances(generation) ON DELETE CASCADE,
    plugin_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision>0),
    artifact TEXT,
    PRIMARY KEY(generation,plugin_id)
);
CREATE INDEX IF NOT EXISTS session_document_retained ON session_document_bindings(plugin_id,artifact)
    WHERE artifact IS NOT NULL;

-- Import only rows already owned by a live session. Never use the legacy
-- tables as a fallback after migration or attach orphan data to a future ID.
INSERT OR IGNORE INTO session_documents (generation, purpose, revision, payload)
SELECT i.generation,'plans',1,json_object(
    'session_id',p.session_id,'mode',p.mode,'updated_at_ms',p.updated_at_ms,
    'plan',CASE WHEN p.title IS NOT NULL AND p.content_markdown IS NOT NULL AND p.status IS NOT NULL
          THEN json_object('session_id',p.session_id,'version',max(1,p.version),'title',p.title,
               'content_markdown',p.content_markdown,'status',p.status,'updated_at_ms',p.updated_at_ms)
          ELSE NULL END)
FROM session_plans p INNER JOIN session_document_instances i USING(session_id);
INSERT OR IGNORE INTO session_documents (generation, purpose, revision, payload)
SELECT i.generation,'todos',1,t.items_json
FROM session_todos t INNER JOIN session_document_instances i USING(session_id);
PRAGMA user_version = 12;
