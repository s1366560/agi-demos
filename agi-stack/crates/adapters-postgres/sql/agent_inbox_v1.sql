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
    engine_checkpoint BYTEA CHECK (octet_length(engine_checkpoint) BETWEEN 2 AND 33554432),
    engine_checkpoint_open BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (tenant_id, project_id, account_id, session_id, run_id)
);

-- Successful allocations keep receipts until their parent run is retired.
-- Eight-byte big-endian fences preserve the full positive u64 range.
CREATE TABLE public.agistack_agent_inbox_allocation_receipts_v1 (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    request_id TEXT NOT NULL CHECK (request_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    worker_id TEXT NOT NULL CHECK (worker_id ~ '^[A-Za-z0-9_-]{1,128}$'),
    predecessor BYTEA CHECK (
        octet_length(predecessor) = 8 AND predecessor <> decode('0000000000000000', 'hex')
    ),
    allocated BYTEA NOT NULL CHECK (
        octet_length(allocated) = 8 AND allocated <> decode('0000000000000000', 'hex')
    ),
    PRIMARY KEY (tenant_id, project_id, account_id, session_id, run_id, request_id),
    UNIQUE (tenant_id, project_id, account_id, session_id, run_id, allocated),
    FOREIGN KEY (tenant_id, project_id, account_id, session_id, run_id)
        REFERENCES public.agistack_agent_inboxes_v1
);
