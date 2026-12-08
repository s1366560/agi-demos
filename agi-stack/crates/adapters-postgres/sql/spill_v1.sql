-- Additive, opt-in schema. No current bootstrap or production migration uses it.
CREATE TABLE public.agistack_spill_scopes_v1 (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    max_bytes BIGINT NOT NULL CHECK (max_bytes BETWEEN 1 AND 33554432),
    PRIMARY KEY (tenant_id, project_id, account_id)
);

CREATE TABLE public.agistack_spill_blobs_v1 (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    spill_id TEXT NOT NULL,
    content BYTEA NOT NULL CHECK (octet_length(content) <= 8388608),
    PRIMARY KEY (tenant_id, project_id, account_id, session_id, spill_id),
    FOREIGN KEY (tenant_id, project_id, account_id)
        REFERENCES public.agistack_spill_scopes_v1 (tenant_id, project_id, account_id)
);
