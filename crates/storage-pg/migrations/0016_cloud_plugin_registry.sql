-- RFC 0001 Phase 1B: Cloud multi-replica plugin persistence & sync registry.
-- Expand-only schema (strictly non-destructive to 0001..0015).
--
-- Invariants enforced at the database layer:
-- 1. Project-scoped immutable artifact catalog aligned 1:1 with Phase 1A S3 keys:
--    [<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg
-- 2. Monotonic storage_generation >= 1 + four-state gc_state ('staging','active','deleting','deleted')
--    tombstone fencing + plugin_s3_gc_queue outbox to prevent concurrent GC / re-upload ABA loss.
-- 3. Composite active-state foreign keys (ON DELETE RESTRICT ON UPDATE RESTRICT) on
--    plugin_desired_packages.{current,previous}_archive_sha256 and plugin_artifact_pins.archive_sha256
--    so referenced or pinned artifacts cannot transition out of 'active' or be deleted.
-- 4. Cluster-wide FIFO plugin_tasks with per-plugin active uniqueness and idempotency_key dedup.
-- 5. Per-replica runtime convergence telemetry (plugin_replica_state) and bounded audit logs.

CREATE TABLE IF NOT EXISTS plugin_artifacts (
    project_id TEXT NOT NULL,
    archive_sha256 TEXT NOT NULL CHECK (char_length(archive_sha256) = 64),
    storage_generation BIGINT NOT NULL DEFAULT 1 CHECK (storage_generation >= 1),
    gc_state TEXT NOT NULL DEFAULT 'staging'
        CHECK (gc_state IN ('staging', 'active', 'deleting', 'deleted')),
    gc_deleting_since_ms BIGINT,
    dir_sha256 TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    version TEXT NOT NULL,
    schema_version TEXT NOT NULL,
    runtime_kind TEXT NOT NULL,
    parallel BOOLEAN NOT NULL DEFAULT FALSE,
    signer_key_id TEXT,
    package_trust_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    manifest_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    s3_object_key TEXT NOT NULL,
    archive_bytes BIGINT NOT NULL CHECK (archive_bytes > 0 AND archive_bytes <= 67108864),
    created_at_ms BIGINT NOT NULL,
    gc_after_ms BIGINT,
    PRIMARY KEY (project_id, archive_sha256),
    UNIQUE (project_id, archive_sha256, gc_state)
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_plugin_artifacts_live_dir
    ON plugin_artifacts (project_id, dir_sha256)
    WHERE gc_state IN ('staging', 'active');

CREATE INDEX IF NOT EXISTS idx_plugin_artifacts_plugin_version
    ON plugin_artifacts (project_id, plugin_id, version);

CREATE INDEX IF NOT EXISTS idx_plugin_artifacts_gc_candidates
    ON plugin_artifacts (project_id, gc_state, gc_after_ms);

CREATE TABLE IF NOT EXISTS plugin_cluster_head (
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    desired_revision BIGINT NOT NULL DEFAULT 0 CHECK (desired_revision >= 0),
    patch_schema_version INTEGER NOT NULL DEFAULT 2 CHECK (patch_schema_version >= 1),
    bundles_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    cascade_disabled_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    bootstrap_status TEXT NOT NULL DEFAULT 'pending'
        CHECK (bootstrap_status IN ('pending', 'running', 'completed', 'failed')),
    bootstrap_meta_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    trust_generation BIGINT NOT NULL DEFAULT 1 CHECK (trust_generation >= 1),
    updated_at_ms BIGINT NOT NULL,
    updated_by TEXT,
    PRIMARY KEY (project_id, profile_name)
);

CREATE TABLE IF NOT EXISTS plugin_desired_packages (
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    installation_id TEXT NOT NULL,
    parallel_revision BIGINT NOT NULL DEFAULT 1 CHECK (parallel_revision >= 1),
    required_gc_state TEXT NOT NULL DEFAULT 'active'
        CHECK (required_gc_state = 'active'),
    current_archive_sha256 TEXT NOT NULL,
    current_dir_sha256 TEXT NOT NULL,
    current_version TEXT NOT NULL,
    previous_archive_sha256 TEXT,
    previous_dir_sha256 TEXT,
    previous_version TEXT,
    source TEXT NOT NULL,
    unavailable_optional_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, profile_name, plugin_id),
    FOREIGN KEY (project_id, profile_name)
        REFERENCES plugin_cluster_head (project_id, profile_name) ON DELETE CASCADE,
    FOREIGN KEY (project_id, current_archive_sha256, required_gc_state)
        REFERENCES plugin_artifacts (project_id, archive_sha256, gc_state)
        ON DELETE RESTRICT ON UPDATE RESTRICT,
    FOREIGN KEY (project_id, previous_archive_sha256, required_gc_state)
        REFERENCES plugin_artifacts (project_id, archive_sha256, gc_state)
        ON DELETE RESTRICT ON UPDATE RESTRICT
);

CREATE INDEX IF NOT EXISTS idx_plugin_desired_packages_current_archive
    ON plugin_desired_packages (project_id, current_archive_sha256);

CREATE INDEX IF NOT EXISTS idx_plugin_desired_packages_previous_archive
    ON plugin_desired_packages (project_id, previous_archive_sha256)
    WHERE previous_archive_sha256 IS NOT NULL;

CREATE TABLE IF NOT EXISTS plugin_desired_rows (
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    row_id TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    instance_key TEXT,
    source TEXT NOT NULL CHECK (source IN ('installed', 'native')),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    config_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    config_revision BIGINT NOT NULL DEFAULT 0 CHECK (config_revision >= 0),
    granted_permissions_json JSONB,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, profile_name, row_id),
    FOREIGN KEY (project_id, profile_name)
        REFERENCES plugin_cluster_head (project_id, profile_name) ON DELETE CASCADE
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_plugin_desired_rows_instance_key
    ON plugin_desired_rows (project_id, profile_name, instance_key)
    WHERE instance_key IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_plugin_desired_rows_plugin
    ON plugin_desired_rows (project_id, profile_name, plugin_id);

CREATE TABLE IF NOT EXISTS plugin_trusted_publishers (
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    key_id TEXT NOT NULL,
    public_key_ed25519 TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '',
    created_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, profile_name, key_id),
    FOREIGN KEY (project_id, profile_name)
        REFERENCES plugin_cluster_head (project_id, profile_name) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS plugin_market_indexes (
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    index_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    url TEXT NOT NULL,
    public_key TEXT,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    priority INTEGER NOT NULL DEFAULT 100,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, profile_name, index_id),
    FOREIGN KEY (project_id, profile_name)
        REFERENCES plugin_cluster_head (project_id, profile_name) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS plugin_compat_exemptions (
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    allowed_version TEXT NOT NULL,
    host_api_version TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, profile_name, plugin_id),
    FOREIGN KEY (project_id, profile_name)
        REFERENCES plugin_cluster_head (project_id, profile_name) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS plugin_tasks (
    task_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    batch_id TEXT,
    plugin_id TEXT NOT NULL,
    operation TEXT NOT NULL
        CHECK (operation IN ('install', 'update', 'rollback', 'uninstall', 'bootstrap')),
    idempotency_key TEXT,
    expected_patch_revision BIGINT,
    request_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'running', 'succeeded', 'failed', 'cancelled')),
    claimed_by_replica TEXT,
    lease_epoch BIGINT NOT NULL DEFAULT 0 CHECK (lease_epoch >= 0),
    lease_expires_at_ms BIGINT,
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    target_desired_revision BIGINT,
    result_json JSONB,
    error_message TEXT,
    log_lines_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at_ms BIGINT NOT NULL,
    started_at_ms BIGINT,
    finished_at_ms BIGINT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_plugin_tasks_active_plugin
    ON plugin_tasks (project_id, profile_name, plugin_id)
    WHERE status IN ('pending', 'running');

CREATE UNIQUE INDEX IF NOT EXISTS idx_plugin_tasks_single_running
    ON plugin_tasks (project_id, profile_name)
    WHERE status = 'running';

CREATE UNIQUE INDEX IF NOT EXISTS idx_plugin_tasks_idempotency
    ON plugin_tasks (project_id, profile_name, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_plugin_tasks_pending_queue
    ON plugin_tasks (project_id, profile_name, created_at_ms ASC, task_id ASC)
    WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS idx_plugin_tasks_running_lease
    ON plugin_tasks (project_id, profile_name, lease_expires_at_ms ASC)
    WHERE status = 'running';

CREATE TABLE IF NOT EXISTS plugin_replica_state (
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    replica_id TEXT NOT NULL,
    boot_id TEXT NOT NULL,
    host_version TEXT NOT NULL,
    applied_revision BIGINT NOT NULL DEFAULT 0 CHECK (applied_revision >= 0),
    applied_trust_generation BIGINT NOT NULL DEFAULT 0 CHECK (applied_trust_generation >= 0),
    sync_phase TEXT NOT NULL
        CHECK (sync_phase IN ('bootstrapping', 'synced', 'syncing', 'degraded', 'draining')),
    plugins_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    last_error TEXT,
    last_sync_ms BIGINT NOT NULL,
    heartbeat_at_ms BIGINT NOT NULL,
    lease_expires_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, profile_name, replica_id)
);

CREATE INDEX IF NOT EXISTS idx_plugin_replica_state_live
    ON plugin_replica_state (project_id, profile_name, lease_expires_at_ms DESC);

CREATE TABLE IF NOT EXISTS plugin_hub_logs (
    seq BIGSERIAL PRIMARY KEY,
    project_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    replica_id TEXT NOT NULL,
    plugin_id TEXT,
    action TEXT NOT NULL,
    level TEXT NOT NULL,
    message TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_plugin_hub_logs_scope_seq
    ON plugin_hub_logs (project_id, profile_name, seq DESC);

CREATE TABLE IF NOT EXISTS plugin_artifact_pins (
    project_id TEXT NOT NULL,
    pin_id TEXT NOT NULL,
    pin_kind TEXT NOT NULL
        CHECK (pin_kind IN ('backup_snapshot', 'rollback_hold', 'policy_hold')),
    required_gc_state TEXT NOT NULL DEFAULT 'active'
        CHECK (required_gc_state = 'active'),
    archive_sha256 TEXT,
    holder_id TEXT NOT NULL,
    expires_at_ms BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    PRIMARY KEY (project_id, pin_id),
    FOREIGN KEY (project_id, archive_sha256, required_gc_state)
        REFERENCES plugin_artifacts (project_id, archive_sha256, gc_state)
        ON DELETE RESTRICT ON UPDATE RESTRICT
);

CREATE INDEX IF NOT EXISTS idx_plugin_artifact_pins_kind_expires
    ON plugin_artifact_pins (project_id, pin_kind, expires_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_plugin_artifact_pins_archive
    ON plugin_artifact_pins (project_id, archive_sha256)
    WHERE archive_sha256 IS NOT NULL;

CREATE TABLE IF NOT EXISTS plugin_s3_gc_queue (
    project_id TEXT NOT NULL,
    archive_sha256 TEXT NOT NULL,
    storage_generation BIGINT NOT NULL CHECK (storage_generation >= 1),
    s3_object_key TEXT NOT NULL,
    enqueued_at_ms BIGINT NOT NULL,
    last_attempt_ms BIGINT,
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    lease_owner TEXT,
    lease_expires_at_ms BIGINT,
    PRIMARY KEY (project_id, archive_sha256, storage_generation)
);

CREATE INDEX IF NOT EXISTS idx_plugin_s3_gc_queue_enqueued
    ON plugin_s3_gc_queue (project_id, enqueued_at_ms ASC);

CREATE INDEX IF NOT EXISTS idx_plugin_s3_gc_queue_active_lease
    ON plugin_s3_gc_queue (project_id, lease_expires_at_ms)
    WHERE lease_expires_at_ms IS NOT NULL;
