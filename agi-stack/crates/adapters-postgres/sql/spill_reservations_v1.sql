-- Explicitly provisioned for the external object transport; not an application migration.
-- One budget and immutable storage namespace per tenant/project/account.
CREATE TABLE public.agistack_spill_reservation_scopes_v1 (
    tenant_id TEXT NOT NULL CHECK (tenant_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    project_id TEXT NOT NULL CHECK (project_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    account_id TEXT NOT NULL CHECK (account_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    storage_namespace TEXT NOT NULL CHECK (storage_namespace ~ '^[A-Za-z0-9_-]{1,128}$'),
    max_bytes BIGINT NOT NULL CHECK (max_bytes BETWEEN 1 AND 33554432),
    PRIMARY KEY (tenant_id, project_id, account_id)
);

CREATE TABLE public.agistack_spill_reservations_v1 (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    session_id TEXT NOT NULL CHECK (session_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    spill_id TEXT NOT NULL CHECK (spill_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    content_bytes BIGINT NOT NULL CHECK (content_bytes BETWEEN 0 AND 8388608),
    content_sha256 BYTEA NOT NULL CHECK (octet_length(content_sha256) = 32),
    confirmed BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (tenant_id, project_id, account_id, session_id, spill_id),
    FOREIGN KEY (tenant_id, project_id, account_id)
        REFERENCES public.agistack_spill_reservation_scopes_v1 (tenant_id, project_id, account_id)
);
