//! Admission and publication share a short critical section. Running tasks
//! retain only the rows that are *actually replaced* while they are alive.
//! Ordinary edits, grant checks and unrelated plugins stay live.
use super::*;
use crate::routes::RouteEntry;
use crate::volatile::SettingsEntry;
use crate::ws_routes::WsRouteEntry;
use crate::HostKernel;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::future::{poll_fn, Future};
use std::ops::Deref;
use std::sync::{atomic::AtomicBool, Mutex, Weak};

type Rows = BTreeMap<(ScopePath, String), Arc<Retired>>;
type Admissions = Mutex<Vec<Weak<Task>>>;
type BoundRoutes<T> = (Weak<Registry<Vec<T>>>, Vec<T>);

pub(super) enum ExecutionView<'a> {
    Borrowed(&'a EventBusInner),
    Cached(Arc<EventBusInner>),
}

impl Deref for ExecutionView<'_> {
    type Target = EventBusInner;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(inner) => inner,
            Self::Cached(inner) => inner,
        }
    }
}

struct CachedExecutionView {
    live_ptr: usize,
    live_gen: u64,
    retired_gen: u64,
    view: Arc<EventBusInner>,
}

#[derive(Default, Clone)]
pub(super) struct Executions(Arc<Admissions>);

struct Task {
    bus: Weak<Admissions>,
    tenant: String,
    platform_origin: bool,
    principal: Option<PrincipalContext>,
    scopes: Mutex<BTreeSet<ScopePath>>,
    previous: Mutex<Rows>,
    retired_gen: AtomicU64,
    cached_view: Mutex<Option<CachedExecutionView>>,
    callbacks: Mutex<BTreeMap<String, HandlerEntry>>,
    cleanup: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    model: Option<crate::HostModelBinding>,
}

impl Drop for Task {
    fn drop(&mut self) {
        let actions = self.cleanup.get_mut().unwrap_or_else(|e| e.into_inner());
        while let Some(action) = actions.pop() {
            action();
        }
    }
}

struct Retired {
    activation: Option<u64>,
    effects: EffectStack,
    parent: EffectStack,
    revoked: AtomicBool,
    events: EventLayer,
    projections: BTreeMap<String, Arc<RegisteredProjection>>,
    routes: BoundRoutes<RouteEntry>,
    ws_routes: BoundRoutes<WsRouteEntry>,
    settings: Option<SettingsEntry>,
    grants: Vec<String>,
    cleanup_executor: Arc<std::sync::OnceLock<publish::EmitSpawner>>,
    executor: Arc<std::sync::OnceLock<publish::EmitSpawner>>,
}

impl Drop for Retired {
    fn drop(&mut self) {
        let cleanup = crate::host_api::release_retired(&self.parent, self.effects.clone());
        if let Some(spawn) = self.cleanup_executor.get().or_else(|| self.executor.get()) {
            spawn(cleanup);
        }
    }
}

/// An in-process lease, never a client-supplied identity or grant. Clones
/// share one task across concurrent tools, callbacks and response streams.
#[derive(Clone)]
pub struct ExecutionBinding(Arc<Task>);

/// Weak identity for caches. It cannot extend a turn or re-enter its grants.
pub struct ExecutionIdentity(Weak<Task>);

impl ExecutionIdentity {
    pub fn is_live(&self) -> bool {
        self.0.strong_count() != 0
    }

    pub fn matches(&self, bus: &HostEventBus) -> bool {
        bus.current_binding()
            .is_some_and(|task| self.0.ptr_eq(&Arc::downgrade(&task.0)))
    }
}

thread_local! {
    static CURRENT: RefCell<Option<ExecutionBinding>> = const { RefCell::new(None) };
}

struct Restore(Option<ExecutionBinding>);
impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.replace(self.0.take());
    }
}

struct CallbackGuard(Weak<Task>, String);

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        if let Some(task) = self.0.upgrade() {
            let entry = task
                .callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.1);
            drop(entry);
        }
    }
}

impl ExecutionBinding {
    /// Private, exact reply address. Never published, enumerated, cloned into
    /// a lifecycle draft, or retained in a retired provider's event layer.
    pub fn register_callback(
        &self,
        owner: &str,
        topic: &str,
        handler: EventRequestHandler,
    ) -> RuntimeResult<impl Drop + use<>> {
        let mut entries = self.0.callbacks.lock().map_err(bus_poisoned)?;
        if topic.is_empty() || topic.contains('*') || entries.contains_key(topic) {
            return Err(RuntimeError::Other("invalid or duplicate callback".into()));
        }
        entries.insert(
            topic.into(),
            HandlerEntry {
                id: Registration::default(),
                owner_plugin: owner.into(),
                authority: Weak::new(),
                handler,
            },
        );
        Ok(CallbackGuard(Arc::downgrade(&self.0), topic.into()))
    }

    pub(super) fn callback(&self, topic: &str) -> Option<HandlerEntry> {
        self.0
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(topic)
            .cloned()
    }

    pub(crate) fn select<T>(&self, operation: impl FnOnce() -> T) -> T {
        let _restore = Restore(CURRENT.replace(Some(self.clone())));
        operation()
    }

    /// Install the lease for each poll, including after an executor hop.
    pub async fn run<F: Future>(&self, future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        poll_fn(|cx| self.select(|| future.as_mut().poll(cx))).await
    }
}

fn current() -> Option<ExecutionBinding> {
    if crate::registry::in_lifecycle_view() {
        return None;
    }
    CURRENT.with_borrow(Clone::clone)
}

impl HostEventBus {
    fn current_binding(&self) -> Option<ExecutionBinding> {
        current().filter(|lease| lease.0.bus.ptr_eq(&Arc::downgrade(&self.executions.0)))
    }

    /// Storage may recheck authorization from a blocking thread. Borrow the
    /// admission for that synchronous check only, never for a queued callback.
    pub(crate) fn execution_check(
        &self,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let Some(binding) = self.current_binding() else {
            return Arc::new(check);
        };
        let admission = Arc::downgrade(&binding.0);
        Arc::new(move || {
            admission
                .upgrade()
                .is_some_and(|task| ExecutionBinding(task).select(&check))
        })
    }

    /// A nested call inherits the original execution, without widening the
    /// authenticated tenant. Lifecycle drafts resolve against their own tables.
    pub fn bind_execution(
        &self,
        scope: &ScopePath,
        principal: &PrincipalContext,
    ) -> RuntimeResult<ExecutionBinding> {
        self.bind_origin(
            scope,
            &principal.tenant_id,
            principal.is_platform_superadmin(),
            (principal.auth_method != "session_tool").then_some(principal),
        )
    }

    /// Harness only, after verifying the stored session owner under its turn
    /// lock. A platform administrator may start a separate, unprivileged turn
    /// for that owner. Nested requests cannot upgrade an existing admission.
    pub fn bind_session_turn(
        &self,
        scope: &ScopePath,
        principal: &PrincipalContext,
    ) -> RuntimeResult<ExecutionBinding> {
        scope.validate().map_err(RuntimeError::Other)?;
        let ScopePath::Session {
            tenant_id,
            session_id,
            ..
        } = scope
        else {
            return Err(RuntimeError::Other("session scope required".into()));
        };
        if tenant_id != &principal.tenant_id
            || principal.user_id != format!("session:{session_id}")
            || principal.auth_method != "session_tool"
            || principal.role != "member"
            || !principal.permissions.is_empty()
        {
            return Err(RuntimeError::Other("invalid session principal".into()));
        }
        if self
            .current_binding()
            .is_some_and(|parent| parent.0.platform_origin && parent.0.tenant != *tenant_id)
        {
            return Ok(self.admit(scope, tenant_id, false, None));
        }
        self.bind_tenant(scope, tenant_id)
    }

    pub(super) fn bind_tenant(
        &self,
        scope: &ScopePath,
        tenant: &str,
    ) -> RuntimeResult<ExecutionBinding> {
        self.bind_origin(scope, tenant, false, None)
    }

    pub(super) fn bind_origin(
        &self,
        scope: &ScopePath,
        tenant: &str,
        platform_origin: bool,
        principal: Option<&PrincipalContext>,
    ) -> RuntimeResult<ExecutionBinding> {
        let tenant = tenant.trim();
        let scope = if *scope == ScopePath::Global {
            ScopePath::for_tenant(tenant)
        } else {
            scope.clone()
        };
        scope.validate().map_err(RuntimeError::Other)?;
        if scope.tenant_id().is_some_and(|id| id != tenant) {
            return Err(RuntimeError::Other(
                "execution tenant does not match scope".into(),
            ));
        }
        if let Some(binding) = self.current_binding() {
            if binding.0.tenant != tenant {
                return Err(RuntimeError::Other("execution cannot change tenant".into()));
            }
            let mut scopes = binding.0.scopes.lock().unwrap_or_else(|e| e.into_inner());
            if !scopes.contains(&scope) {
                scopes.extend(scope.ancestors());
            }
            drop(scopes);
            return Ok(binding);
        }
        Ok(self.admit(&scope, tenant, platform_origin, principal))
    }

    // Publication belongs to the host. A tenant-bound management turn
    // must neither suppress notifications nor route them to its old view.
    pub(crate) async fn publish_lifecycle(&self, scope: &ScopePath, event: EventEnvelope) {
        self.admit(scope, &event.tenant_id, false, None)
            .run(self.publish_in(scope, event))
            .await;
    }

    fn admit(
        &self,
        scope: &ScopePath,
        tenant: &str,
        platform_origin: bool,
        principal: Option<&PrincipalContext>,
    ) -> ExecutionBinding {
        // Select the model at the same boundary as the handlers. A later
        // reconfiguration cannot split a turn across providers or endpoints.
        let mut tasks = self.executions.0.lock().unwrap_or_else(|e| e.into_inner());
        let model = self
            .model_source
            .upgrade()
            .and_then(|r| r.read().ok()?.clone());
        let task = Arc::new(Task {
            model,
            bus: Arc::downgrade(&self.executions.0),
            tenant: tenant.to_owned(),
            platform_origin,
            principal: principal.cloned(),
            scopes: Mutex::new(scope.ancestors().into_iter().collect()),
            previous: Mutex::default(),
            retired_gen: AtomicU64::new(0),
            cached_view: Mutex::new(None),
            callbacks: Mutex::default(),
            cleanup: Mutex::default(),
        });
        tasks.retain(|weak| weak.strong_count() > 0);
        tasks.push(Arc::downgrade(&task));
        ExecutionBinding(task)
    }

    pub(crate) fn activation(&self, host: &HostKernel, row: &str) -> Option<(u64, EffectStack)> {
        // Read the registry first. A concurrent publisher captures old rows
        // before flipping the live pointer, never take its locks in reverse.
        let live = host.context().plugin_registry().activation(row);
        let Some(task) = self.current_binding() else {
            return live;
        };
        let rows = task.0.previous.lock().ok()?;
        let Some(old) = rows.get(&(host.scope().clone(), row.into())) else {
            return live;
        };
        if old.revoked.load(Ordering::Acquire) {
            return None;
        }
        Some((old.activation?, old.effects.clone()))
    }

    pub(crate) fn execution_principal(&self) -> Option<PrincipalContext> {
        self.current_binding()?.0.principal.clone()
    }

    pub(crate) fn on_execution_end(
        &self,
        action: impl FnOnce() + Send + 'static,
    ) -> RuntimeResult<()> {
        let task = self
            .current_binding()
            .ok_or_else(|| RuntimeError::Other("missing execution".into()))?;
        task.0
            .cleanup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(action));
        Ok(())
    }

    pub(crate) fn execution_identity(&self) -> Option<ExecutionIdentity> {
        self.current_binding()
            .map(|b| ExecutionIdentity(Arc::downgrade(&b.0)))
    }

    pub(crate) fn execution_tenant(&self) -> Option<String> {
        self.current_binding().map(|b| b.0.tenant.clone())
    }

    pub(crate) fn execution_model(&self) -> Option<Option<crate::HostModelBinding>> {
        let task = self.current_binding()?;
        if let Some(selected) = &task.0.model {
            let key = (ScopePath::Global, selected.metadata.owner_plugin.clone());
            if task
                .0
                .previous
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .is_some_and(|old| old.revoked.load(Ordering::Acquire))
            {
                return Some(None);
            }
        }
        Some(task.0.model.clone())
    }

    pub(crate) fn has_retired(&self, scope: &ScopePath, row: &str) -> bool {
        let tasks: Vec<_> = self
            .executions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let key = (scope.clone(), row.to_owned());
        tasks.iter().any(|task| {
            task.previous
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&key)
        })
    }

    /// Capture the outgoing row before flipping the publication bit. Holding
    /// strong references until after unlocking keeps user disposers out of the lock.
    pub(crate) fn publish_change(
        &self,
        host: &HostKernel,
        preserve: &BTreeSet<String>,
        stacks: &mut Vec<EffectStack>,
        publish: impl FnOnce(),
    ) -> Vec<ExecutionBinding> {
        let lock = self.executions.0.lock().unwrap_or_else(|e| e.into_inner());
        let tasks: Vec<_> = lock.iter().filter_map(Weak::upgrade).collect();
        let scope = host.scope();
        stacks.retain(|effects| {
            let Some(row) = effects.owner.as_deref() else {
                return true;
            };
            let key = (scope.clone(), row.to_owned());
            let mut previous = None;
            for task in &tasks {
                if !task
                    .scopes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(scope)
                {
                    continue;
                }
                let rows = task.previous.lock().unwrap_or_else(|e| e.into_inner());
                if !preserve.contains(row) {
                    if let Some(old) = rows.get(&key) {
                        old.revoked.store(true, Ordering::Release);
                        task.retired_gen.fetch_add(1, Ordering::Release);
                    }
                } else if !rows.contains_key(&key) {
                    // Readers take table locks before the task lock. Do not
                    // invert that order while capturing the outgoing handlers.
                    drop(rows);
                    let old = previous
                        .get_or_insert_with(|| Arc::new(Retired::capture(host, row, effects)));
                    task.previous
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key.clone(), Arc::clone(old));
                    task.retired_gen.fetch_add(1, Ordering::Release);
                }
            }
            previous.is_none()
        });
        publish();
        drop(lock);
        tasks.into_iter().map(ExecutionBinding).collect()
    }

    pub(crate) fn retired_allows(
        &self,
        scope: &ScopePath,
        effects: &EffectStack,
        tenant: &str,
        plugin_grant: Option<&str>,
    ) -> bool {
        let Some(task) = self.current_binding() else {
            return false;
        };
        let Some(row) = &effects.owner else {
            return false;
        };
        if tenant != "*" && tenant.trim() != task.0.tenant {
            return false;
        }
        let rows = task.0.previous.lock().unwrap_or_else(|e| e.into_inner());
        rows.get(&(scope.clone(), row.to_string()))
            .is_some_and(|old| {
                !old.revoked.load(Ordering::Acquire)
                    && old.effects.same_stack(effects)
                    && plugin_grant.is_none_or(|capability| {
                        old.grants
                            .iter()
                            .any(|grant| crate::permission_matches(grant, capability))
                    })
            })
    }

    pub(crate) fn retired_settings(
        &self,
        scope: &ScopePath,
        row: &str,
        effects: &EffectStack,
    ) -> Option<SettingsEntry> {
        let task = self.current_binding()?;
        let rows = task.0.previous.lock().ok()?;
        let old = rows.get(&(scope.clone(), row.to_owned()))?;
        if old.revoked.load(Ordering::Acquire) || !old.effects.same_stack(effects) {
            return None;
        }
        old.settings.clone()
    }

    pub(super) fn execution_view<'a>(&self, live: &'a EventBusInner) -> ExecutionView<'a> {
        let Some(binding) = self.current_binding() else {
            return ExecutionView::Borrowed(live);
        };
        let retired_gen = binding.0.retired_gen.load(Ordering::Acquire);
        let live_ptr = std::ptr::from_ref(live).addr();
        let live_gen = self.inner.generation();
        if let Some(hit) = binding
            .0
            .cached_view
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|c| {
                c.live_ptr == live_ptr && c.live_gen == live_gen && c.retired_gen == retired_gen
            })
        {
            return ExecutionView::Cached(Arc::clone(&hit.view));
        }
        let rows = binding.0.previous.lock().unwrap_or_else(|e| e.into_inner());
        if rows.is_empty() {
            return ExecutionView::Borrowed(live);
        }
        let mut layers = live.layers.clone();
        let mut projections = live.projections.clone();
        for ((scope, row), previous) in rows.iter() {
            let layer = layers.get_or_default(scope);
            layer.filter(row, false);
            if *scope == ScopePath::Global {
                projections.retain(|_, unit| unit.owner != *row);
            }
            if !previous.revoked.load(Ordering::Acquire) {
                layer.extend(previous.events.clone());
                projections.extend(previous.projections.clone());
            }
        }
        drop(rows);
        let built = Arc::new(EventBusInner {
            layers,
            projections,
            ..Default::default()
        });
        *binding
            .0
            .cached_view
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(CachedExecutionView {
            live_ptr,
            live_gen,
            retired_gen,
            view: Arc::clone(&built),
        });
        ExecutionView::Cached(built)
    }
}

impl Retired {
    fn capture(host: &HostKernel, row: &str, effects: &EffectStack) -> Self {
        let table = host.events().inner.committed();
        let mut events = table.layers.get(host.scope()).cloned().unwrap_or_default();
        events.filter(row, true);
        let projections = table
            .projections
            .iter()
            .filter(|(_, unit)| *host.scope() == ScopePath::Global && unit.owner == row)
            .map(|(key, unit)| (key.clone(), Arc::clone(unit)))
            .collect();
        drop(table);
        let http = &host.routes().entries;
        let ws = &host.ws_routes().entries;
        Self {
            effects: effects.clone(),
            activation: host.context().plugin_registry().committed_activation(row),
            parent: host.context().effects().clone(),
            revoked: AtomicBool::new(false),
            events,
            projections,
            grants: host.permissions().plugin_grants(row),
            cleanup_executor: Arc::clone(&host.events().cleanup_spawner),
            executor: Arc::clone(&host.events().emit_spawner),
            routes: (
                Arc::downgrade(http),
                http.committed()
                    .iter()
                    .filter(|r| r.info.plugin_id == row)
                    .cloned()
                    .collect(),
            ),
            ws_routes: (
                Arc::downgrade(ws),
                ws.committed()
                    .iter()
                    .filter(|r| r.info.plugin_id == row)
                    .cloned()
                    .collect(),
            ),
            settings: host
                .context()
                .settings()
                .entries
                .committed()
                .get(&format!("plugin:{row}"))
                .cloned(),
        }
    }
}

impl EventLayer {
    fn filter(&mut self, row: &str, keep: bool) {
        self.catalog
            .retain(|_, entry| (entry.owner_plugin == row) == keep);
        self.policies.retain(|_, (owner, _)| (owner == row) == keep);
        self.subscriptions
            .retain(|_, entry| (entry.owner_plugin == row) == keep);
        self.handlers
            .retain(|_, entry| (entry.owner_plugin == row) == keep);
        self.waterfalls.retain(|_, chain| {
            chain.retain(|_, entry| (entry.owner.as_deref() == Some(row)) == keep);
            !chain.is_empty()
        });
        self.bail.retain(|_, chain| {
            chain.retain(|_, entry| (entry.owner == row) == keep);
            !chain.is_empty()
        });
    }

    fn extend(&mut self, previous: Self) {
        self.catalog.extend(previous.catalog);
        self.policies.extend(previous.policies);
        self.subscriptions.extend(previous.subscriptions);
        self.handlers.extend(previous.handlers);
        for (topic, entries) in previous.waterfalls {
            self.waterfalls.entry(topic).or_default().extend(entries);
        }
        for (topic, entries) in previous.bail {
            self.bail.entry(topic).or_default().extend(entries);
        }
    }
}

fn bound_route<T: Clone>(
    entries: &Arc<Registry<Vec<T>>>,
    row: &str,
    select: impl Fn(&Retired) -> &BoundRoutes<T>,
) -> Option<Vec<T>> {
    let task = current()?;
    let rows = task.0.previous.lock().ok()?;
    rows.iter().find_map(|((_, id), previous)| {
        let (owner, routes) = select(previous);
        (id == row && owner.ptr_eq(&Arc::downgrade(entries))).then(|| {
            if previous.revoked.load(Ordering::Acquire) {
                Vec::new()
            } else {
                routes.clone()
            }
        })
    })
}

pub(crate) fn routes(
    entries: &Arc<Registry<Vec<RouteEntry>>>,
    row: &str,
) -> Option<Vec<RouteEntry>> {
    bound_route(entries, row, |old| &old.routes)
}

pub(crate) fn ws_routes(
    entries: &Arc<Registry<Vec<WsRouteEntry>>>,
    row: &str,
) -> Option<Vec<WsRouteEntry>> {
    bound_route(entries, row, |old| &old.ws_routes)
}

#[test]
fn a_deferred_grant_check_borrows_the_original_execution_without_extending_it() {
    let host = HostKernel::new("test");
    let principal = PrincipalContext::local_desktop();
    let admission = host
        .events()
        .bind_execution(host.scope(), &principal)
        .unwrap();
    let probe = host.events().clone();
    let check = admission.select(|| {
        host.events().execution_check(move || {
            probe.execution_tenant().as_deref() == Some(&principal.tenant_id)
        })
    });
    assert!(host.events().execution_tenant().is_none());
    assert!(check());
    assert!(host.events().execution_tenant().is_none());
    drop(admission);
    assert!(!check());
}
