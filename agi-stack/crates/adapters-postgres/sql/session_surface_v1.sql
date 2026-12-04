-- Opt-in Rust-owned fixture/schema. Not called from application bootstrap or
-- installed by any existing migration. Installing it in a live host is separate.
CREATE TABLE public.agistack_session_surface_heads_v1 (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    next_seq BIGINT NOT NULL CHECK (next_seq >= 0),
    PRIMARY KEY (tenant_id, project_id, account_id, session_id)
);

CREATE TABLE public.agistack_session_surface_events_v1 (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    seq BIGINT NOT NULL CHECK (seq >= 0),
    envelope_json JSONB NOT NULL,
    PRIMARY KEY (tenant_id, project_id, account_id, session_id, seq),
    FOREIGN KEY (tenant_id, project_id, account_id, session_id)
        REFERENCES public.agistack_session_surface_heads_v1
            (tenant_id, project_id, account_id, session_id)
);
