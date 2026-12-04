//! Scoped PostgreSQL SessionSurface adapter. Does not authorize callers or
//! create schema. Only trusted host composition may supply an authorized scope.

use agistack_core::agent::session::{SessionEventEnvelope, SessionPersistencePort};
use agistack_core::{CoreError, CoreResult};
use async_trait::async_trait;
use sqlx::{types::Json, PgPool};
mod team_task_view;
pub use team_task_view::{TeamTaskForkProof, TeamTaskRead, TeamTaskReadRow, TeamTaskReadView};

#[derive(Clone)]
pub struct PgSessionSurfaceStore {
    pool: PgPool,
    tenant_id: String,
    project_id: String,
    account_id: String,
}

impl PgSessionSurfaceStore {
    /// Bind authored operations to the exact scope already authorized by the
    /// host. Callers cannot override any part of the scope with a session ID.
    pub fn for_authorized_scope(
        pool: PgPool,
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        account_id: impl Into<String>,
    ) -> CoreResult<Self> {
        let store = Self {
            pool,
            tenant_id: tenant_id.into(),
            project_id: project_id.into(),
            account_id: account_id.into(),
        };
        for value in [&store.tenant_id, &store.project_id, &store.account_id] {
            if value.trim().is_empty() {
                return Err(storage("tenant, project and account scope are required"));
            }
        }
        Ok(store)
    }
}

fn storage(error: impl std::fmt::Display) -> CoreError {
    CoreError::Storage(format!("postgres session surface: {error}"))
}

#[async_trait]
impl SessionPersistencePort for PgSessionSurfaceStore {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        let Some(first) = events.first() else {
            return Ok(());
        };
        let start = i64::try_from(first.seq).map_err(storage)?;
        let end = start
            .checked_add(i64::try_from(events.len()).map_err(storage)?)
            .ok_or_else(|| storage("sequence exhausted"))?;
        for (offset, event) in events.iter().enumerate() {
            if first.seq.checked_add(offset as u64) != Some(event.seq) {
                return Err(storage("append batch is not contiguous"));
            }
        }
        let mut tx = self.pool.begin().await.map_err(storage)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        sqlx::query(
            "INSERT INTO public.agistack_session_surface_heads_v1
             (tenant_id, project_id, account_id, session_id, next_seq) VALUES ($1, $2, $3, $4, 0)
             ON CONFLICT (tenant_id, project_id, account_id, session_id) DO NOTHING",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(&self.account_id)
        .bind(session_id)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;

        // Advance the exact scoped head only at the expected position. PostgreSQL
        // waits for a conflicting writer and rechecks this predicate before update.
        // The head and rows become visible together at commit; no preallocated
        // sequence can appear after a later position is already visible.
        let advanced = sqlx::query(
            "UPDATE public.agistack_session_surface_heads_v1 SET next_seq = $6
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND next_seq=$5",
        )
        .bind(&self.tenant_id).bind(&self.project_id).bind(&self.account_id).bind(session_id)
        .bind(start).bind(end).execute(&mut *tx).await.map_err(storage)?;
        if advanced.rows_affected() != 1 {
            return Err(storage(format!("append conflict at sequence {start}")));
        }
        for (seq, event) in (start..end).zip(events) {
            sqlx::query(
                "INSERT INTO public.agistack_session_surface_events_v1
                 (tenant_id, project_id, account_id, session_id, seq, envelope_json)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(&self.tenant_id)
            .bind(&self.project_id)
            .bind(&self.account_id)
            .bind(session_id)
            .bind(seq)
            .bind(Json(event))
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        }
        tx.commit().await.map_err(storage)
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        let rows = sqlx::query_as::<_, (i64, Json<SessionEventEnvelope>)>(
            "SELECT seq, envelope_json FROM public.agistack_session_surface_events_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 ORDER BY seq",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(&self.account_id)
        .bind(session_id)
        .fetch_all(&self.pool)
        .await
        .map_err(storage)?;
        rows.into_iter()
            .enumerate()
            .map(|(index, (seq, Json(event)))| {
                if u64::try_from(seq).ok() != Some(event.seq) || event.seq != index as u64 {
                    return Err(storage("persisted session sequence is inconsistent"));
                }
                Ok(event)
            })
            .collect()
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        sqlx::query_scalar(
            "SELECT session_id FROM public.agistack_session_surface_heads_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND next_seq > 0 ORDER BY session_id",
        )
        .bind(&self.tenant_id).bind(&self.project_id).bind(&self.account_id)
        .fetch_all(&self.pool).await.map_err(storage)
    }
}
