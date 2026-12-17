-- NULL preserves legacy dynamic and single-root session behavior.
ALTER TABLE session_headers ADD COLUMN IF NOT EXISTS workspace_binding JSONB;
