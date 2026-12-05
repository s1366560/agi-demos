//! PostgreSQL SpillStore bound to an already-authorized host scope.
//! This adapter does not install its own schema or authorize any caller.

use std::sync::Arc;

use agistack_core::agent::spill::{validate_spill_key, SpillStorePort, MAX_BLOB_BYTES};
use agistack_core::{CoreError, CoreResult};
use async_trait::async_trait;
use sqlx::PgPool;

const MAX_SCOPE_BYTES: usize = 32 * 1024 * 1024;
const MAX_SCOPE_ENTRIES: i64 = 256;

#[derive(Clone)]
pub struct PgSpillStore {
    pool: PgPool,
    scope: [String; 3],
    budget: i64,
}

impl PgSpillStore {
    pub fn for_authorized_scope(
        pool: PgPool,
        tenant: impl Into<String>,
        project: impl Into<String>,
        account: impl Into<String>,
        byte_budget: usize,
    ) -> CoreResult<Self> {
        let scope = [tenant.into(), project.into(), account.into()];
        for id in &scope {
            validate_spill_key(id, "scope")?;
        }
        if !(1..=MAX_SCOPE_BYTES).contains(&byte_budget) {
            return Err(storage("invalid scope byte budget"));
        }
        Ok(Self {
            pool,
            scope,
            budget: byte_budget as i64,
        })
    }
}

fn storage(error: impl std::fmt::Display) -> CoreError {
    CoreError::Storage(format!("postgres spill store: {error}"))
}

#[async_trait]
impl SpillStorePort for PgSpillStore {
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
        validate_spill_key(session_id, spill_id)?;
        if content.len() > MAX_BLOB_BYTES {
            return Err(storage("blob byte limit exceeded"));
        }
        let [tenant, project, account] = &self.scope;
        let mut tx = self.pool.begin().await.map_err(storage)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        sqlx::query(
            "INSERT INTO public.agistack_spill_scopes_v1 (tenant_id, project_id, account_id, max_bytes)
             VALUES ($1, $2, $3, $4) ON CONFLICT (tenant_id, project_id, account_id) DO NOTHING",
        ).bind(tenant).bind(project).bind(account).bind(self.budget).execute(&mut *tx).await.map_err(storage)?;

        // Serialize capacity checks by scope even when the two blob IDs differ.
        let budget: i64 = sqlx::query_scalar(
            "SELECT max_bytes FROM public.agistack_spill_scopes_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(project)
        .bind(account)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;
        if budget != self.budget {
            return Err(storage(
                "configured budget differs from persisted scope budget",
            ));
        }

        let existing: Option<bool> = sqlx::query_scalar(
            "SELECT content = $6 FROM public.agistack_spill_blobs_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND spill_id=$5",
        ).bind(tenant).bind(project).bind(account).bind(session_id).bind(spill_id)
            .bind(content.as_bytes()).fetch_optional(&mut *tx).await.map_err(storage)?;
        if let Some(equal) = existing {
            return if equal {
                tx.commit().await.map_err(storage)
            } else {
                Err(storage("spill identity already has different content"))
            };
        }

        let (count, used): (i64, i64) = sqlx::query_as(
            "SELECT count(*), COALESCE(sum(octet_length(content)), 0)
             FROM public.agistack_spill_blobs_v1 WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3",
        ).bind(tenant).bind(project).bind(account).fetch_one(&mut *tx).await.map_err(storage)?;
        if count >= MAX_SCOPE_ENTRIES || used.saturating_add(content.len() as i64) > budget {
            return Err(storage("scope quota exhausted"));
        }
        sqlx::query(
            "INSERT INTO public.agistack_spill_blobs_v1 (tenant_id, project_id, account_id, session_id, spill_id, content)
             VALUES ($1, $2, $3, $4, $5, $6)",
        ).bind(tenant).bind(project).bind(account).bind(session_id).bind(spill_id)
            .bind(content.as_bytes()).execute(&mut *tx).await.map_err(storage)?;
        tx.commit().await.map_err(storage)
    }

    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        validate_spill_key(session_id, spill_id)?;
        let [tenant, project, account] = &self.scope;
        let stored: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT content FROM public.agistack_spill_blobs_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND spill_id=$5
             AND octet_length(content) <= $6",
        ).bind(tenant).bind(project).bind(account).bind(session_id).bind(spill_id).bind(MAX_BLOB_BYTES as i32)
            .fetch_optional(&self.pool).await.map_err(storage)?;
        stored
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map(Arc::from)
                    .map_err(|_| storage("persisted spill is not UTF-8"))
            })
            .transpose()
    }
}
