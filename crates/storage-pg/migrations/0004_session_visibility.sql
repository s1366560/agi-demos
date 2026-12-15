ALTER TABLE session_headers ADD COLUMN visibility TEXT NOT NULL DEFAULT '';
-- Quarantine candidates and all descendants before releasing the migration lock.
-- The Rust migration reconciles UUIDv5 ownership against the historical journal.
WITH RECURSIVE candidates(tenant_id,project_id,session_id) AS (
  SELECT tenant_id,project_id,session_id FROM session_headers
   WHERE session_id ~ '^delegated-v1-[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[0-9a-f]{4}-[0-9a-f]{12}$'
  UNION SELECT h.tenant_id,h.project_id,h.session_id FROM session_headers h
    JOIN candidates c ON h.tenant_id=c.tenant_id AND h.project_id=c.project_id AND h.parent_session_id=c.session_id
)
UPDATE session_headers h SET visibility='pending'
FROM candidates c WHERE (h.tenant_id,h.project_id,h.session_id)=(c.tenant_id,c.project_id,c.session_id);
