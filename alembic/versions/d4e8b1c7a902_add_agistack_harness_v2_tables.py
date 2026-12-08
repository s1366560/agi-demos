"""add agistack harness v2 session surface, spill, and inbox tables

Revision ID: d4e8b1c7a902
Revises: c2f416e17ffe
Create Date: 2026-12-08 09:05:00.000000

Canonical SQL source of truth:
- agi-stack/crates/adapters-postgres/sql/session_surface_v1.sql
- agi-stack/crates/adapters-postgres/sql/spill_v1.sql
- agi-stack/crates/adapters-postgres/sql/spill_reservations_v1.sql
- agi-stack/crates/adapters-postgres/sql/agent_inbox_v1.sql
"""

from collections.abc import Sequence

from alembic import op

# revision identifiers, used by Alembic.
revision: str = "d4e8b1c7a902"
down_revision: str | Sequence[str] | None = "c2f416e17ffe"
branch_labels: str | Sequence[str] | None = None
depends_on: str | Sequence[str] | None = None

UPGRADE_STATEMENTS: tuple[str, ...] = (
    """
    CREATE TABLE IF NOT EXISTS public.agistack_session_surface_heads_v1 (
        tenant_id TEXT NOT NULL,
        project_id TEXT NOT NULL,
        account_id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        next_seq BIGINT NOT NULL CHECK (next_seq >= 0),
        PRIMARY KEY (tenant_id, project_id, account_id, session_id)
    )
    """,
    """
    CREATE TABLE IF NOT EXISTS public.agistack_session_surface_events_v1 (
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
    )
    """,
    """
    CREATE TABLE IF NOT EXISTS public.agistack_spill_scopes_v1 (
        tenant_id TEXT NOT NULL,
        project_id TEXT NOT NULL,
        account_id TEXT NOT NULL,
        max_bytes BIGINT NOT NULL CHECK (max_bytes BETWEEN 1 AND 33554432),
        PRIMARY KEY (tenant_id, project_id, account_id)
    )
    """,
    """
    CREATE TABLE IF NOT EXISTS public.agistack_spill_blobs_v1 (
        tenant_id TEXT NOT NULL,
        project_id TEXT NOT NULL,
        account_id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        spill_id TEXT NOT NULL,
        content BYTEA NOT NULL CHECK (octet_length(content) <= 8388608),
        PRIMARY KEY (tenant_id, project_id, account_id, session_id, spill_id),
        FOREIGN KEY (tenant_id, project_id, account_id)
            REFERENCES public.agistack_spill_scopes_v1 (tenant_id, project_id, account_id)
    )
    """,
    """
    CREATE TABLE IF NOT EXISTS public.agistack_spill_reservation_scopes_v1 (
        tenant_id TEXT NOT NULL CHECK (tenant_id ~ '^[A-Za-z0-9_-]{1,128}$'),
        project_id TEXT NOT NULL CHECK (project_id ~ '^[A-Za-z0-9_-]{1,128}$'),
        account_id TEXT NOT NULL CHECK (account_id ~ '^[A-Za-z0-9_-]{1,128}$'),
        storage_namespace TEXT NOT NULL CHECK (storage_namespace ~ '^[A-Za-z0-9_-]{1,128}$'),
        max_bytes BIGINT NOT NULL CHECK (max_bytes BETWEEN 1 AND 33554432),
        PRIMARY KEY (tenant_id, project_id, account_id)
    )
    """,
    """
    CREATE TABLE IF NOT EXISTS public.agistack_spill_reservations_v1 (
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
            REFERENCES public.agistack_spill_reservation_scopes_v1
                (tenant_id, project_id, account_id)
    )
    """,
    """
    CREATE TABLE IF NOT EXISTS public.agistack_agent_inboxes_v1 (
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
    )
    """,
    """
    CREATE TABLE IF NOT EXISTS public.agistack_agent_inbox_allocation_receipts_v1 (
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
    )
    """,
)

DOWNGRADE_TABLES: tuple[str, ...] = (
    "public.agistack_agent_inbox_allocation_receipts_v1",
    "public.agistack_agent_inboxes_v1",
    "public.agistack_spill_reservations_v1",
    "public.agistack_spill_reservation_scopes_v1",
    "public.agistack_spill_blobs_v1",
    "public.agistack_spill_scopes_v1",
    "public.agistack_session_surface_events_v1",
    "public.agistack_session_surface_heads_v1",
)


def upgrade() -> None:
    """Create the additive Rust-owned harness v2 tables."""
    for stmt in UPGRADE_STATEMENTS:
        op.execute(stmt)


def downgrade() -> None:
    """Drop the additive Rust-owned harness v2 tables in dependency order."""
    for table in DOWNGRADE_TABLES:
        op.execute(f"DROP TABLE IF EXISTS {table}")
