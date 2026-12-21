//! Isolate PTY managers by authenticated principal and authorized conversation.
//! The standalone desktop surface occupies a separate, explicit None scope.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agistack_agent_runtime_contracts::{
    validate_session_id, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_SESSION_DELETED,
};
use agistack_dev_workspace_contracts::CreateTerminalRequest;
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpRequest, PluginHttpResponse, PrincipalContext, RuntimeResult,
    ScopedHostApi,
};
use serde_json::json;
use tokio::sync::watch;

use crate::{workspace_sync::SessionWorkspace, DesktopPort, TerminalPort};

#[derive(PartialEq, Eq, Hash)]
struct Owner {
    tenant: String,
    user: String,
    session: Option<(String, String)>,
}

struct Group<T: TerminalPort> {
    terminals: T,
    pinned: bool,
    lifetime: watch::Sender<()>,
}

impl<T: TerminalPort> Drop for Group<T> {
    fn drop(&mut self) {
        for item in self.terminals.list() {
            self.terminals.close(&item.terminal_id);
        }
    }
}

struct State<T: TerminalPort> {
    roots: Vec<PathBuf>,
    groups: HashMap<Owner, Group<T>>,
    generation: u64,
    publisher: Option<Arc<()>>,
}

#[derive(Clone)]
pub(crate) struct TerminalPool<P: DesktopPort> {
    state: Arc<Mutex<State<P::Terminal>>>,
    mutations: Arc<tokio::sync::RwLock<()>>,
}

impl<P: DesktopPort> TerminalPool<P> {
    pub(crate) fn new(roots: Vec<PathBuf>, mutations: Arc<tokio::sync::RwLock<()>>) -> Self {
        Self {
            mutations,
            state: Arc::new(Mutex::new(State {
                roots,
                groups: HashMap::new(),
                generation: 0,
                publisher: None,
            })),
        }
    }

    pub(crate) fn set_workspace_roots(&self, roots: Vec<PathBuf>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.roots != roots {
            state.generation = state.generation.wrapping_add(1);
        }
        state.groups.retain(|_, group| {
            if !group.pinned {
                group.terminals.set_workspace_roots(roots.clone());
            }
            !group.terminals.list().is_empty()
        });
        state.roots = roots;
    }

    pub(crate) fn published(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .publisher
            .is_some()
    }

    fn publish(&self, token: Arc<()>) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .publisher = Some(token);
    }

    fn dispose(&self, token: &Arc<()>) {
        let groups = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state
                .publisher
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, token))
            {
                return;
            }
            state.publisher = None;
            state.generation = state.generation.wrapping_add(1);
            std::mem::take(&mut state.groups)
        };
        drop(groups);
    }

    fn remove_session(&self, tenant: &str, sid: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // Invalidate an authorization that was still in flight during deletion.
        state.generation = state.generation.wrapping_add(1);
        state.groups.retain(
            |owner, _| !matches!(&owner.session, Some((t, id)) if t == tenant && id == sid),
        );
    }

    pub(crate) fn register(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let cleanup = self.clone();
        host.events_subscribe(
            TOPIC_AGENT_SESSION_DELETED,
            "*",
            Arc::new(move |event| {
                let pool = cleanup.clone();
                Box::pin(async move {
                    if event.source_plugin != AGENT_RUNTIME_PLUGIN_ID {
                        return;
                    }
                    if let Some(sid) = event.payload["session_id"].as_str() {
                        pool.remove_session(&event.tenant_id, sid);
                    }
                })
            }),
        )?;
        for (method, path) in [
            ("GET", "/terminals"),
            ("POST", "/terminals"),
            ("DELETE", "/terminals/{id}"),
        ] {
            let pool = self.clone();
            let api = host.clone();
            host.routes_register(
                method,
                path,
                route_handler(move |req| {
                    let pool = pool.clone();
                    let api = api.clone();
                    async move { pool.handle(&api, req).await.unwrap_or_else(|error| error) }
                }),
            )?;
        }
        crate::terminal_ws::register_terminal_ws_route(host, self.clone())?;
        let pool = self.clone();
        // A rejected draft never takes ownership. Publishing a replacement
        // transfers cleanup responsibility before the previous disposer runs.
        let token = Arc::new(());
        let publisher = token.clone();
        if let Err(err) = host.on_published(move || async move { pool.publish(publisher) }) {
            // Direct (unbatched) native mounts have no publication callback.
            if host.has_stream_policy() || !host.is_current() {
                return Err(err);
            }
            self.publish(token.clone());
        }
        let pool = self.clone();
        host.on_dispose_sync(move || pool.dispose(&token));
        Ok(())
    }

    async fn handle(
        &self,
        host: &ScopedHostApi,
        req: PluginHttpRequest,
    ) -> Result<PluginHttpResponse, PluginHttpResponse> {
        let body = if req.method == "POST" {
            req.json_body_or_default::<CreateTerminalRequest>()
                .map_err(|e| PluginHttpResponse::error(400, e))?
        } else {
            CreateTerminalRequest::default()
        };
        let query = req.query_param("session_id");
        if let (Some(a), Some(b)) = (query, body.session_id.as_deref()) {
            if a != b {
                return Err(PluginHttpResponse::error(
                    400,
                    "conflicting terminal session",
                ));
            }
        }
        let sid = query.or(body.session_id.as_deref());
        let size = if req.method == "POST" {
            Some(crate::adapter::terminal_size(host, &req.principal, body.cols, body.rows).await?)
        } else {
            None
        };
        self.with_group(host, &req.principal, sid, |tm, _| {
            if req.method != "GET" && !host.is_current() {
                return PluginHttpResponse::error(409, "workspace replaced");
            }
            match req.method.as_str() {
                "GET" => {
                    let mut list = tm.list();
                    for item in &mut list {
                        item.session_id = sid.map(str::to_owned);
                    }
                    PluginHttpResponse::ok_json(&list)
                }
                "POST" => {
                    let cwd = match crate::filesystem::resolve_and_validate_terminal_cwd(
                        &tm.workspace_roots(),
                        body.cwd.as_deref(),
                    ) {
                        Ok(cwd) => cwd,
                        Err((status, msg)) => return PluginHttpResponse::error(status, msg),
                    };
                    let Some((cols, rows)) = size else {
                        return PluginHttpResponse::error(503, "terminal policy unavailable");
                    };
                    match tm.spawn(&cwd.to_string_lossy(), cols, rows) {
                        Ok(mut info) => {
                            info.session_id = sid.map(str::to_owned);
                            PluginHttpResponse::ok_json(&info)
                        }
                        Err(e) => PluginHttpResponse::error(400, e.to_string()),
                    }
                }
                "DELETE" => {
                    let id = req.param("id").unwrap_or("");
                    if !tm.close(id) {
                        return PluginHttpResponse::error(404, "terminal not found");
                    }
                    PluginHttpResponse::ok_json(&json!({ "terminal_id":id, "closed":true }))
                }
                _ => PluginHttpResponse::error(405, "method not allowed"),
            }
        })
        .await
    }

    /// Recheck the user's session and approved mounts before any lookup, including replay.
    /// Hold the pool lock only for the synchronous operation, never across an event request.
    pub(crate) async fn with_group<R>(
        &self,
        host: &ScopedHostApi,
        principal: &PrincipalContext,
        sid: Option<&str>,
        use_group: impl FnOnce(&P::Terminal, watch::Receiver<()>) -> R,
    ) -> Result<R, PluginHttpResponse> {
        let unavailable = || PluginHttpResponse::error(503, "terminal service unavailable");
        let (current, generation) = {
            let state = self.state.lock().map_err(|_| unavailable())?;
            (state.roots.clone(), state.generation)
        };
        let SessionWorkspace {
            roots,
            pinned,
            tenant_id,
        } = if let Some(sid) = sid {
            validate_session_id(sid)
                .map_err(|_| PluginHttpResponse::error(400, "invalid session_id"))?;
            crate::workspace_sync::session_workspace::<P>(
                host,
                current.clone(),
                principal,
                sid,
                false,
            )
            .await?
        } else {
            SessionWorkspace {
                roots: current.clone(),
                pinned: false,
                tenant_id: principal.tenant_id.clone(),
            }
        };
        let primary = roots.first().ok_or_else(unavailable)?;
        // A new manager must never canonicalize a retargeted desktop mount into
        // a new grant. Validate before construction and compare its exact snapshot.
        let _serial = self.mutations.write().await;
        for root in &roots {
            P::mounted(root).map_err(|e| PluginHttpResponse::error(403, e))?;
        }
        let mut state = self.state.lock().map_err(|_| unavailable())?;
        if state.publisher.is_none() || current != state.roots || generation != state.generation {
            return Err(unavailable());
        }
        let owner = Owner {
            tenant: principal.tenant_id.clone(),
            user: principal.user_id.clone(),
            session: sid.map(|id| (tenant_id, id.to_owned())),
        };
        let mut entry = match state.groups.entry(owner) {
            std::collections::hash_map::Entry::Occupied(existing) => existing,
            std::collections::hash_map::Entry::Vacant(new) => new.insert_entry(Group {
                terminals: P::terminals(primary.clone()),
                pinned,
                lifetime: watch::channel(()).0,
            }),
        };
        let group = entry.get_mut();
        group.pinned = pinned;
        if group.terminals.workspace_roots() != roots {
            group.terminals.set_workspace_roots(roots.clone());
            if group.terminals.workspace_roots() != roots {
                entry.remove();
                return Err(unavailable());
            }
        }
        let result = use_group(&group.terminals, group.lifetime.subscribe());
        if group.terminals.list().is_empty() {
            entry.remove();
        }
        Ok(result)
    }
}
