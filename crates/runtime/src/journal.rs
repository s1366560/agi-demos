//! Opaque, owner-scoped journal and transactional state. No SQL or driver handles
//! escape the native adapters. Background authority is minted only from due rows.
use crate::{
    EffectState, HostKernel, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use async_trait::async_trait;
use std::sync::{Arc, RwLock};

pub const JOURNAL_CAPABILITY: &str = "storage:journal:self";

pub trait ScopedIdentityPort: Send + Sync {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext>;
}

#[derive(Clone, Default)]
pub(crate) struct JournalPorts {
    storage: Arc<RwLock<Option<Arc<dyn ScopedJournalPort>>>>,
    identity: Arc<RwLock<Option<Arc<dyn ScopedIdentityPort>>>>,
}

impl HostKernel {
    pub fn attach_journal_port(&self, port: Arc<dyn ScopedJournalPort>) {
        if let Ok(mut slot) = self.journal.storage.write() {
            *slot = Some(port);
        }
    }

    pub fn attach_identity_port(&self, identity: Arc<dyn ScopedIdentityPort>) {
        if let Ok(mut slot) = self.journal.identity.write() {
            *slot = Some(identity);
        }
    }
}

#[derive(Clone, Debug)]
pub struct JournalEntry {
    pub category: String,
    pub seq: i64,
    pub channel: String,
    pub item: String,
    pub body: String,
}

#[derive(Default)]
pub struct JournalBatch {
    pub expected_revision: i64,
    pub due: Option<i64>,
    pub body: String,
    pub append: Vec<JournalEntry>,
    pub trim: Vec<(String, String, i64)>,
    /// Exclusive deadline checked against storage time under the write lock.
    pub expires_at: Option<i64>,
}

#[derive(Default)]
pub struct JournalQuery {
    pub category: String,
    pub second_category: Option<String>,
    pub channel: String,
    pub item: String,
    pub after: i64,
    pub through: i64,
    pub reverse: bool,
    pub limit: i64,
}

#[derive(Clone, Debug)]
pub struct DueKey {
    pub due: i64,
    pub tenant: String,
    pub user: String,
}

#[derive(Clone)]
pub struct JournalScope {
    pub plugin: String,
    pub tenant: String,
    pub user: String,
    /// Native writers recheck this after waiting for the transaction lock
    /// and immediately before COMMIT, including for spawn_blocking operations.
    pub check: Arc<dyn Fn() -> bool + Send + Sync>,
}

#[async_trait]
pub trait ScopedJournalPort: Send + Sync {
    /// Whether independent Host processes can compete for the same due work.
    fn shared_scheduling(&self) -> bool {
        false
    }

    async fn load(&self, scope: JournalScope) -> RuntimeResult<Option<(i64, String)>>;
    async fn page(
        &self,
        scope: JournalScope,
        filter: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>>;
    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>>;
    async fn compare_and_append(
        &self,
        scope: JournalScope,
        batch: JournalBatch,
    ) -> RuntimeResult<bool>;
}

fn denied() -> RuntimeError {
    RuntimeError::Other("journal authority unavailable".into())
}

impl ScopedHostApi {
    fn current_identity(&self, tenant: &str, user: &str) -> RuntimeResult<PrincipalContext> {
        if self.effects().state() != EffectState::Active || tenant.is_empty() || user.is_empty() {
            return Err(denied());
        }
        let identity = self
            .kernel
            .journal
            .identity
            .read()
            .ok()
            .and_then(|v| v.clone())
            .ok_or_else(denied)?;
        identity
            .principal_for(tenant, user)
            .filter(|p| p.tenant_id == tenant && p.user_id == user)
            .ok_or_else(denied)
    }

    /// Only principals used with a live, granted background operation may
    /// be revalidated. Other plugins cannot probe the host membership store.
    pub fn verify_identity(&self, p: &PrincipalContext) -> RuntimeResult<()> {
        let permissions = &self.manifest.permissions;
        if !permissions
            .required
            .iter()
            .chain(&permissions.optional)
            .any(|cap| {
                matches!(
                    cap.as_str(),
                    JOURNAL_CAPABILITY | crate::sandbox_duplex::DUPLEX_CAPABILITY
                ) && self.require_capability(&p.tenant_id, cap).is_ok()
            })
        {
            return Err(denied());
        }
        let member = self.current_identity(&p.tenant_id, &p.user_id)?;
        let method_ok = match p.auth_method.as_str() {
            "system" | "local_ipc" => member.auth_method == "local_ipc",
            "event_bus" | "event_bus_superadmin" | "api_key" | "jwt" => {
                member.auth_method != "local_ipc"
            }
            _ => false,
        };
        let restricted_key = matches!(p.auth_method.as_str(), "api_key" | "event_bus")
            && matches!(member.role.as_str(), "admin" | "owner")
            && p.role == "member";
        if method_ok && (p.role == member.role || restricted_key) {
            Ok(())
        } else {
            Err(denied())
        }
    }

    /// The provider must both own this topic and be fully activated.
    pub fn provider_ready(&self, provider: &str, topic: &str) -> bool {
        self.effects().state() == EffectState::Active
            && self
                .require_capability(self.mount_tenant(), &format!("event:request:{topic}"))
                .is_ok()
            && self.kernel.active_manifest(provider).is_some_and(|m| {
                m.events
                    .handles
                    .iter()
                    .any(|spec| crate::topic_matches(&spec.topic, topic))
            })
            && self
                .kernel
                .events()
                .handled_topics_in(self.scope())
                .into_iter()
                .any(|(pattern, owner)| owner == provider && crate::topic_matches(&pattern, topic))
    }

    /// Give a handler access to the *original* event principal's journal.
    /// Binding happens inside the host before the plugin sees the envelope.
    /// Providers supporting legacy read-only commands can operate without
    /// storage. Commands requiring persistence must propagate the error.
    pub fn events_handle_with_journal<F, Fut>(
        &self,
        topic: &str,
        permission: &str,
        handler: F,
    ) -> RuntimeResult<()>
    where
        F: Fn(crate::EventEnvelope, RuntimeResult<ScopedJournal>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = RuntimeResult<serde_json::Value>> + Send + 'static,
    {
        let host = self.clone();
        let permission = permission.to_owned();
        self.events_handle(
            topic,
            Arc::new(move |env| {
                // Preserve EventEnvelope's anti-escalation invariant. The identity
                // port checks local IPC vs. restricted event principals again.
                let principal = env.journal_principal().ok_or_else(denied);
                let bound = host
                    .journal(&permission)
                    .and_then(|j| j.for_principal(&principal?));
                Box::pin(handler(env, bound))
            }),
        )
    }

    /// Supply a bail hook with the journal of the original event principal.
    /// A handler may ignore unavailable storage only for local-only paths.
    pub fn events_handle_bail_with_journal<F, Fut>(
        &self,
        topic: &str,
        priority: i32,
        permission: &str,
        handler: F,
    ) -> RuntimeResult<()>
    where
        F: Fn(crate::EventEnvelope, RuntimeResult<ScopedJournal>) -> Fut + Send + Sync + 'static,
        Fut:
            std::future::Future<Output = RuntimeResult<Option<serde_json::Value>>> + Send + 'static,
    {
        let host = self.clone();
        let permission = permission.to_owned();
        self.events_handle_bail(
            topic,
            priority,
            Arc::new(move |env| {
                let bound = host
                    .journal(&permission)
                    .and_then(|j| j.for_principal(&env.journal_principal().ok_or_else(denied)?));
                Box::pin(handler(env, bound))
            }),
        )
    }

    /// Bind the journal to an authenticated WebSocket before a handler can
    /// see or modify its session. Recheck this binding on every journal use.
    pub fn ws_register_with_journal<F, Fut>(&self, path: &str, handler: F) -> RuntimeResult<()>
    where
        F: Fn(crate::PluginWsSession, RuntimeResult<ScopedJournal>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let permission = self.route_journal_permission("WS", path)?.to_owned();
        let host = self.clone();
        self.ws_register(
            path,
            crate::RouteAuthMode::Required,
            Some(permission.clone()),
            Arc::new(move |session| {
                let bound = host
                    .journal(&permission)
                    .and_then(|j| j.for_principal(&session.principal));
                Box::pin(handler(session, bound))
            }),
        )?;
        Ok(())
    }

    fn route_journal_permission(&self, method: &str, path: &str) -> RuntimeResult<&str> {
        self.manifest
            .routes
            .iter()
            .find(|r| {
                r.method.eq_ignore_ascii_case(method)
                    && r.path == path
                    && r.auth == crate::RouteAuthMode::Required
            })
            .and_then(|r| r.permission.as_deref())
            .ok_or_else(denied)
    }

    /// Bind the journal here, before the plugin receives the authenticated
    /// route request. No public constructor accepts tenant or user claims.
    pub fn routes_register_journal<F, Fut>(
        &self,
        method: &str,
        path: &str,
        handler: F,
    ) -> RuntimeResult<()>
    where
        F: Fn(crate::routes::PluginHttpRequest, ScopedJournal) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = crate::routes::PluginHttpResponse> + Send + 'static,
    {
        self.journal(self.route_journal_permission(method, path)?)?;
        self.routes_register_with_journal(method, path, move |req, journal| {
            let result = journal.map(|bound| handler(req, bound));
            async move {
                match result {
                    Ok(fut) => fut.await,
                    Err(_) => {
                        crate::routes::PluginHttpResponse::error(403, "journal access denied")
                    }
                }
            }
        })
    }

    /// Like routes_register_journal but allows legacy operations that have
    /// no journal dependency to handle unavailable storage explicitly.
    pub fn routes_register_with_journal<F, Fut>(
        &self,
        method: &str,
        path: &str,
        handler: F,
    ) -> RuntimeResult<()>
    where
        F: Fn(crate::routes::PluginHttpRequest, RuntimeResult<ScopedJournal>) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: std::future::Future<Output = crate::routes::PluginHttpResponse> + Send + 'static,
    {
        let permission = self.route_journal_permission(method, path)?.to_owned();
        let host = self.clone();
        self.routes_register(
            method,
            path,
            Arc::new(move |req| {
                let bound = host
                    .journal(&permission)
                    .and_then(|j| j.for_principal(&req.principal));
                Box::pin(handler(req, bound))
            }),
        )?;
        Ok(())
    }

    pub fn journal(&self, permission: &str) -> RuntimeResult<ScopedJournal> {
        if !self
            .manifest
            .permissions
            .declares
            .iter()
            .any(|d| d.id == permission)
        {
            return Err(denied());
        }
        self.require_capability(self.mount_tenant(), JOURNAL_CAPABILITY)?;
        let storage = self
            .kernel
            .journal
            .storage
            .read()
            .ok()
            .and_then(|v| v.clone())
            .ok_or_else(denied)?;
        Ok(ScopedJournal {
            port: storage,
            plugin: self.resource_id.clone(),
            policy: Policy::Host {
                host: Arc::new(self.clone()),
                permission: permission.to_string(),
                principal: None,
            },
        })
    }
}

#[derive(Clone)]
enum Policy {
    Host {
        host: Arc<ScopedHostApi>,
        permission: String,
        principal: Option<PrincipalContext>,
    },
    /// Owned by the embedding application, never constructed by ScopedHostApi.
    Owned,
}

#[derive(Clone)]
pub struct ScopedJournal {
    port: Arc<dyn ScopedJournalPort>,
    plugin: String,
    policy: Policy,
}

impl ScopedJournal {
    pub fn shared_scheduling(&self) -> bool {
        self.port.shared_scheduling()
    }

    /// For a standalone caller supplying its own, isolated storage. A hosted
    /// plugin cannot access the HostKernel's backend through this constructor.
    pub fn owned(plugin: &str, port: Arc<dyn ScopedJournalPort>) -> Self {
        Self {
            port,
            plugin: plugin.into(),
            policy: Policy::Owned,
        }
    }

    /// Reauthorize the same authenticated caller for another permission
    /// declared by this plugin. Neither tenant nor actor is caller-supplied.
    pub fn with_permission(&self, permission: &str) -> RuntimeResult<Self> {
        let Policy::Host { host, .. } = &self.policy else {
            return Err(denied());
        };
        host.journal(permission)?
            .for_principal(&self.bound_principal()?)
    }

    pub(crate) fn tool_principal(
        &self,
        env: &crate::EventEnvelope,
        scope: &crate::ScopePath,
        bus: &crate::HostEventBus,
    ) -> RuntimeResult<PrincipalContext> {
        let Policy::Host { host, .. } = &self.policy else {
            return Err(denied());
        };
        let p = self.bound_principal()?;
        let sid = env.payload["session_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(denied)?;
        if !host.kernel.events().same_instance(bus)
            || env.source_plugin != self.plugin
            || env.tenant_id != p.tenant_id
            || env.user_id != format!("session:{sid}")
            || env.caller_superadmin
            || env.caller_auth_method != "session_tool"
            || !env.topic.starts_with("tools.invoke.")
            || *scope != crate::ScopePath::for_session(&p.tenant_id, sid)
        {
            return Err(denied());
        }
        Ok(p)
    }

    fn for_principal(&self, p: &PrincipalContext) -> RuntimeResult<Self> {
        let mut bound = self.clone();
        if let Policy::Host {
            host,
            permission,
            principal,
        } = &mut bound.policy
        {
            if principal.is_some() {
                return Err(denied());
            }
            let mut p = p.clone();
            p.permissions.clear();
            host.verify_identity(&p)?;
            host.require_capability(&p.tenant_id, JOURNAL_CAPABILITY)?;
            host.check_principal_permission(&p, permission)?;
            *principal = Some(p);
        }
        Ok(bound)
    }

    /// Revalidate the original grant after waiting on a queue or an actor.
    pub fn check(&self, tenant: &str, user: &str) -> RuntimeResult<()> {
        if let Policy::Host {
            host,
            permission,
            principal,
        } = &self.policy
        {
            let p = principal
                .as_ref()
                .filter(|p| p.tenant_id == tenant && p.user_id == user)
                .ok_or_else(denied)?;
            host.require_capability(tenant, JOURNAL_CAPABILITY)?;
            host.verify_identity(p)?;
            host.check_principal_permission(p, permission)?;
        }
        Ok(())
    }

    /// Return only the identity already authenticated by the route or due
    /// scan. Standalone and unbound handles cannot mint an event principal.
    pub fn bound_principal(&self) -> RuntimeResult<PrincipalContext> {
        let Policy::Host {
            principal: Some(p), ..
        } = &self.policy
        else {
            return Err(denied());
        };
        self.check(&p.tenant_id, &p.user_id)?;
        let mut principal = p.clone();
        principal.email.clear();
        Ok(principal)
    }

    /// Restart has no incoming HTTP request. Recheck the exact operation
    /// against the currently installed guest using only the journal owner.
    pub async fn verify_recovery_route(&self, path: &str) -> RuntimeResult<()> {
        let principal = self.bound_principal()?;
        let Policy::Host {
            host, permission, ..
        } = &self.policy
        else {
            return Err(denied());
        };
        if host.route_journal_permission("POST", path)? != permission {
            return Err(denied());
        }
        host.check_operation(&principal, &format!("route:register:{path}"))
            .await?;
        self.check(&principal.tenant_id, &principal.user_id)
    }

    fn scope(&self, tenant: &str, user: &str) -> RuntimeResult<JournalScope> {
        self.check(tenant, user)?;
        let j = self.clone();
        let (t, u) = (tenant.to_owned(), user.to_owned());
        Ok(JournalScope {
            plugin: self.plugin.clone(),
            tenant: t.clone(),
            user: u.clone(),
            check: Arc::new(move || j.check(&t, &u).is_ok()),
        })
    }

    pub async fn load(&self, tenant: &str, user: &str) -> RuntimeResult<Option<(i64, String)>> {
        let result = self.port.load(self.scope(tenant, user)?).await?;
        self.check(tenant, user)?;
        Ok(result)
    }

    pub async fn page(
        &self,
        tenant: &str,
        user: &str,
        query: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>> {
        if !(1..=1024).contains(&query.limit) {
            return Err(denied());
        }
        let rows = self.port.page(self.scope(tenant, user)?, query).await?;
        self.check(tenant, user)?;
        Ok(rows)
    }

    pub async fn compare_and_append(
        &self,
        tenant: &str,
        user: &str,
        batch: JournalBatch,
    ) -> RuntimeResult<bool> {
        self.port
            .compare_and_append(self.scope(tenant, user)?, batch)
            .await
    }

    pub async fn due(
        &self,
        now: i64,
        after: Option<DueCursor>,
    ) -> RuntimeResult<(Vec<(DueKey, Self)>, Option<DueCursor>)> {
        if let Policy::Host {
            host, principal, ..
        } = &self.policy
        {
            if principal.is_some() || host.effects().state() != EffectState::Active {
                return Err(denied());
            }
            host.require_capability("*", JOURNAL_CAPABILITY)?;
        }
        let rows = self.port.due(&self.plugin, now, after.map(|a| a.0)).await?;
        let cursor = rows
            .last()
            .filter(|_| rows.len() == 128)
            .cloned()
            .map(DueCursor);
        let mut batch = Vec::new();
        for key in rows {
            let scoped = match &self.policy {
                Policy::Host { host, .. } => {
                    let Ok(p) = host.current_identity(&key.tenant, &key.user) else {
                        continue;
                    };
                    let Ok(bound) = self.for_principal(&p) else {
                        continue;
                    };
                    bound
                }
                Policy::Owned => self.clone(),
            };
            batch.push((key, scoped));
        }
        Ok((batch, cursor))
    }
}

/// A continuation token does not expose identities skipped during authorization.
pub struct DueCursor(DueKey);
