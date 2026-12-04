//! Durable quota for an explicitly selected external object transport.
//! This ledger stores no object bodies and does not implement SpillStorePort.
//! Never use two independent backend quotas for the same live scope.

use agistack_core::{agent::spill::MAX_BLOB_BYTES, CoreError, CoreResult};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

const MAX_SCOPE_BYTES: usize = 32 * 1024 * 1024;
const MAX_SCOPE_ENTRIES: i64 = 256;

#[derive(Clone)]
pub struct PgSpillReservations {
    pool: PgPool,
    scope: [String; 3],
    namespace: String,
    budget: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReservationState {
    Pending,
    Confirmed,
}

/// Identity required to read a confirmed object's bytes after restart.
#[derive(Debug, Eq, PartialEq)]
pub struct ConfirmedSpill {
    content_bytes: i64,
    content_sha256: Vec<u8>,
}

impl ConfirmedSpill {
    pub fn matches(&self, body: &str) -> bool {
        self.content_bytes == body.len() as i64 && self.content_sha256 == fingerprint(body)
    }
}

fn fingerprint(body: &str) -> [u8; 32] {
    Sha256::digest(body.as_bytes()).into()
}

fn error(reason: impl std::fmt::Display) -> CoreError {
    CoreError::Storage(format!("postgres spill reservation: {reason}"))
}

fn validate_id(value: &str) -> CoreResult<()> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(error("invalid external spill identity"));
    }
    Ok(())
}

fn validate_body(session: &str, spill: &str, body: &str) -> CoreResult<()> {
    validate_id(session)?;
    validate_id(spill)?;
    if body.len() > MAX_BLOB_BYTES {
        return Err(error("blob byte limit exceeded"));
    }
    Ok(())
}

impl PgSpillReservations {
    /// Caller is the trusted host after project/account authorization. Namespace
    /// must identify one stable bucket/keyspace; do not remap it to another store.
    pub fn bind_authorized_scope(
        pool: PgPool,
        tenant: String,
        project: String,
        account: String,
        namespace: String,
        budget: usize,
    ) -> CoreResult<Self> {
        for id in [&tenant, &project, &account, &namespace] {
            validate_id(id)?;
        }
        if !(1..=MAX_SCOPE_BYTES).contains(&budget) {
            return Err(error("invalid scope byte budget"));
        }
        Ok(Self {
            pool,
            scope: [tenant, project, account],
            namespace,
            budget: budget as i64,
        })
    }

    /// Reserve capacity before an external PUT. Pending reservations remain
    /// charged across reconnects and errors; this API intentionally cannot
    /// abandon them based on timeout or an uncertain server response.
    pub async fn reserve(
        &self,
        session: &str,
        spill: &str,
        body: &str,
    ) -> CoreResult<ReservationState> {
        validate_body(session, spill, body)?;
        let digest = fingerprint(body);
        let bytes = body.len() as i64;
        let [tenant, project, account] = &self.scope;
        let mut tx = self.pool.begin().await.map_err(error)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .map_err(error)?;
        sqlx::query(
            "INSERT INTO public.agistack_spill_reservation_scopes_v1
              (tenant_id, project_id, account_id, storage_namespace, max_bytes)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id, project_id, account_id) DO NOTHING",
        )
        .bind(tenant)
        .bind(project)
        .bind(account)
        .bind(&self.namespace)
        .bind(self.budget)
        .execute(&mut *tx)
        .await
        .map_err(error)?;

        // Different session IDs still contend for the same capacity. FOR UPDATE
        // makes both initial reservations and retries serialize per scope.
        let (namespace, budget): (String, i64) = sqlx::query_as(
            "SELECT storage_namespace, max_bytes FROM public.agistack_spill_reservation_scopes_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(project)
        .bind(account)
        .fetch_one(&mut *tx)
        .await
        .map_err(error)?;
        if namespace != self.namespace || budget != self.budget {
            return Err(error(
                "configured namespace or budget differs from persisted scope",
            ));
        }

        let existing: Option<(bool, bool)> = sqlx::query_as(
            "SELECT content_bytes=$6 AND content_sha256=$7, confirmed
             FROM public.agistack_spill_reservations_v1
             WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4 AND spill_id=$5",
        ).bind(tenant).bind(project).bind(account).bind(session).bind(spill).bind(bytes)
            .bind(digest.as_slice()).fetch_optional(&mut *tx).await.map_err(error)?;
        if let Some((same_content, confirmed)) = existing {
            if !same_content {
                return Err(error(
                    "spill identity already reserved for different content",
                ));
            }
            tx.commit().await.map_err(error)?;
            return Ok(if confirmed {
                ReservationState::Confirmed
            } else {
                ReservationState::Pending
            });
        }

        let (count, used): (i64, i64) = sqlx::query_as(
            "SELECT count(*), COALESCE(sum(content_bytes), 0)::bigint
             FROM public.agistack_spill_reservations_v1 WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3",
        ).bind(tenant).bind(project).bind(account).fetch_one(&mut *tx).await.map_err(error)?;
        if count >= MAX_SCOPE_ENTRIES || used.saturating_add(bytes) > budget {
            return Err(error("scope quota exhausted"));
        }
        sqlx::query(
            "INSERT INTO public.agistack_spill_reservations_v1
              (tenant_id, project_id, account_id, session_id, spill_id, content_bytes, content_sha256)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        ).bind(tenant).bind(project).bind(account).bind(session).bind(spill).bind(bytes)
            .bind(digest.as_slice()).execute(&mut *tx).await.map_err(error)?;
        tx.commit().await.map_err(error)?;
        Ok(ReservationState::Pending)
    }

    /// Trusted transport callback only: pass bytes confirmed for this exact
    /// key (conditional PUT acknowledged or matching bytes read back).
    /// No failed/uncertain response may call this transition.
    pub async fn confirm_verified_object(
        &self,
        session: &str,
        spill: &str,
        verified_body: &str,
    ) -> CoreResult<()> {
        validate_body(session, spill, verified_body)?;
        let [tenant, project, account] = &self.scope;
        let updated = sqlx::query(
            "UPDATE public.agistack_spill_reservations_v1 AS r SET confirmed=TRUE
             FROM public.agistack_spill_reservation_scopes_v1 AS s
             WHERE r.tenant_id=s.tenant_id AND r.project_id=s.project_id AND r.account_id=s.account_id
             AND r.tenant_id=$1 AND r.project_id=$2 AND r.account_id=$3 AND r.session_id=$4 AND r.spill_id=$5
             AND s.storage_namespace=$6 AND s.max_bytes=$7 AND r.content_bytes=$8 AND r.content_sha256=$9",
        ).bind(tenant).bind(project).bind(account).bind(session).bind(spill).bind(&self.namespace)
            .bind(self.budget).bind(verified_body.len() as i64).bind(fingerprint(verified_body).as_slice())
            .execute(&self.pool).await.map_err(error)?;
        if updated.rows_affected() != 1 {
            return Err(error(
                "verified object does not match a reservation in this scope",
            ));
        }
        Ok(())
    }

    /// Read gate for eventual object-store integration. A pending or missing
    /// entry is invisible; confirmed bytes must still be checked with matches.
    pub async fn confirmed_identity(
        &self,
        session: &str,
        spill: &str,
    ) -> CoreResult<Option<ConfirmedSpill>> {
        validate_id(session)?;
        validate_id(spill)?;
        let [tenant, project, account] = &self.scope;
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT r.content_bytes, r.content_sha256 FROM public.agistack_spill_reservations_v1 AS r
             JOIN public.agistack_spill_reservation_scopes_v1 AS s USING (tenant_id, project_id, account_id)
             WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.account_id=$3 AND r.session_id=$4 AND r.spill_id=$5
             AND s.storage_namespace=$6 AND s.max_bytes=$7 AND r.confirmed",
        ).bind(tenant).bind(project).bind(account).bind(session).bind(spill).bind(&self.namespace)
            .bind(self.budget).fetch_optional(&self.pool).await.map_err(error)?;
        Ok(row.map(|(content_bytes, content_sha256)| ConfirmedSpill {
            content_bytes,
            content_sha256,
        }))
    }
}
