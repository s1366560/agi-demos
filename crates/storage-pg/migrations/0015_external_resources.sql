-- External resource provider registry, CubeSandbox template catalog,
-- authoritative tenant-to-sandbox attribution ledger (including encrypted envd token),
-- and idempotent lifecycle webhook receipt store.

CREATE TABLE IF NOT EXISTS external_resource_providers (
    provider_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    endpoint_url TEXT NOT NULL,
    domain TEXT,
    config_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    capabilities_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    secret_record_key TEXT,
    operator_cr_ref TEXT,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    health_status TEXT NOT NULL DEFAULT 'unknown',
    limitations_note TEXT NOT NULL DEFAULT '',
    last_health_check_ms BIGINT,
    updated_at_ms BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS external_sandbox_templates (
    provider_id TEXT NOT NULL REFERENCES external_resource_providers(provider_id) ON DELETE CASCADE,
    template_id TEXT NOT NULL,
    alias TEXT,
    status TEXT NOT NULL DEFAULT 'ready',
    vcpu_millis BIGINT,
    memory_mb BIGINT,
    disk_mb BIGINT,
    allowed_tenants_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    synced_at_ms BIGINT NOT NULL,
    PRIMARY KEY (provider_id, template_id)
);

CREATE TABLE IF NOT EXISTS external_sandbox_instances (
    provider_id TEXT NOT NULL REFERENCES external_resource_providers(provider_id) ON DELETE CASCADE,
    external_sandbox_id TEXT NOT NULL,
    tenant_id TEXT REFERENCES tenants(id) ON DELETE SET NULL,
    user_id TEXT,
    session_id TEXT,
    template_id TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'running',
    attribution_status TEXT NOT NULL DEFAULT 'attributed',
    vcpu_millis BIGINT,
    memory_mb BIGINT,
    encrypted_envd_token TEXT,
    created_at_ms BIGINT NOT NULL,
    last_seen_at_ms BIGINT NOT NULL,
    expires_at_ms BIGINT,
    PRIMARY KEY (provider_id, external_sandbox_id)
);

CREATE INDEX IF NOT EXISTS idx_external_sandbox_instances_tenant
    ON external_sandbox_instances (tenant_id, state)
    WHERE tenant_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS external_webhook_receipts (
    receipt_id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL REFERENCES external_resource_providers(provider_id) ON DELETE CASCADE,
    delivery_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    external_resource_id TEXT NOT NULL,
    tenant_id TEXT,
    payload_redacted_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    processed_status TEXT NOT NULL DEFAULT 'processed',
    received_at_ms BIGINT NOT NULL,
    UNIQUE (provider_id, delivery_id)
);

CREATE INDEX IF NOT EXISTS idx_external_webhook_receipts_time
    ON external_webhook_receipts (received_at_ms DESC);
