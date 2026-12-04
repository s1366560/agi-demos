-- Explicit test/install artifact. No application startup or migration uses
-- these tables yet. This adapter must not be coupled to legacy run ingress.
CREATE TABLE public.agistack_agent_inboxes_v1 (
    tenant_id TEXT NOT NULL CHECK (octet_length(tenant_id) BETWEEN 1 AND 128),
    project_id TEXT NOT NULL CHECK (octet_length(project_id) BETWEEN 1 AND 128),
    account_id TEXT NOT NULL CHECK (octet_length(account_id) BETWEEN 1 AND 128),
    session_id TEXT NOT NULL CHECK (octet_length(session_id) BETWEEN 1 AND 128),
    run_id TEXT NOT NULL CHECK (octet_length(run_id) BETWEEN 1 AND 128),
    snapshot BYTEA NOT NULL CHECK (octet_length(snapshot) BETWEEN 2 AND 31457280),
    steering_checkpoint BYTEA CHECK (octet_length(steering_checkpoint) BETWEEN 2 AND 33554432),
    PRIMARY KEY (tenant_id, project_id, account_id, session_id, run_id)
);
