-- Multi-replica Cloud state schema extensions:
-- 1. Extend api_keys with role, token_kind, and device_id for full TenantUserStore parity
-- 2. Shared AES-256-GCM encrypted plugin secrets store (plugin_encrypted_secrets)
-- 3. Multi-replica browser client ES module asset tickets (client_asset_tickets)
-- 4. Multi-replica UI panel/session leases (client_ui_leases)
-- 5. Target-endpoint index on graph_edges for fast cascading entity deletes

ALTER TABLE api_keys
    ADD COLUMN IF NOT EXISTS role TEXT NOT NULL DEFAULT 'member',
    ADD COLUMN IF NOT EXISTS token_kind TEXT NOT NULL DEFAULT 'api_key',
    ADD COLUMN IF NOT EXISTS device_id TEXT;

CREATE INDEX IF NOT EXISTS idx_api_keys_device_active
    ON api_keys (tenant_id, user_id, device_id, token_kind)
    WHERE revoked_at_ms IS NULL;

CREATE INDEX IF NOT EXISTS idx_api_keys_kind_active
    ON api_keys (token_kind)
    WHERE revoked_at_ms IS NULL;

CREATE TABLE IF NOT EXISTS plugin_encrypted_secrets (
    record_key TEXT PRIMARY KEY,
    encrypted_value TEXT NOT NULL,
    updated_at_ms BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS client_asset_tickets (
    ticket_hash TEXT PRIMARY KEY,
    session_json JSONB NOT NULL,
    user_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    lease_id TEXT,
    revisions_json JSONB NOT NULL,
    valid_until_secs BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_client_asset_tickets_valid_until
    ON client_asset_tickets (valid_until_secs);

CREATE INDEX IF NOT EXISTS idx_client_asset_tickets_lease
    ON client_asset_tickets (lease_id);

CREATE INDEX IF NOT EXISTS idx_client_asset_tickets_user_session
    ON client_asset_tickets (user_id, session_id);

CREATE TABLE IF NOT EXISTS client_ui_leases (
    lease_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    owner_tenant TEXT NOT NULL,
    owner_user TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    payload_json JSONB NOT NULL,
    expires_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, lease_id)
);

CREATE INDEX IF NOT EXISTS idx_client_ui_leases_project_expires
    ON client_ui_leases (project_id, expires_at_ms);

CREATE INDEX IF NOT EXISTS idx_client_ui_leases_owner
    ON client_ui_leases (owner_tenant, owner_user);

CREATE INDEX IF NOT EXISTS idx_graph_edges_target
    ON graph_edges (tenant_id, project_id, target_uuid);

CREATE TABLE IF NOT EXISTS host_notification_preferences (
    profile TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    enabled BOOLEAN NOT NULL,
    revision BIGINT NOT NULL CHECK (revision BETWEEN 1 AND 4294967295),
    PRIMARY KEY (profile, tenant_id, user_id, plugin_id)
);
