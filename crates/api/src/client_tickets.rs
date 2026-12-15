//! A browser import can send cookies, but cannot attach a custom Authorization header.
//! Only the client module and combo GET handlers consult this store.
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use agistack_vault_auth::{verify_session_token, AuthClaims};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};

use crate::contracts_host::ClientBootGraphDto;
use crate::state::ApiState;

const COOKIE: &str = "agistack_modules";
const TTL: u64 = 120;
const MAX_TICKETS: usize = 2048;

#[derive(Clone, Default)]
pub(crate) struct AssetTickets(Arc<Mutex<VecDeque<Ticket>>>);

struct Ticket {
    key: String,
    session: AuthClaims,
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
    let current = now()?;
    let jwt = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let session = verify_session_token(jwt.trim(), &state.jwt_secret, current)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    verify_membership(state, &session)?;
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
    let loopback = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<axum::http::uri::Authority>().ok())
        .is_some_and(|a| matches!(a.host(), "localhost" | "127.0.0.1" | "[::1]"));
    let secure = if loopback { "" } else { "; Secure" };
    let value = HeaderValue::from_str(&format!(
        "{COOKIE}={key}; Max-Age={age}; Path=/api/v1/plugins/; HttpOnly; SameSite=Strict{secure}"
    ))
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut tickets = state
        .asset_tickets
        .0
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tickets.retain(|t| t.valid_until > current);
    if tickets.len() >= MAX_TICKETS {
        tickets.pop_front();
    }
    tickets.push_back(Ticket {
        key,
        session,
        valid_until,
        revisions,
    });
    Ok(value)
}

pub(crate) struct AssetAccess(Option<Arc<BTreeMap<String, String>>>);
impl AssetAccess {
    pub(crate) fn resolve(state: &ApiState, headers: &HeaderMap) -> Result<Self, StatusCode> {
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
            return Ok(Self(None));
        }
        let current = now()?;
        let key = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|h| h.split(';'))
            .filter_map(|s| s.trim().split_once('='))
            .find(|(name, _)| *name == COOKIE)
            .map(|(_, v)| v)
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let (session, revisions) = {
            let tickets = state
                .asset_tickets
                .0
                .lock()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            let ticket = tickets
                .iter()
                .rev()
                .find(|t| t.key == key && t.valid_until > current)
                .ok_or(StatusCode::UNAUTHORIZED)?;
            (ticket.session.clone(), Arc::clone(&ticket.revisions))
        };
        verify_membership(state, &session)?;
        Ok(Self(Some(revisions)))
    }

    pub(crate) fn permits(&self, id: &str, revision: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|rows| rows.get(id).is_some_and(|allowed| allowed == revision))
    }
}
