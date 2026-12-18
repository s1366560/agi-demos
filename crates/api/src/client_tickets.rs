//! A browser import can send cookies, but cannot attach a custom Authorization header.
//! Only the client module and combo GET handlers consult this store.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use agistack_plugins::ui::UiLeaseOwner;
use agistack_runtime::PrincipalContext;
use agistack_vault_auth::{verify_session_token, AuthClaims};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};

use crate::contracts_host::ClientBootGraphDto;
use crate::state::ApiState;

const COOKIE: &str = "agistack_modules";
const TTL: u64 = 120;
const MAX_TICKETS: usize = 2048;

#[derive(Clone, Default)]
pub(crate) struct AssetTickets {
    tickets: Arc<Mutex<VecDeque<Ticket>>>,
    // A lease renewal and its HTTP ticket form one operation with respect
    // to close. Asset GETs and unrelated boot graphs never wait on this lock.
    pub(crate) leases: Arc<tokio::sync::RwLock<()>>,
}

struct Ticket {
    key: String,
    session: AuthClaims,
    lease: Option<String>,
    valid_until: u64,
    revisions: Arc<BTreeMap<String, String>>,
}

fn now() -> Result<u64, StatusCode> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

fn verify_membership(state: &ApiState, session: &AuthClaims) -> Result<(), StatusCode> {
    if session.session_id.is_empty()
        || state
            .identity
            .get_membership_role(&session.tenant_id, &session.user_id)
            .ok()
            .flatten()
            != Some(session.role)
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

pub(crate) fn issue(
    state: &ApiState,
    headers: &HeaderMap,
    graph: &ClientBootGraphDto,
) -> Result<HeaderValue, StatusCode> {
    issue_for(state, headers, graph, None)
}

fn bearer_session(state: &ApiState, headers: &HeaderMap) -> Result<AuthClaims, StatusCode> {
    let current = now()?;
    let jwt = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let session = verify_session_token(jwt.trim(), &state.jwt_secret, current)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    verify_membership(state, &session)?;
    Ok(session)
}

pub(crate) fn lease_owner(
    state: &ApiState,
    principal: &PrincipalContext,
    headers: &HeaderMap,
) -> Result<UiLeaseOwner, StatusCode> {
    let session_id = match principal.auth_method.as_str() {
        "jwt" => bearer_session(state, headers)?.session_id,
        "local_ipc" | "local_dev" => String::new(),
        _ => return Err(StatusCode::UNAUTHORIZED),
    };
    Ok(UiLeaseOwner::new(&state.project_id, principal, &session_id))
}

fn cookie_name(lease: Option<&str>) -> String {
    lease.map_or_else(|| COOKIE.into(), |id| format!("{COOKIE}_{id}"))
}

fn asset_cookie(
    headers: &HeaderMap,
    lease: Option<&str>,
    key: &str,
    age: u64,
) -> Result<HeaderValue, StatusCode> {
    let loopback = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<axum::http::uri::Authority>().ok())
        .is_some_and(|a| matches!(a.host(), "localhost" | "127.0.0.1" | "[::1]"));
    let secure = if loopback { "" } else { "; Secure" };
    let name = cookie_name(lease);
    HeaderValue::from_str(&format!(
        "{name}={key}; Max-Age={age}; Path=/api/v1/plugins/; HttpOnly; SameSite=Strict{secure}"
    ))
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

pub(crate) fn issue_for(
    state: &ApiState,
    headers: &HeaderMap,
    graph: &ClientBootGraphDto,
    lease: Option<&str>,
) -> Result<HeaderValue, StatusCode> {
    let session = bearer_session(state, headers)?;
    let current = now()?;
    let valid_until = (current + TTL).min(session.expires_at_secs);
    let age = valid_until.saturating_sub(current);
    if age == 0 {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let key = agistack_vault_auth::secrets::try_generate_urlsafe_token(32)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let revisions = Arc::new(
        graph
            .plugins
            .iter()
            .map(|p| (p.plugin_id.clone(), p.rev.clone()))
            .collect(),
    );
    let value = asset_cookie(headers, lease, &key, age)?;
    let mut tickets = state
        .asset_tickets
        .tickets
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tickets.retain(|t| t.valid_until > current);
    if tickets.len() >= MAX_TICKETS {
        tickets.pop_front();
    }
    tickets.push_back(Ticket {
        key,
        session,
        lease: lease.map(str::to_owned),
        valid_until,
        revisions,
    });
    Ok(value)
}

/// Revoke every rotation of a released lease. Logout covers the entire
/// authenticated session, including its ordinary boot-graph ticket.
pub(crate) fn revoke(
    state: &ApiState,
    headers: &HeaderMap,
    lease: Option<&str>,
) -> Result<Vec<HeaderValue>, StatusCode> {
    let session = bearer_session(state, headers)?;
    let mut expired = BTreeSet::new();
    // A successfully released lease can still have a browser cookie after
    // the Host restarted or an earlier ticket was evicted from the cache.
    expired.insert(lease.map(str::to_owned));
    let current = now()?;
    let mut tickets = state
        .asset_tickets
        .tickets
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tickets.retain(|ticket| {
        let remove = ticket.session.session_id == session.session_id
            && ticket.session.user_id == session.user_id
            && ticket.session.tenant_id == session.tenant_id
            && (lease.is_none() || ticket.lease.as_deref() == lease);
        if remove {
            expired.insert(ticket.lease.clone());
        }
        !remove
    });
    if lease.is_none() {
        // A restored window may have transferred the same lease to a new
        // login. Its cookie shares the old name but belongs to that login.
        for ticket in tickets
            .iter()
            .filter(|t| t.valid_until > current && t.lease.is_some())
        {
            expired.remove(&ticket.lease);
        }
    }
    drop(tickets);
    expired
        .into_iter()
        .map(|id| asset_cookie(headers, id.as_deref(), "", 0))
        .collect()
}

pub(crate) struct AssetAccess(Option<Arc<BTreeMap<String, String>>>);
impl AssetAccess {
    pub(crate) fn resolve(state: &ApiState, headers: &HeaderMap) -> Result<Self, StatusCode> {
        Self::resolve_for(state, headers, None).map(|(access, _)| access)
    }

    pub(crate) fn leased(
        state: &ApiState,
        headers: &HeaderMap,
        lease: &str,
    ) -> Result<(Self, UiLeaseOwner), StatusCode> {
        let (access, owner) = Self::resolve_for(state, headers, Some(lease))?;
        Ok((access, owner.ok_or(StatusCode::UNAUTHORIZED)?))
    }

    fn resolve_for(
        state: &ApiState,
        headers: &HeaderMap,
        lease: Option<&str>,
    ) -> Result<(Self, Option<UiLeaseOwner>), StatusCode> {
        if headers.contains_key(header::AUTHORIZATION)
            || headers.contains_key("x-api-key")
            || headers.contains_key("x-agistack-ipc-secret")
            || !state.require_auth
        {
            let value = |name: &str| headers.get(name).and_then(|h| h.to_str().ok());
            let principal = state
                .resolve_principal(
                    value("authorization"),
                    value("x-agistack-ipc-secret"),
                    value("x-api-key"),
                    "/api/v1/plugins/",
                )
                .ok_or(StatusCode::UNAUTHORIZED)?;
            if principal.auth_method == "none" {
                return Err(StatusCode::UNAUTHORIZED);
            }
            let owner = lease
                .map(|_| lease_owner(state, &principal, headers))
                .transpose()?;
            return Ok((Self(None), owner));
        }
        let current = now()?;
        let expected = cookie_name(lease);
        let key = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|h| h.split(';'))
            .filter_map(|s| s.trim().split_once('='))
            .find(|(name, _)| *name == expected)
            .map(|(_, v)| v)
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let (session, revisions) = {
            let tickets = state
                .asset_tickets
                .tickets
                .lock()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            let ticket = tickets
                .iter()
                .rev()
                .find(|t| t.key == key && t.valid_until > current && t.lease.as_deref() == lease)
                .ok_or(StatusCode::UNAUTHORIZED)?;
            (ticket.session.clone(), Arc::clone(&ticket.revisions))
        };
        verify_membership(state, &session)?;
        let owner = lease.map(|_| {
            UiLeaseOwner::from_parts(
                &state.project_id,
                &session.tenant_id,
                &session.user_id,
                session.role.as_str(),
                "jwt",
                &session.session_id,
            )
        });
        Ok((Self(Some(revisions)), owner))
    }

    pub(crate) fn permits(&self, id: &str, revision: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|rows| rows.get(id).is_some_and(|allowed| allowed == revision))
    }
}
