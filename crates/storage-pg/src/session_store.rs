//! Multi-tenant PostgreSQL [`SessionPersistencePort`] (full 20/20 parity) and
//! [`SessionLeasePort`] with composite `(tenant_id, project_id, session_id)` isolation,
//! O(1) tail sequence verification, distributed epoch lease fencing, and Postgres
//! `tsvector` full-text search.

use agistack_core::agent::session::{
    SessionEventEnvelope, SessionHeader, SessionMetaUpdate, SessionPersistencePort, SessionSeq,
};
use agistack_core::agent::session_lease::{SessionLeasePort, SessionLeaseToken};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use crate::session_store_leases::{
    acquire_lease_tx, header_from_row, release_lease_tx, renew_lease_tx, PgScope,
};
use crate::session_store_ops::{
    append_events_tx, create_header_if_absent_tx, delete_session_tx, fork_session_tx,
    load_events_range_query, rename_session_tx, search_sessions_query, update_session_meta_tx,
    write_header_tx,
};
use crate::sql_util::{normalize_project, normalize_tenant, now_epoch_ms};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgSessionLease {
    pub session_id: String,
    pub lease_owner: String,
    pub lease_epoch: i64,
    pub lease_expires_at_ms: i64,
}

impl From<SessionLeaseToken> for PgSessionLease {
    fn from(token: SessionLeaseToken) -> Self {
        Self {
            session_id: token.session_id,
            lease_owner: token.owner,
            lease_epoch: token.epoch,
            lease_expires_at_ms: token.expires_at_ms,
        }
    }
}

impl From<PgSessionLease> for SessionLeaseToken {
    fn from(lease: PgSessionLease) -> Self {
        Self {
            session_id: lease.session_id,
            owner: lease.lease_owner,
            epoch: lease.lease_epoch,
            expires_at_ms: lease.lease_expires_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgSessionSearchHit {
    pub session_id: String,
    pub seq: SessionSeq,
    pub headline: String,
}

#[derive(Clone)]
pub struct PgSessionStore {
    pool: PgPool,
    lease_pool: PgPool,
    tenant_scope: Option<String>,
    project_id: String,
    bound_lease: Option<SessionLeaseToken>,
}

impl PgSessionStore {
    /// Construct a session store fixed to `(tenant_id, project_id)`.
    pub fn new(pool: PgPool, tenant_id: impl Into<String>, project_id: impl Into<String>) -> Self {
        Self {
            lease_pool: pool.clone(),
            pool,
            tenant_scope: Some(normalize_tenant(&tenant_id.into())),
            project_id: normalize_project(&project_id.into()),
            bound_lease: None,
        }
    }

    /// Construct a multi-tenant session store scoped to `project_id` that resolves
    /// each session's `tenant_id` dynamically from `session_headers`.
    pub fn multi_tenant(pool: PgPool, project_id: impl Into<String>) -> Self {
        Self {
            lease_pool: pool.clone(),
            pool,
            tenant_scope: None,
            project_id: normalize_project(&project_id.into()),
            bound_lease: None,
        }
    }

    /// Attach a dedicated connection pool reserved exclusively for lease heartbeats.
    pub fn with_lease_pool(mut self, lease_pool: PgPool) -> Self {
        self.lease_pool = lease_pool;
        self
    }

    /// Return a cloned handle whose `append_events*` writes are fenced by `lease`.
    pub fn with_bound_lease(&self, lease: SessionLeaseToken) -> Self {
        let mut cloned = self.clone();
        cloned.bound_lease = Some(lease);
        cloned
    }

    pub fn tenant_scope(&self) -> Option<&str> {
        self.tenant_scope.as_deref()
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    fn scope(&self) -> PgScope<'_> {
        PgScope {
            pool: &self.pool,
            tenant_scope: self.tenant_scope.as_deref(),
            project_id: &self.project_id,
        }
    }

    fn lease_scope(&self) -> PgScope<'_> {
        PgScope {
            pool: &self.lease_pool,
            tenant_scope: self.tenant_scope.as_deref(),
            project_id: &self.project_id,
        }
    }

    /// Acquire a fenced distributed writer lease for a session (advances `lease_epoch + 1`).
    pub async fn acquire_lease(
        &self,
        session_id: &str,
        owner: &str,
        now_ms: i64,
        ttl_ms: i64,
    ) -> CoreResult<Option<PgSessionLease>> {
        let token =
            acquire_lease_tx(self.lease_scope(), session_id, None, owner, now_ms, ttl_ms).await?;
        Ok(token.map(PgSessionLease::from))
    }

    /// Renew an active writer lease at its exact `epoch` without advancing `lease_epoch`.
    pub async fn renew_lease(
        &self,
        session_id: &str,
        owner: &str,
        epoch: i64,
        now_ms: i64,
        ttl_ms: i64,
    ) -> CoreResult<Option<PgSessionLease>> {
        let token = renew_lease_tx(
            self.lease_scope(),
            session_id,
            None,
            owner,
            epoch,
            now_ms,
            ttl_ms,
        )
        .await?;
        Ok(token.map(PgSessionLease::from))
    }

    /// Release a lease only if both `owner` and `epoch` match (fenced release).
    pub async fn release_lease(
        &self,
        session_id: &str,
        owner: &str,
        epoch: i64,
    ) -> CoreResult<bool> {
        release_lease_tx(self.lease_scope(), session_id, None, owner, epoch).await
    }

    /// Full-text search across project sessions via Postgres `tsvector` GIN index.
    pub async fn search_sessions(
        &self,
        query: &str,
        limit: i64,
    ) -> CoreResult<Vec<PgSessionSearchHit>> {
        let hits = search_sessions_query(
            self.scope(),
            query,
            None,
            usize::try_from(limit.max(0)).unwrap_or(0),
        )
        .await?;
        Ok(hits
            .into_iter()
            .map(|(session_id, seq, headline)| PgSessionSearchHit {
                session_id,
                seq,
                headline,
            })
            .collect())
    }
}

#[async_trait]
impl SessionLeasePort for PgSessionStore {
    async fn acquire_session_lease(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        owner: &str,
        now_ms: i64,
        ttl_ms: i64,
    ) -> CoreResult<Option<SessionLeaseToken>> {
        acquire_lease_tx(
            self.lease_scope(),
            session_id,
            expected_tenant,
            owner,
            now_ms,
            ttl_ms,
        )
        .await
    }

    async fn renew_session_lease(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        owner: &str,
        epoch: i64,
        now_ms: i64,
        ttl_ms: i64,
    ) -> CoreResult<Option<SessionLeaseToken>> {
        renew_lease_tx(
            self.lease_scope(),
            session_id,
            expected_tenant,
            owner,
            epoch,
            now_ms,
            ttl_ms,
        )
        .await
    }

    async fn release_session_lease(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        owner: &str,
        epoch: i64,
    ) -> CoreResult<bool> {
        release_lease_tx(
            self.lease_scope(),
            session_id,
            expected_tenant,
            owner,
            epoch,
        )
        .await
    }

    async fn append_events_with_lease(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        lease: &SessionLeaseToken,
        now_ms: i64,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        append_events_tx(
            self.scope(),
            session_id,
            expected_tenant,
            Some(lease),
            now_ms,
            events,
        )
        .await
    }
}

#[async_trait]
impl SessionPersistencePort for PgSessionStore {
    fn session_project_id(&self) -> &str {
        &self.project_id
    }

    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        append_events_tx(
            self.scope(),
            session_id,
            None,
            self.bound_lease.as_ref(),
            now_epoch_ms(),
            events,
        )
        .await
    }

    async fn append_events_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        append_events_tx(
            self.scope(),
            session_id,
            Some(expected_tenant),
            self.bound_lease.as_ref(),
            now_epoch_ms(),
            events,
        )
        .await
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        load_events_range_query(self.scope(), session_id, 0, None).await
    }

    async fn load_events_range(
        &self,
        session_id: &str,
        start_seq: SessionSeq,
        end_seq_exclusive: Option<SessionSeq>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        load_events_range_query(self.scope(), session_id, start_seq, end_seq_exclusive).await
    }

    async fn read_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
        let rows = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "SELECT session_id, tenant_id, format_version, parent_session_id,
                        inherited_event_count, agent_preset, title, workspace_root, workspace_binding,
                        pinned, archived, created_at_ms, updated_at_ms, visibility
                 FROM session_headers
                 WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
            )
            .bind(scope)
            .bind(&self.project_id)
            .bind(session_id)
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query(
                "SELECT session_id, tenant_id, format_version, parent_session_id,
                        inherited_event_count, agent_preset, title, workspace_root, workspace_binding,
                        pinned, archived, created_at_ms, updated_at_ms, visibility
                 FROM session_headers
                 WHERE project_id = $1 AND session_id = $2
                 LIMIT 2",
            )
            .bind(&self.project_id)
            .bind(session_id)
            .fetch_all(&self.pool)
            .await
        }
        .map_err(|e| CoreError::Storage(format!("pg read header: {e}")))?;

        if rows.len() > 1 {
            return Err(CoreError::Storage("ambiguous project session".into()));
        }
        rows.first().map(header_from_row).transpose()
    }

    async fn write_header(&self, header: &SessionHeader) -> CoreResult<()> {
        write_header_tx(self.scope(), header).await
    }

    async fn create_header_if_absent(&self, header: &SessionHeader) -> CoreResult<bool> {
        create_header_if_absent_tx(self.scope(), header).await
    }

    async fn fork_session_zero_copy(
        &self,
        parent_id: &str,
        child_id: &str,
        inherited_event_count: u64,
        now_ms: u64,
    ) -> CoreResult<bool> {
        fork_session_tx(
            self.scope(),
            parent_id,
            None,
            child_id,
            inherited_event_count,
            now_ms,
        )
        .await
    }

    async fn fork_session_zero_copy_for_tenant(
        &self,
        parent_session_id: &str,
        expected_tenant: &str,
        child_session_id: &str,
        inherited_event_count: u64,
        now_ms: u64,
    ) -> CoreResult<bool> {
        fork_session_tx(
            self.scope(),
            parent_session_id,
            Some(expected_tenant),
            child_session_id,
            inherited_event_count,
            now_ms,
        )
        .await
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        let rows = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "SELECT session_id FROM session_headers
                 WHERE tenant_id = $1 AND project_id = $2 AND visibility=''
                 ORDER BY pinned DESC, updated_at_ms DESC, session_id ASC",
            )
            .bind(scope)
            .bind(&self.project_id)
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query(
                "SELECT session_id FROM session_headers h
                 WHERE project_id = $1 AND visibility=''
                   AND NOT EXISTS (SELECT 1 FROM session_headers peer
                     WHERE peer.project_id=h.project_id AND peer.session_id=h.session_id
                       AND peer.tenant_id<>h.tenant_id)
                 ORDER BY pinned DESC, updated_at_ms DESC, session_id ASC",
            )
            .bind(&self.project_id)
            .fetch_all(&self.pool)
            .await
        }
        .map_err(|e| CoreError::Storage(format!("pg list sessions: {e}")))?;

        Ok(rows.into_iter().map(|r| r.get("session_id")).collect())
    }

    async fn search_sessions(
        &self,
        query: &str,
        limit: usize,
    ) -> CoreResult<Vec<(String, u64, String)>> {
        search_sessions_query(self.scope(), query, None, limit).await
    }

    async fn search_sessions_for_tenant(
        &self,
        query: &str,
        tenant_id: &str,
        limit: usize,
    ) -> CoreResult<Vec<(String, u64, String)>> {
        search_sessions_query(self.scope(), query, Some(tenant_id), limit).await
    }

    async fn rename_session(&self, session_id: &str, title: &str, now_ms: u64) -> CoreResult<bool> {
        rename_session_tx(self.scope(), session_id, None, title, now_ms).await
    }

    async fn rename_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        title: &str,
        now_ms: u64,
    ) -> CoreResult<bool> {
        rename_session_tx(
            self.scope(),
            session_id,
            Some(expected_tenant),
            title,
            now_ms,
        )
        .await
    }

    async fn update_session_meta(
        &self,
        session_id: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        update_session_meta_tx(self.scope(), session_id, None, update, now_ms).await
    }

    async fn update_session_meta_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        update_session_meta_tx(
            self.scope(),
            session_id,
            Some(expected_tenant),
            update,
            now_ms,
        )
        .await
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        delete_session_tx(self.scope(), session_id, None).await
    }

    async fn delete_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        delete_session_tx(self.scope(), session_id, Some(expected_tenant)).await
    }

    async fn list_session_headers(&self) -> CoreResult<Vec<SessionHeader>> {
        let rows = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "SELECT session_id, tenant_id, format_version, parent_session_id,
                        inherited_event_count, agent_preset, title, workspace_root, workspace_binding,
                        pinned, archived, created_at_ms, updated_at_ms, visibility
                 FROM session_headers
                 WHERE tenant_id = $1 AND project_id = $2 AND visibility=''
                 ORDER BY pinned DESC, updated_at_ms DESC, session_id ASC",
            )
            .bind(scope)
            .bind(&self.project_id)
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query(
                "SELECT session_id, tenant_id, format_version, parent_session_id,
                        inherited_event_count, agent_preset, title, workspace_root, workspace_binding,
                        pinned, archived, created_at_ms, updated_at_ms, visibility
                 FROM session_headers h
                 WHERE project_id = $1 AND visibility=''
                   AND NOT EXISTS (SELECT 1 FROM session_headers peer
                     WHERE peer.project_id=h.project_id AND peer.session_id=h.session_id
                       AND peer.tenant_id<>h.tenant_id)
                 ORDER BY pinned DESC, updated_at_ms DESC, session_id ASC",
            )
            .bind(&self.project_id)
            .fetch_all(&self.pool)
            .await
        }
        .map_err(|e| CoreError::Storage(format!("pg list session headers: {e}")))?;

        rows.iter().map(header_from_row).collect()
    }
}
