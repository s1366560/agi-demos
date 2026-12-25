//! Reuse the existing project-scoped document rows. The binding spans all
//! purposes of a package and changes in the same transaction as its decision.
use agistack_core::ports::session_document::{
    DocumentAddress, DocumentMutation, PluginDocument, SessionDocumentError as Error,
    SessionDocumentStore, SessionRevision,
};
use async_trait::async_trait;
use serde_json::Value;
use sqlx::{PgPool, Postgres};

use crate::{
    plugin_registry::artifacts::{lock_active_artifacts_for_admission, ArtifactAdmissionError},
    sql_util::{advisory_lock_key, normalize_project},
    PgStore,
};

pub struct PgPluginDocuments {
    pool: PgPool,
    project: String,
}

impl PgStore {
    pub fn plugin_documents(&self, project: &str) -> PgPluginDocuments {
        PgPluginDocuments {
            pool: self.pool.clone(),
            project: normalize_project(project),
        }
    }
}

fn unavailable(_: sqlx::Error) -> Error {
    Error::Unavailable
}

#[derive(sqlx::FromRow)]
struct Snapshot {
    tenant_id: String,
    visibility: String,
    document_generation: i64,
    created_at_ms: i64,
    revision: Option<i64>,
    payload: Option<Value>,
    artifact: Option<String>,
    binding_revision: Option<i64>,
}

impl PgPluginDocuments {
    async fn snapshot<'a>(
        &self,
        executor: impl sqlx::Executor<'a, Database = Postgres>,
        key: &DocumentAddress,
        lock: bool,
    ) -> Result<PluginDocument, Error> {
        let mut sql = String::from(
            "SELECT h.tenant_id,h.visibility,h.document_generation,
                    h.created_at_ms,d.revision,d.payload,b.artifact,b.revision AS binding_revision
             FROM session_headers h LEFT JOIN session_documents d
               ON (h.tenant_id,h.project_id,h.session_id)=(d.tenant_id,d.project_id,d.session_id)
               AND d.purpose=$3 AND ($5::text IS NULL OR d.tenant_id=$5)
             LEFT JOIN session_document_bindings b
               ON (h.tenant_id,h.project_id,h.session_id)=(b.tenant_id,b.project_id,b.session_id)
               AND b.plugin_id=$4
             WHERE h.project_id=$1 AND h.session_id=$2 LIMIT 2",
        );
        if lock {
            sql.push_str(" FOR UPDATE OF h");
        }
        let mut rows = sqlx::query_as::<_, Snapshot>(&sql)
            .bind(&self.project)
            .bind(&key.session_id)
            .bind(key.storage_key())
            .bind(&key.plugin)
            .bind(&key.tenant)
            .fetch_all(executor)
            .await
            .map_err(unavailable)?;
        let row = rows.pop().ok_or(Error::NotFound)?;
        if !rows.is_empty() {
            return Err(Error::Forbidden);
        }
        key.verify_visibility(&agistack_storage_migrations::decode(&row.visibility))?;
        key.verify_owner(&row.tenant_id)?;
        if row.revision == Some(0) {
            return Err(Error::Unavailable);
        }
        Ok(PluginDocument {
            owner: row.tenant_id,
            created_at_ms: row.created_at_ms,
            revision: SessionRevision {
                generation: row.document_generation,
                number: row.revision.unwrap_or_default(),
            },
            value: row.payload,
            artifact: row.artifact,
            binding_revision: row.binding_revision.unwrap_or_default(),
        })
    }
}

#[async_trait]
impl SessionDocumentStore for PgPluginDocuments {
    fn project(&self) -> &str {
        &self.project
    }
    async fn read(&self, key: DocumentAddress) -> Result<PluginDocument, Error> {
        self.snapshot(&self.pool, &key, false).await
    }
    async fn compare_exchange(
        &self,
        key: DocumentAddress,
        change: DocumentMutation,
    ) -> Result<PluginDocument, Error> {
        let purpose = key.storage_key().ok_or(Error::Forbidden)?;
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(advisory_lock_key(&self.project, &key.session_id))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let mut current = self.snapshot(&mut *tx, &key, true).await?;
        let prior_binding = current.binding_revision;
        current.apply(change)?;
        if current.binding_revision != prior_binding {
            if let Some(artifact) = current.artifact.as_deref() {
                lock_active_artifacts_for_admission(
                    &mut tx,
                    &self.project,
                    &[(&key.plugin, artifact)],
                )
                .await
                .map_err(|err| match err {
                    ArtifactAdmissionError::NotActive { .. } => Error::Conflict,
                    ArtifactAdmissionError::Storage(sql_err) => unavailable(sql_err),
                })?;
            }
        }
        let changed = sqlx::query(
            "INSERT INTO session_documents(tenant_id,project_id,session_id,purpose,revision,payload)
             VALUES ($1,$2,$3,$4,$5,$6)
             ON CONFLICT(tenant_id,project_id,session_id,purpose) DO UPDATE
               SET revision=excluded.revision,payload=excluded.payload
               WHERE session_documents.revision=excluded.revision-1 AND session_documents.revision>0",
        )
        .bind(&current.owner)
        .bind(&self.project)
        .bind(&key.session_id)
        .bind(purpose)
        .bind(current.revision.number)
        .bind(&current.value)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        if current.binding_revision != prior_binding {
            sqlx::query(
                "INSERT INTO session_document_bindings
                   (tenant_id,project_id,session_id,plugin_id,revision,artifact)
                 VALUES ($1,$2,$3,$4,$5,$6)
                 ON CONFLICT(tenant_id,project_id,session_id,plugin_id) DO UPDATE
                   SET revision=excluded.revision,artifact=excluded.artifact",
            )
            .bind(&current.owner)
            .bind(&self.project)
            .bind(&key.session_id)
            .bind(&key.plugin)
            .bind(current.binding_revision)
            .bind(&current.artifact)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(current)
    }
    async fn in_use(&self, plugin: &str, artifact: &str) -> Result<bool, Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM session_document_bindings
             WHERE project_id=$1 AND plugin_id=$2 AND artifact=$3)",
        )
        .bind(&self.project)
        .bind(plugin)
        .bind(artifact)
        .fetch_one(&self.pool)
        .await
        .map_err(unavailable)
    }
}
