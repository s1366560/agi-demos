-- SaaS Admin Portal governance, authoritative quota ledger, session revocation,
-- platform role bindings, cluster bindings, and durable platform audit trail.

ALTER TABLE tenants
    ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'active',
    ADD COLUMN IF NOT EXISTS suspended_at_ms BIGINT;

ALTER TABLE attachments
    ADD COLUMN IF NOT EXISTS tenant_id TEXT;

UPDATE attachments a
SET tenant_id = u.tenant_id
FROM (
    SELECT project_id, session_id, MIN(tenant_id) AS tenant_id
    FROM session_headers
    GROUP BY project_id, session_id
    HAVING COUNT(DISTINCT tenant_id) = 1
) u
WHERE a.tenant_id IS NULL
  AND a.project_id = u.project_id
  AND a.session_id = u.session_id;

CREATE INDEX IF NOT EXISTS idx_attachments_tenant
    ON attachments (tenant_id, created_at_ms)
    WHERE tenant_id IS NOT NULL;

ALTER TABLE runtime_audit_events
    ADD COLUMN IF NOT EXISTS tenant_id TEXT;

UPDATE runtime_audit_events r
SET tenant_id = u.tenant_id
FROM (
    SELECT project_id, session_id, MIN(tenant_id) AS tenant_id
    FROM session_headers
    GROUP BY project_id, session_id
    HAVING COUNT(DISTINCT tenant_id) = 1
) u
WHERE r.tenant_id IS NULL
  AND r.project_id = u.project_id
  AND r.session_id IS NOT NULL
  AND r.session_id = u.session_id;

CREATE INDEX IF NOT EXISTS idx_runtime_audit_events_tenant
    ON runtime_audit_events (tenant_id, created_at_ms)
    WHERE tenant_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_user_sessions_user_active
    ON user_sessions (user_id, tenant_id, expires_at_ms)
    WHERE revoked_at_ms IS NULL;

CREATE TABLE IF NOT EXISTS platform_role_bindings (
    user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    scope_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    granted_by TEXT NOT NULL,
    granted_at_ms BIGINT NOT NULL,
    revoked_at_ms BIGINT
);

CREATE TABLE IF NOT EXISTS tenant_cluster_bindings (
    tenant_id TEXT PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
    cluster_namespace TEXT NOT NULL,
    cluster_name TEXT NOT NULL,
    isolation_mode TEXT NOT NULL DEFAULT 'shared',
    status TEXT NOT NULL DEFAULT 'active',
    bound_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tenant_cluster_bindings_cluster
    ON tenant_cluster_bindings (cluster_namespace, cluster_name);

CREATE TABLE IF NOT EXISTS tenant_quota_policies (
    tenant_id TEXT PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
    revision BIGINT NOT NULL DEFAULT 1,
    enforcement_mode TEXT NOT NULL DEFAULT 'enforce',
    limits_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    updated_by TEXT NOT NULL,
    updated_at_ms BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS quota_reservations (
    reservation_id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    dimension TEXT NOT NULL,
    amount BIGINT NOT NULL CHECK (amount >= 0),
    resource_ref TEXT NOT NULL,
    idempotency_key TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL DEFAULT 'active',
    lease_expires_at_ms BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_quota_reservations_tenant_dim_active
    ON quota_reservations (tenant_id, dimension, lease_expires_at_ms)
    WHERE state = 'active';

CREATE TABLE IF NOT EXISTS usage_ledger_events (
    event_id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id TEXT,
    session_id TEXT,
    dimension TEXT NOT NULL,
    delta BIGINT NOT NULL,
    unit TEXT NOT NULL,
    provider_id TEXT,
    model_id TEXT,
    resource_ref TEXT NOT NULL,
    idempotency_key TEXT NOT NULL UNIQUE,
    recorded_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_usage_ledger_tenant_dim_time
    ON usage_ledger_events (tenant_id, dimension, recorded_at_ms DESC);

CREATE TABLE IF NOT EXISTS usage_rollups_hourly (
    tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    dimension TEXT NOT NULL,
    bucket_start_ms BIGINT NOT NULL,
    total_delta BIGINT NOT NULL DEFAULT 0,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, dimension, bucket_start_ms)
);

CREATE TABLE IF NOT EXISTS platform_audit_events (
    event_id TEXT PRIMARY KEY,
    occurred_at_ms BIGINT NOT NULL,
    trace_id TEXT NOT NULL,
    actor_user_id TEXT NOT NULL,
    actor_role TEXT NOT NULL,
    actor_tenant_id TEXT NOT NULL,
    target_tenant_id TEXT,
    action TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    access_kind TEXT NOT NULL DEFAULT 'write',
    outcome TEXT NOT NULL,
    reason TEXT,
    summary_json JSONB NOT NULL DEFAULT '{}'::jsonb
);

CREATE INDEX IF NOT EXISTS idx_platform_audit_time
    ON platform_audit_events (occurred_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_platform_audit_target_tenant
    ON platform_audit_events (target_tenant_id, occurred_at_ms DESC)
    WHERE target_tenant_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_platform_audit_actor
    ON platform_audit_events (actor_user_id, occurred_at_ms DESC);
