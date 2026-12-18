//! Project and purpose are immutable host bindings, never supplied by a guest.
use agistack_core::ports::session_document::{
    SessionDocument, SessionDocumentError as Error, SessionDocumentPort, SessionRevision,
};
use async_trait::async_trait;
use serde_json::Value;
use sqlx::PgPool;

use crate::sql_util::{advisory_lock_key, normalize_project};
use crate::PgStore;

pub struct PgSessionDocuments {
    pool: PgPool,
    project: String,
    purpose: String,
}

impl PgStore {
    pub fn session_documents(&self, project: &str, purpose: &str) -> PgSessionDocuments {
        PgSessionDocuments {
            pool: self.pool.clone(),
            project: normalize_project(project),
            purpose: purpose.to_owned(),
        }
    }
}

impl PgSessionDocuments {
    /// Record a restriction only for existing sessions without an authoritative
    /// document. Nothing from an unowned local record becomes a PG payload.
    pub async fn protect_unresolved(&self, ids: &[String]) -> Result<u64, Error> {
        if ids.is_empty() {
            return Ok(0);
        }
        let saved = sqlx::query(
            "INSERT INTO session_documents (tenant_id,project_id,session_id,purpose,revision,payload)
             SELECT tenant_id,project_id,session_id,$3,0,NULL FROM session_headers
             WHERE project_id=$1 AND session_id=ANY($2)
             ON CONFLICT DO NOTHING",
        )
        .bind(&self.project)
        .bind(ids)
        .bind(&self.purpose)
        .execute(&self.pool)
        .await
        .map_err(unavailable)?;
        Ok(saved.rows_affected())
    }
}

fn unavailable(_error: sqlx::Error) -> Error {
    Error::Unavailable
}

// The dynamic session store cannot resolve two tenants claiming the same
// session in one project. Refuse both reads and writes for that case.
fn unique_owner<T>(rows: &[T]) -> Result<&T, Error> {
    match rows {
        [] => Err(Error::NotFound),
        [row] => Ok(row),
        _ => Err(Error::Forbidden),
    }
}

#[async_trait]
impl SessionDocumentPort for PgSessionDocuments {
    async fn read(&self, tenant: &str, sid: &str) -> Result<SessionDocument, Error> {
        let rows = sqlx::query_as::<_, (String, i64, Option<i64>, Option<Value>)>(
            "SELECT h.tenant_id, h.document_generation, d.revision, d.payload FROM session_headers AS h
             LEFT JOIN session_documents AS d
               ON (h.tenant_id,h.project_id,h.session_id) = (d.tenant_id,d.project_id,d.session_id)
                  AND d.purpose=$3 AND d.tenant_id=$4
             WHERE h.project_id=$1 AND h.session_id=$2 LIMIT 2",
        )
        .bind(&self.project)
        .bind(sid)
        .bind(&self.purpose)
        .bind(tenant)
        .fetch_all(&self.pool)
        .await
        .map_err(unavailable)?;
        let (owner, generation, revision, value) = unique_owner(&rows)?;
        if tenant != owner {
            return Err(Error::Forbidden);
        }
        if *revision == Some(0) {
            return Err(Error::Unavailable);
        }
        Ok(SessionDocument {
            revision: SessionRevision {
                generation: *generation,
                number: revision.unwrap_or_default(),
            },
            value: value.clone(),
        })
    }

    async fn compare_exchange(
        &self,
        tenant: &str,
        sid: &str,
        expected_revision: SessionRevision,
        value: Value,
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        // Same lock order as the session store. Serialize with creation and
        // deletion, then fence the write against the revision read by the caller.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(advisory_lock_key(&self.project, sid))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let owners = sqlx::query_as::<_, (String, i64, bool)>(
            "SELECT h.tenant_id, h.document_generation, EXISTS(
                 SELECT 1 FROM session_documents d
                 WHERE (d.tenant_id,d.project_id,d.session_id) = (h.tenant_id,h.project_id,h.session_id)
                   AND d.purpose=$3 AND d.revision=0)
             FROM session_headers h
             WHERE h.project_id=$1 AND h.session_id=$2 LIMIT 2 FOR UPDATE OF h",
        )
        .bind(&self.project)
        .bind(sid)
        .bind(&self.purpose)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let (owner, generation, blocked) = unique_owner(&owners)?;
        if owner != tenant {
            return Err(Error::Forbidden);
        }
        if *blocked {
            return Err(Error::Unavailable);
        }
        if expected_revision.generation != *generation {
            return Err(Error::Conflict);
        }
        let query = if expected_revision.number == 0 {
            sqlx::query(
                "INSERT INTO session_documents (tenant_id,project_id,session_id,purpose,payload,revision)
                 VALUES ($1,$2,$3,$4,$5,1) ON CONFLICT DO NOTHING",
            )
        } else {
            sqlx::query(
                "UPDATE session_documents SET payload=$5, revision=revision+1
                 WHERE tenant_id=$1 AND project_id=$2 AND session_id=$3 AND purpose=$4 AND revision=$6",
            )
        };
        let query = query
            .bind(tenant)
            .bind(&self.project)
            .bind(sid)
            .bind(&self.purpose)
            .bind(value);
        let query = if expected_revision.number == 0 {
            query
        } else {
            query.bind(expected_revision.number)
        };
        if query
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected()
            != 1
        {
            return Err(Error::Conflict);
        }
        tx.commit().await.map_err(unavailable)
    }
}
