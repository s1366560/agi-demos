//! Authoritative desired cluster state (`plugin_cluster_head`, `plugin_desired_packages`,
//! `plugin_desired_rows`, `plugin_trusted_publishers`, `plugin_market_indexes`,
//! `plugin_compat_exemptions`) with optimistic CAS on `desired_revision`.

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{postgres::PgRow, Row};

use super::{
    is_pg_foreign_key_violation, validate_archive_sha256, validate_storage_generation,
    PgPluginRegistryStore, PluginBootstrapStatus, PluginRowSource,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginClusterHeadRecord {
    pub project_id: String,
    pub profile_name: String,
    pub desired_revision: i64,
    pub patch_schema_version: i32,
    pub bundles_json: Value,
    pub cascade_disabled_json: Value,
    pub bootstrap_status: PluginBootstrapStatus,
    pub bootstrap_meta_json: Value,
    pub trust_generation: i64,
    pub updated_at_ms: i64,
    pub updated_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDesiredPackageRecord {
    pub plugin_id: String,
    pub installation_id: String,
    pub parallel_revision: i64,
    pub current_archive_sha256: String,
    pub current_dir_sha256: String,
    pub current_version: String,
    pub previous_archive_sha256: Option<String>,
    pub previous_dir_sha256: Option<String>,
    pub previous_version: Option<String>,
    pub source: String,
    pub unavailable_optional_json: Value,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDesiredRowRecord {
    pub row_id: String,
    pub plugin_id: String,
    pub instance_key: Option<String>,
    pub source: PluginRowSource,
    pub enabled: bool,
    pub config_json: Value,
    pub config_revision: i64,
    pub granted_permissions_json: Option<Value>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginTrustedPublisherRecord {
    pub key_id: String,
    pub public_key_ed25519: String,
    pub label: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMarketIndexRecord {
    pub index_id: String,
    pub kind: String,
    pub url: String,
    pub public_key: Option<String>,
    pub enabled: bool,
    pub priority: i32,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCompatExemptionRecord {
    pub plugin_id: String,
    pub allowed_version: String,
    pub host_api_version: String,
    pub created_at_ms: i64,
}

/// Complete consistent desired-state snapshot for `(project_id, profile_name)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDesiredSnapshot {
    pub head: PluginClusterHeadRecord,
    pub packages: Vec<PluginDesiredPackageRecord>,
    pub rows: Vec<PluginDesiredRowRecord>,
    pub trusted_publishers: Vec<PluginTrustedPublisherRecord>,
    pub market_indexes: Vec<PluginMarketIndexRecord>,
    pub compat_exemptions: Vec<PluginCompatExemptionRecord>,
}

/// Atomic CAS mutation batch applied under `plugin_cluster_head FOR UPDATE`.
#[derive(Debug, Clone, Default)]
pub struct DesiredStateMutation {
    pub expected_desired_revision: i64,
    pub now_ms: i64,
    pub updated_by: Option<String>,
    pub bundles_json: Option<Value>,
    pub cascade_disabled_json: Option<Value>,
    pub bootstrap_status: Option<PluginBootstrapStatus>,
    pub bootstrap_meta_json: Option<Value>,
    /// `(archive_sha256, expected_storage_generation)` pairs activated atomically in the
    /// same transaction before inserting/updating `plugin_desired_packages`.
    pub activate_artifacts: Vec<(String, i64)>,
    pub upsert_packages: Vec<PluginDesiredPackageRecord>,
    pub delete_packages: Vec<String>,
    pub upsert_rows: Vec<PluginDesiredRowRecord>,
    pub delete_rows: Vec<String>,
    pub upsert_publishers: Vec<PluginTrustedPublisherRecord>,
    pub delete_publishers: Vec<String>,
    pub upsert_market_indexes: Vec<PluginMarketIndexRecord>,
    pub delete_market_indexes: Vec<String>,
    pub upsert_compat_exemptions: Vec<PluginCompatExemptionRecord>,
    pub delete_compat_exemptions: Vec<String>,
}

/// Outcome of an optimistic CAS desired-state commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitDesiredOutcome {
    Committed(PluginClusterHeadRecord),
    RevisionConflict {
        current_revision: i64,
    },
    ArtifactGenerationPreempted {
        archive_sha256: String,
        expected_generation: i64,
    },
}

fn map_head_row(row: &PgRow) -> CoreResult<PluginClusterHeadRecord> {
    let status_raw: String = row.get("bootstrap_status");
    Ok(PluginClusterHeadRecord {
        project_id: row.get("project_id"),
        profile_name: row.get("profile_name"),
        desired_revision: row.get("desired_revision"),
        patch_schema_version: row.get("patch_schema_version"),
        bundles_json: row.get("bundles_json"),
        cascade_disabled_json: row.get("cascade_disabled_json"),
        bootstrap_status: PluginBootstrapStatus::parse(&status_raw)?,
        bootstrap_meta_json: row.get("bootstrap_meta_json"),
        trust_generation: row.get("trust_generation"),
        updated_at_ms: row.get("updated_at_ms"),
        updated_by: row.get("updated_by"),
    })
}

fn map_package_row(row: &PgRow) -> PluginDesiredPackageRecord {
    PluginDesiredPackageRecord {
        plugin_id: row.get("plugin_id"),
        installation_id: row.get("installation_id"),
        parallel_revision: row.get("parallel_revision"),
        current_archive_sha256: row.get("current_archive_sha256"),
        current_dir_sha256: row.get("current_dir_sha256"),
        current_version: row.get("current_version"),
        previous_archive_sha256: row.get("previous_archive_sha256"),
        previous_dir_sha256: row.get("previous_dir_sha256"),
        previous_version: row.get("previous_version"),
        source: row.get("source"),
        unavailable_optional_json: row.get("unavailable_optional_json"),
        updated_at_ms: row.get("updated_at_ms"),
    }
}

fn map_desired_row(row: &PgRow) -> CoreResult<PluginDesiredRowRecord> {
    let src_raw: String = row.get("source");
    Ok(PluginDesiredRowRecord {
        row_id: row.get("row_id"),
        plugin_id: row.get("plugin_id"),
        instance_key: row.get("instance_key"),
        source: PluginRowSource::parse(&src_raw)?,
        enabled: row.get("enabled"),
        config_json: row.get("config_json"),
        config_revision: row.get("config_revision"),
        granted_permissions_json: row.get("granted_permissions_json"),
        updated_at_ms: row.get("updated_at_ms"),
    })
}

impl PgPluginRegistryStore {
    /// Ensure a `plugin_cluster_head` anchor row exists for `(project_id, profile_name)`.
    pub async fn ensure_head(&self, now_ms: i64) -> CoreResult<PluginClusterHeadRecord> {
        sqlx::query(
            "INSERT INTO plugin_cluster_head
                (project_id, profile_name, updated_at_ms)
             VALUES ($1, $2, $3)
             ON CONFLICT (project_id, profile_name) DO NOTHING",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(now_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg ensure plugin_cluster_head: {e}")))?;

        let row = sqlx::query(
            "SELECT * FROM plugin_cluster_head
             WHERE project_id = $1 AND profile_name = $2",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg fetch plugin_cluster_head: {e}")))?;
        map_head_row(&row)
    }

    pub async fn get_head(&self) -> CoreResult<Option<PluginClusterHeadRecord>> {
        let row = sqlx::query(
            "SELECT * FROM plugin_cluster_head
             WHERE project_id = $1 AND profile_name = $2",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get plugin_cluster_head: {e}")))?;
        row.as_ref().map(map_head_row).transpose()
    }

    /// Read a transactionally consistent desired-state snapshot (`REPEATABLE READ`).
    pub async fn get_desired_snapshot(&self) -> CoreResult<Option<PluginDesiredSnapshot>> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg desired snapshot tx: {e}")))?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg set snapshot isolation: {e}")))?;

        let head_row = sqlx::query(
            "SELECT * FROM plugin_cluster_head
             WHERE project_id = $1 AND profile_name = $2",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg snapshot head: {e}")))?;
        let Some(head_row) = head_row else {
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg close empty snapshot tx: {e}")))?;
            return Ok(None);
        };
        let head = map_head_row(&head_row)?;

        let pkg_rows = sqlx::query(
            "SELECT * FROM plugin_desired_packages
             WHERE project_id = $1 AND profile_name = $2
             ORDER BY plugin_id ASC",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg snapshot packages: {e}")))?;
        let packages = pkg_rows.iter().map(map_package_row).collect();

        let desired_rows = sqlx::query(
            "SELECT * FROM plugin_desired_rows
             WHERE project_id = $1 AND profile_name = $2
             ORDER BY row_id ASC",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg snapshot rows: {e}")))?;
        let rows = desired_rows
            .iter()
            .map(map_desired_row)
            .collect::<CoreResult<Vec<_>>>()?;

        let pub_rows = sqlx::query(
            "SELECT key_id, public_key_ed25519, label, created_at_ms
             FROM plugin_trusted_publishers
             WHERE project_id = $1 AND profile_name = $2
             ORDER BY key_id ASC",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg snapshot publishers: {e}")))?;
        let trusted_publishers = pub_rows
            .into_iter()
            .map(|r| PluginTrustedPublisherRecord {
                key_id: r.get("key_id"),
                public_key_ed25519: r.get("public_key_ed25519"),
                label: r.get("label"),
                created_at_ms: r.get("created_at_ms"),
            })
            .collect();

        let market_rows = sqlx::query(
            "SELECT index_id, kind, url, public_key, enabled, priority, updated_at_ms
             FROM plugin_market_indexes
             WHERE project_id = $1 AND profile_name = $2
             ORDER BY priority ASC, index_id ASC",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg snapshot market_indexes: {e}")))?;
        let market_indexes = market_rows
            .into_iter()
            .map(|r| PluginMarketIndexRecord {
                index_id: r.get("index_id"),
                kind: r.get("kind"),
                url: r.get("url"),
                public_key: r.get("public_key"),
                enabled: r.get("enabled"),
                priority: r.get("priority"),
                updated_at_ms: r.get("updated_at_ms"),
            })
            .collect();

        let compat_rows = sqlx::query(
            "SELECT plugin_id, allowed_version, host_api_version, created_at_ms
             FROM plugin_compat_exemptions
             WHERE project_id = $1 AND profile_name = $2
             ORDER BY plugin_id ASC",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg snapshot compat_exemptions: {e}")))?;
        let compat_exemptions = compat_rows
            .into_iter()
            .map(|r| PluginCompatExemptionRecord {
                plugin_id: r.get("plugin_id"),
                allowed_version: r.get("allowed_version"),
                host_api_version: r.get("host_api_version"),
                created_at_ms: r.get("created_at_ms"),
            })
            .collect();

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit desired snapshot: {e}")))?;

        Ok(Some(PluginDesiredSnapshot {
            head,
            packages,
            rows,
            trusted_publishers,
            market_indexes,
            compat_exemptions,
        }))
    }

    /// Atomically commit desired-state changes under optimistic CAS (`desired_revision`).
    ///
    /// Activates any referenced `activate_artifacts` in the same transaction before writing
    /// `plugin_desired_packages` (so DB composite active-state foreign keys verify live `'active'`
    /// artifacts atomically) and bumps `trust_generation` whenever trusted publishers change.
    pub async fn commit_desired_mutation(
        &self,
        mutation: &DesiredStateMutation,
    ) -> CoreResult<CommitDesiredOutcome> {
        for (sha, gen) in &mutation.activate_artifacts {
            validate_archive_sha256(sha)?;
            validate_storage_generation(*gen)?;
        }
        for pkg in &mutation.upsert_packages {
            validate_archive_sha256(&pkg.current_archive_sha256)?;
            if let Some(prev) = pkg.previous_archive_sha256.as_deref() {
                validate_archive_sha256(prev)?;
            }
        }

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit desired tx: {e}")))?;

        sqlx::query(
            "INSERT INTO plugin_cluster_head (project_id, profile_name, updated_at_ms)
             VALUES ($1, $2, $3)
             ON CONFLICT (project_id, profile_name) DO NOTHING",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(mutation.now_ms)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg init head in commit: {e}")))?;

        let locked_head = sqlx::query(
            "SELECT * FROM plugin_cluster_head
             WHERE project_id = $1 AND profile_name = $2
             FOR UPDATE",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg lock plugin_cluster_head: {e}")))?;
        let head = map_head_row(&locked_head)?;

        if head.desired_revision != mutation.expected_desired_revision {
            tx.rollback()
                .await
                .map_err(|e| CoreError::Storage(format!("pg rollback revision conflict: {e}")))?;
            return Ok(CommitDesiredOutcome::RevisionConflict {
                current_revision: head.desired_revision,
            });
        }

        // Pre-lock every project-scoped `plugin_artifacts` row touched by this batch
        // (activations and package FK targets) in canonical ascending `archive_sha256`
        // order so concurrent profile commits in the same project can never deadlock.
        let mut batch_artifact_shas: std::collections::BTreeSet<&str> =
            std::collections::BTreeSet::new();
        for (sha, _) in &mutation.activate_artifacts {
            super::validate_archive_sha256(sha)?;
            batch_artifact_shas.insert(sha.as_str());
        }
        for pkg in &mutation.upsert_packages {
            super::validate_archive_sha256(&pkg.current_archive_sha256)?;
            batch_artifact_shas.insert(pkg.current_archive_sha256.as_str());
            if let Some(prev) = pkg.previous_archive_sha256.as_deref() {
                super::validate_archive_sha256(prev)?;
                batch_artifact_shas.insert(prev);
            }
        }
        for sha in batch_artifact_shas {
            sqlx::query(
                "SELECT 1 FROM plugin_artifacts
                 WHERE project_id = $1 AND archive_sha256 = $2
                 FOR UPDATE",
            )
            .bind(&self.project_id)
            .bind(sha)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg prelock batch artifact: {e}")))?;
        }

        for (sha, expected_gen) in &mutation.activate_artifacts {
            if self
                .activate_artifact_in_tx(&mut tx, sha, *expected_gen)
                .await?
                .is_none()
            {
                tx.rollback().await.map_err(|e| {
                    CoreError::Storage(format!("pg rollback preempted artifact: {e}"))
                })?;
                return Ok(CommitDesiredOutcome::ArtifactGenerationPreempted {
                    archive_sha256: sha.clone(),
                    expected_generation: *expected_gen,
                });
            }
        }

        for pkg in &mutation.upsert_packages {
            sqlx::query(
                "INSERT INTO plugin_desired_packages (
                    project_id, profile_name, plugin_id, installation_id, parallel_revision,
                    required_gc_state, current_archive_sha256, current_dir_sha256, current_version,
                    previous_archive_sha256, previous_dir_sha256, previous_version,
                    source, unavailable_optional_json, updated_at_ms
                 ) VALUES (
                    $1, $2, $3, $4, $5,
                    'active', $6, $7, $8,
                    $9, $10, $11,
                    $12, $13, $14
                 )
                 ON CONFLICT (project_id, profile_name, plugin_id) DO UPDATE SET
                    installation_id = EXCLUDED.installation_id,
                    parallel_revision = EXCLUDED.parallel_revision,
                    current_archive_sha256 = EXCLUDED.current_archive_sha256,
                    current_dir_sha256 = EXCLUDED.current_dir_sha256,
                    current_version = EXCLUDED.current_version,
                    previous_archive_sha256 = EXCLUDED.previous_archive_sha256,
                    previous_dir_sha256 = EXCLUDED.previous_dir_sha256,
                    previous_version = EXCLUDED.previous_version,
                    source = EXCLUDED.source,
                    unavailable_optional_json = EXCLUDED.unavailable_optional_json,
                    updated_at_ms = EXCLUDED.updated_at_ms",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(&pkg.plugin_id)
            .bind(&pkg.installation_id)
            .bind(pkg.parallel_revision)
            .bind(&pkg.current_archive_sha256)
            .bind(&pkg.current_dir_sha256)
            .bind(&pkg.current_version)
            .bind(pkg.previous_archive_sha256.as_deref())
            .bind(pkg.previous_dir_sha256.as_deref())
            .bind(pkg.previous_version.as_deref())
            .bind(&pkg.source)
            .bind(&pkg.unavailable_optional_json)
            .bind(pkg.updated_at_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                if is_pg_foreign_key_violation(&e) {
                    CoreError::Plan(format!(
                        "desired package '{}' references non-active or missing artifact: {e}",
                        pkg.plugin_id
                    ))
                } else {
                    CoreError::Storage(format!("pg upsert desired package: {e}"))
                }
            })?;
        }

        for plugin_id in &mutation.delete_packages {
            sqlx::query(
                "DELETE FROM plugin_desired_packages
                 WHERE project_id = $1 AND profile_name = $2 AND plugin_id = $3",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(plugin_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete desired package: {e}")))?;
        }

        for row in &mutation.upsert_rows {
            sqlx::query(
                "INSERT INTO plugin_desired_rows (
                    project_id, profile_name, row_id, plugin_id, instance_key,
                    source, enabled, config_json, config_revision, granted_permissions_json,
                    updated_at_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                 ON CONFLICT (project_id, profile_name, row_id) DO UPDATE SET
                    plugin_id = EXCLUDED.plugin_id,
                    instance_key = EXCLUDED.instance_key,
                    source = EXCLUDED.source,
                    enabled = EXCLUDED.enabled,
                    config_json = EXCLUDED.config_json,
                    config_revision = EXCLUDED.config_revision,
                    granted_permissions_json = EXCLUDED.granted_permissions_json,
                    updated_at_ms = EXCLUDED.updated_at_ms",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(&row.row_id)
            .bind(&row.plugin_id)
            .bind(row.instance_key.as_deref())
            .bind(row.source.as_str())
            .bind(row.enabled)
            .bind(&row.config_json)
            .bind(row.config_revision)
            .bind(row.granted_permissions_json.as_ref())
            .bind(row.updated_at_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg upsert desired row: {e}")))?;
        }

        for row_id in &mutation.delete_rows {
            sqlx::query(
                "DELETE FROM plugin_desired_rows
                 WHERE project_id = $1 AND profile_name = $2 AND row_id = $3",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(row_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete desired row: {e}")))?;
        }

        let trust_changed =
            !mutation.upsert_publishers.is_empty() || !mutation.delete_publishers.is_empty();
        for pub_rec in &mutation.upsert_publishers {
            sqlx::query(
                "INSERT INTO plugin_trusted_publishers
                    (project_id, profile_name, key_id, public_key_ed25519, label, created_at_ms)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (project_id, profile_name, key_id) DO UPDATE SET
                    public_key_ed25519 = EXCLUDED.public_key_ed25519,
                    label = EXCLUDED.label",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(&pub_rec.key_id)
            .bind(&pub_rec.public_key_ed25519)
            .bind(&pub_rec.label)
            .bind(pub_rec.created_at_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg upsert trusted publisher: {e}")))?;
        }
        for key_id in &mutation.delete_publishers {
            sqlx::query(
                "DELETE FROM plugin_trusted_publishers
                 WHERE project_id = $1 AND profile_name = $2 AND key_id = $3",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(key_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete trusted publisher: {e}")))?;
        }

        for idx in &mutation.upsert_market_indexes {
            sqlx::query(
                "INSERT INTO plugin_market_indexes
                    (project_id, profile_name, index_id, kind, url, public_key, enabled, priority, updated_at_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                 ON CONFLICT (project_id, profile_name, index_id) DO UPDATE SET
                    kind = EXCLUDED.kind,
                    url = EXCLUDED.url,
                    public_key = EXCLUDED.public_key,
                    enabled = EXCLUDED.enabled,
                    priority = EXCLUDED.priority,
                    updated_at_ms = EXCLUDED.updated_at_ms",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(&idx.index_id)
            .bind(&idx.kind)
            .bind(&idx.url)
            .bind(idx.public_key.as_deref())
            .bind(idx.enabled)
            .bind(idx.priority)
            .bind(idx.updated_at_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg upsert market index: {e}")))?;
        }
        for index_id in &mutation.delete_market_indexes {
            sqlx::query(
                "DELETE FROM plugin_market_indexes
                 WHERE project_id = $1 AND profile_name = $2 AND index_id = $3",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(index_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete market index: {e}")))?;
        }

        for ex in &mutation.upsert_compat_exemptions {
            sqlx::query(
                "INSERT INTO plugin_compat_exemptions
                    (project_id, profile_name, plugin_id, allowed_version, host_api_version, created_at_ms)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (project_id, profile_name, plugin_id) DO UPDATE SET
                    allowed_version = EXCLUDED.allowed_version,
                    host_api_version = EXCLUDED.host_api_version",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(&ex.plugin_id)
            .bind(&ex.allowed_version)
            .bind(&ex.host_api_version)
            .bind(ex.created_at_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg upsert compat exemption: {e}")))?;
        }
        for plugin_id in &mutation.delete_compat_exemptions {
            sqlx::query(
                "DELETE FROM plugin_compat_exemptions
                 WHERE project_id = $1 AND profile_name = $2 AND plugin_id = $3",
            )
            .bind(&self.project_id)
            .bind(&self.profile_name)
            .bind(plugin_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete compat exemption: {e}")))?;
        }

        let next_revision = head
            .desired_revision
            .checked_add(1)
            .ok_or_else(|| CoreError::Storage("desired_revision overflow".into()))?;
        let next_trust_gen = if trust_changed {
            head.trust_generation
                .checked_add(1)
                .ok_or_else(|| CoreError::Storage("trust_generation overflow".into()))?
        } else {
            head.trust_generation
        };
        let bundles = mutation.bundles_json.as_ref().unwrap_or(&head.bundles_json);
        let cascade = mutation
            .cascade_disabled_json
            .as_ref()
            .unwrap_or(&head.cascade_disabled_json);
        let bootstrap_status = mutation.bootstrap_status.unwrap_or(head.bootstrap_status);
        let bootstrap_meta = mutation
            .bootstrap_meta_json
            .as_ref()
            .unwrap_or(&head.bootstrap_meta_json);

        let updated_row = sqlx::query(
            "UPDATE plugin_cluster_head
             SET desired_revision = $3,
                 bundles_json = $4,
                 cascade_disabled_json = $5,
                 bootstrap_status = $6,
                 bootstrap_meta_json = $7,
                 trust_generation = $8,
                 updated_at_ms = $9,
                 updated_by = $10
             WHERE project_id = $1 AND profile_name = $2
             RETURNING *",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(next_revision)
        .bind(bundles)
        .bind(cascade)
        .bind(bootstrap_status.as_str())
        .bind(bootstrap_meta)
        .bind(next_trust_gen)
        .bind(mutation.now_ms)
        .bind(mutation.updated_by.as_deref())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg update plugin_cluster_head: {e}")))?;

        let committed = map_head_row(&updated_row)?;
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit desired mutation: {e}")))?;
        Ok(CommitDesiredOutcome::Committed(committed))
    }
}
