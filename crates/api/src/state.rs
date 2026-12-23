//! Pure Host `ApiState` owning strictly the 5 Host responsibilities:
//! 1. Plugin lifecycle (`PluginManager` + `HostKernel`)
//! 2. UI assembly (`PluginManager::ui_assembly`)
//! 3. Event-driven IPC & event management (`HostKernel::events`)
//! 4. Dynamic route & WebSocket registration (`HostKernel::routes` + `HostWsRegistry`)
//! 5. Security, permissions, users, and tenants (`TenantUserStore` + `PermissionGrantTable`)

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use agistack_plugins::PluginManager;
use agistack_runtime::{EffectStack, HostKernel, PrincipalContext, RouteAuthMode};
use agistack_vault_auth::{verify_session_token, TenantRole, TenantUserStore};
use async_trait::async_trait;
use axum::extract::ws::WebSocket;
use futures::future::BoxFuture;

use crate::metrics::HostMetrics;
use crate::ws_ticket::WsTicketStore;

/// Pluggable async readiness check (e.g. PostgreSQL `SELECT 1`) evaluated by `GET /ready`.
#[async_trait]
pub trait ReadinessCheck: Send + Sync {
    async fn check(&self) -> Result<(), String>;
}

/// Result of authenticating a WebSocket upgrade request via one-time `?ticket=` or headers.
pub enum WsAuthOutcome {
    Authenticated(PrincipalContext),
    InvalidTicket,
    Unauthenticated,
}

pub type PluginWsHandler = Arc<
    dyn Fn(WebSocket, BTreeMap<String, String>, PrincipalContext) -> BoxFuture<'static, ()>
        + Send
        + Sync,
>;

struct WsRouteEntry {
    plugin_id: String,
    relative_path: String,
    segments: Vec<String>,
    auth: RouteAuthMode,
    permission: Option<String>,
    handler: PluginWsHandler,
}

pub struct MatchedWsRoute {
    pub plugin_id: String,
    pub relative_path: String,
    pub path_params: BTreeMap<String, String>,
    pub auth: RouteAuthMode,
    pub permission: Option<String>,
    pub handler: PluginWsHandler,
}

/// Dynamic WebSocket handler registry strictly isolated under `/api/v1/p/{plugin_id}/*`.
#[derive(Clone, Default)]
pub struct HostWsRegistry {
    entries: Arc<RwLock<Vec<WsRouteEntry>>>,
}

impl HostWsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        plugin_id: impl Into<String>,
        relative_path: impl Into<String>,
        auth: RouteAuthMode,
        permission: Option<String>,
        handler: PluginWsHandler,
        effects: &EffectStack,
    ) {
        let plugin_id = plugin_id.into();
        let relative_path = relative_path.into();
        let segments: Vec<String> = relative_path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if let Ok(mut guard) = self.entries.write() {
            guard.retain(|e| !(e.plugin_id == plugin_id && e.relative_path == relative_path));
            guard.push(WsRouteEntry {
                plugin_id: plugin_id.clone(),
                relative_path: relative_path.clone(),
                segments,
                auth,
                permission,
                handler,
            });
        }
        let entries = Arc::clone(&self.entries);
        effects.push_sync(move || {
            if let Ok(mut guard) = entries.write() {
                guard.retain(|e| !(e.plugin_id == plugin_id && e.relative_path == relative_path));
            }
        });
    }

    pub fn match_ws(&self, plugin_id: &str, relative_path: &str) -> Option<MatchedWsRoute> {
        let parts: Vec<&str> = relative_path.split('/').filter(|s| !s.is_empty()).collect();
        let guard = self.entries.read().ok()?;
        for entry in guard.iter() {
            if entry.plugin_id != plugin_id || entry.segments.len() != parts.len() {
                continue;
            }
            let mut params = BTreeMap::new();
            let mut matched = true;
            for (tpl, actual) in entry.segments.iter().zip(parts.iter()) {
                if let Some(name) = tpl.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                    params.insert(name.to_string(), (*actual).to_string());
                } else if tpl != actual {
                    matched = false;
                    break;
                }
            }
            if matched {
                return Some(MatchedWsRoute {
                    plugin_id: entry.plugin_id.clone(),
                    relative_path: entry.relative_path.clone(),
                    path_params: params,
                    auth: entry.auth,
                    permission: entry.permission.clone(),
                    handler: Arc::clone(&entry.handler),
                });
            }
        }
        None
    }
}

/// Zero-dependency broadcast shutdown signal backed by `tokio::sync::watch`.
#[derive(Clone)]
pub struct ShutdownSignal {
    tx: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Default for ShutdownSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownSignal {
    pub fn new() -> Self {
        let (tx, _) = tokio::sync::watch::channel(false);
        Self { tx: Arc::new(tx) }
    }

    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.tx.subscribe()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

/// Pure Host Axum application state (zero business domain service fields).
#[derive(Clone)]
pub struct ApiState {
    pub project_id: String,
    pub profile: String,
    pub kernel: HostKernel,
    pub plugin_manager: Arc<PluginManager>,
    pub identity: Arc<TenantUserStore>,
    pub ws_registry: HostWsRegistry,
    pub ws_tickets: WsTicketStore,
    pub network_policy: Arc<crate::network_policy::HostNetworkPolicyManager>,
    pub(crate) asset_tickets: crate::client_tickets::AssetTickets,
    /// Required bearer/IPC token for desktop mode (`--profile desktop`).
    pub ipc_secret: Option<String>,
    /// When true in cloud mode, enforces signed HMAC session tokens or `as_sk_` API keys.
    pub require_auth: bool,
    pub jwt_secret: Vec<u8>,
    /// Allowed CORS origins (from profile config). Empty restricts to local loopback origins.
    pub cors_origins: Vec<String>,
    /// Guards one-time registration of the Host `cloud_edge.device.changed` revocation subscriber.
    pub(crate) device_revoke_hook_attached: Arc<AtomicBool>,
    /// Process-wide graceful shutdown signal closed on SIGTERM/SIGINT so WS and SSE streams drain cleanly.
    pub shutdown: ShutdownSignal,
    /// Decoupled pre-drain flag flipped immediately on SIGTERM before stopping listeners.
    pub draining: Arc<AtomicBool>,
    /// Optional external readiness probe (e.g. Cloud PostgreSQL `SELECT 1`).
    pub readiness_check: Option<Arc<dyn ReadinessCheck>>,
    /// When true, `GET /ready` returns `503` until default plugin bootstrap reaches `Completed`.
    pub require_plugin_bootstrap_ready: bool,
    /// Process-local Prometheus counters and active WS/SSE connection gauges.
    pub metrics: Arc<HostMetrics>,
    /// When true (multi-replica Cloud mode), emits deterministic `det-{version}-{digest}`
    /// plugin generation tokens across pods instead of process-local `{BOOT}-{seq}`.
    pub deterministic_plugin_generations: bool,
    /// Optional authoritative SaaS tenant suspension and concurrency quota guard.
    pub governance_guard: Option<Arc<dyn crate::governance::TenantGovernanceGuard>>,
}

fn ephemeral_csprng_secret() -> Vec<u8> {
    let mut key = Vec::with_capacity(32);
    key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    key
}

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

impl ApiState {
    pub fn new(
        profile: impl Into<String>,
        kernel: HostKernel,
        plugin_manager: Arc<PluginManager>,
        identity: Arc<TenantUserStore>,
    ) -> Self {
        let profile = profile.into();
        let network_policy =
            Arc::new(crate::network_policy::HostNetworkPolicyManager::for_profile(&profile));
        Self {
            profile,
            project_id: "default".into(),
            kernel,
            plugin_manager,
            identity,
            ws_registry: HostWsRegistry::new(),
            ws_tickets: WsTicketStore::new(),
            network_policy,
            asset_tickets: Default::default(),
            ipc_secret: None,
            require_auth: false,
            jwt_secret: ephemeral_csprng_secret(),
            cors_origins: Vec::new(),
            device_revoke_hook_attached: Arc::new(AtomicBool::new(false)),
            shutdown: ShutdownSignal::new(),
            draining: Arc::new(AtomicBool::new(false)),
            readiness_check: None,
            require_plugin_bootstrap_ready: false,
            metrics: Arc::new(HostMetrics::new()),
            deterministic_plugin_generations: false,
            governance_guard: None,
        }
    }

    pub fn with_governance_guard(
        mut self,
        guard: Arc<dyn crate::governance::TenantGovernanceGuard>,
    ) -> Self {
        self.governance_guard = Some(guard);
        self
    }

    pub fn with_shutdown_token(mut self, shutdown: ShutdownSignal) -> Self {
        self.shutdown = shutdown;
        self
    }

    pub fn with_readiness_check(mut self, check: Arc<dyn ReadinessCheck>) -> Self {
        self.readiness_check = Some(check);
        self
    }

    pub fn with_require_plugin_bootstrap_ready(mut self, required: bool) -> Self {
        self.require_plugin_bootstrap_ready = required;
        self
    }

    pub fn mark_draining(&self) {
        self.draining.store(true, Ordering::Release);
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    pub fn with_ws_registry(mut self, ws_registry: HostWsRegistry) -> Self {
        self.ws_registry = ws_registry;
        self
    }

    pub fn with_ws_tickets(mut self, ws_tickets: WsTicketStore) -> Self {
        self.ws_tickets = ws_tickets;
        self
    }

    pub fn with_asset_ticket_backend(
        mut self,
        backend: Arc<dyn crate::client_tickets::AssetTicketBackend>,
    ) -> Self {
        self.asset_tickets = self.asset_tickets.with_backend(backend);
        self
    }

    pub fn with_deterministic_plugin_generations(mut self, enabled: bool) -> Self {
        self.deterministic_plugin_generations = enabled;
        self
    }

    pub fn with_ipc_secret(mut self, secret: impl Into<String>) -> Self {
        self.ipc_secret = Some(secret.into());
        self
    }

    pub fn with_require_auth(mut self, enabled: bool) -> Self {
        self.require_auth = enabled;
        self
    }

    pub fn with_jwt_secret(mut self, secret: Vec<u8>) -> Self {
        self.jwt_secret = secret;
        self
    }

    pub fn with_cors_origins(mut self, origins: Vec<String>) -> Self {
        self.cors_origins = origins;
        self
    }

    /// Recheck membership when accepting a credential or consuming a ticket.
    /// API keys and device tokens can delegate a role below the user's current role.
    /// Sessions require a fresh login after a role change in either direction.
    pub(crate) fn has_current_membership(&self, principal: &PrincipalContext) -> bool {
        if !matches!(
            principal.auth_method.as_str(),
            "jwt" | "api_key" | "device_token"
        ) {
            return true;
        }
        let Ok(Some(current)) = self
            .identity
            .get_membership_role(&principal.tenant_id, &principal.user_id)
        else {
            return false;
        };
        let Some(role) = TenantRole::parse(&principal.role) else {
            return false;
        };
        if matches!(principal.auth_method.as_str(), "api_key" | "device_token") {
            role <= current
        } else {
            role == current
        }
    }

    fn authenticated_member(&self, mut principal: PrincipalContext) -> Option<PrincipalContext> {
        if !self.has_current_membership(&principal) {
            return None;
        }
        principal.permissions = self
            .kernel
            .permissions()
            .effective_permissions_for_role(&principal.role);
        Some(principal)
    }

    /// Resolve authenticated [`PrincipalContext`] from Desktop IPC secret, Cloud JWT,
    /// or `as_sk_` API key headers (failing closed when credentials are required and invalid).
    ///
    /// Long-lived credentials are NEVER accepted in URL query parameters.
    pub fn resolve_principal(
        &self,
        auth_header: Option<&str>,
        ipc_header: Option<&str>,
        api_key_header: Option<&str>,
        path: &str,
    ) -> Option<PrincipalContext> {
        let bearer = auth_header
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim);

        // 1. Desktop one-shot CSPRNG IPC secret enforcement (constant-time comparison).
        if let Some(expected) = &self.ipc_secret {
            let valid = bearer.is_some_and(|v| constant_time_str_eq(v, expected))
                || ipc_header
                    .map(str::trim)
                    .is_some_and(|v| constant_time_str_eq(v, expected));
            return if valid {
                Some(PrincipalContext::local_desktop())
            } else {
                None
            };
        }

        // 2. Attempt explicit token resolution whenever a credential header is presented.
        let candidate = bearer
            .or_else(|| api_key_header.map(str::trim))
            .filter(|t| !t.is_empty());

        if let Some(token) = candidate {
            if token.starts_with("as_sk_") {
                if let Some(verified) = self.identity.verify_api_key(token) {
                    return self.authenticated_member(PrincipalContext {
                        tenant_id: verified.tenant_id,
                        user_id: verified.user_id,
                        email: String::new(),
                        role: verified.role.as_str().into(),
                        permissions: Default::default(),
                        auth_method: "api_key".into(),
                    });
                }
                if self.require_auth {
                    return None;
                }
            } else if token.starts_with("as_dev_") {
                if let Some(verified) = self.identity.verify_device_token(token) {
                    return self.authenticated_member(PrincipalContext {
                        tenant_id: verified.tenant_id,
                        user_id: verified.user_id,
                        email: String::new(),
                        role: verified.role.as_str().into(),
                        permissions: Default::default(),
                        auth_method: "device_token".into(),
                    });
                }
                if self.require_auth {
                    return None;
                }
            } else {
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if let Ok(claims) = verify_session_token(token, &self.jwt_secret, now_secs) {
                    return self.authenticated_member(PrincipalContext {
                        tenant_id: claims.tenant_id,
                        user_id: claims.user_id,
                        email: claims.email,
                        role: claims.role.as_str().into(),
                        permissions: Default::default(),
                        auth_method: "jwt".into(),
                    });
                }
                if self.require_auth {
                    return None;
                }
            }
        }

        // 3. Strictly scoped Host bootstrap endpoints exempt from Cloud bearer enforcement
        // (never matches arbitrary plugin routes ending with `/auth/login`).
        if path == "/auth/login"
            || path == "/api/v1/auth/login"
            || path == "/profile"
            || path == "/api/v1/profile"
        {
            return Some(PrincipalContext::anonymous("default"));
        }

        if self.require_auth {
            return None;
        }

        // Preserve local development permissions without attesting that
        // this unauthenticated request passed Desktop's one-shot IPC check.
        Some(PrincipalContext {
            auth_method: "local_dev".into(),
            ..PrincipalContext::local_desktop()
        })
    }

    /// Resolve a WebSocket upgrade principal from a single-use `?ticket=` query parameter
    /// or standard auth headers.
    ///
    /// Fail-closed: if `?ticket=` is present and empty, unknown, expired, or replayed,
    /// ALWAYS returns [`WsAuthOutcome::InvalidTicket`] without falling back to headers,
    /// `require_auth == false`, or local desktop defaults.
    pub fn resolve_ws_principal(
        &self,
        auth_header: Option<&str>,
        ipc_header: Option<&str>,
        api_key_header: Option<&str>,
        query_ticket: Option<&str>,
        path: &str,
    ) -> WsAuthOutcome {
        if let Some(raw_ticket) = query_ticket {
            return match self
                .ws_tickets
                .consume(raw_ticket.trim())
                .filter(|p| self.has_current_membership(p))
            {
                Some(principal) => WsAuthOutcome::Authenticated(principal),
                None => WsAuthOutcome::InvalidTicket,
            };
        }
        match self.resolve_principal(auth_header, ipc_header, api_key_header, path) {
            Some(principal) => WsAuthOutcome::Authenticated(principal),
            None => WsAuthOutcome::Unauthenticated,
        }
    }
}
