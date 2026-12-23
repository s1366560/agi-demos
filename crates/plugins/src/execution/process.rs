//! One immutable guest per mount. Routes and dependency registrations remain
//! live even when there is no child process. Never look up the default release
//! or acquire the profile lock on the request path.
mod client;
mod transport;

use crate::process_diagnostics::{ProcessDiagnostics, ProcessStats};
use agistack_plugin_abi as abi;
use agistack_plugin_host_protocol::{
    HostCall, HostFrame, WorkerFrame, MAX_GUEST_FRAME_BYTES, MAX_IN_FLIGHT,
};
use agistack_runtime::{
    route_handler, PluginHttpRequest, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use client::{Client, Pending};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch, Semaphore},
    time::{timeout, Instant},
};
pub use transport::{plugin_host_executable, validate_process_module};
use transport::{MountCache, Worker};

const IDLE: Duration = Duration::from_secs(300);
const RESTART_WINDOW: Duration = Duration::from_secs(300);
const MAX_RESTARTS: usize = 3;
const MAX_TENANTS: usize = 64;

struct Module {
    manifest: PluginManifestV2,
    bytes: Vec<u8>,
}

pub(crate) struct ProcessPlugin {
    module: Arc<Module>,
    diagnostics: ProcessDiagnostics,
    restoring: bool,
}

impl ProcessPlugin {
    pub(crate) fn new(
        manifest: PluginManifestV2,
        bytes: Vec<u8>,
        diagnostics: ProcessDiagnostics,
        restoring: bool,
    ) -> Self {
        Self {
            module: Arc::new(Module { manifest, bytes }),
            diagnostics,
            restoring,
        }
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for ProcessPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        self.module.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let mut expected = self.manifest();
        expected.id = host.plugin_id().to_owned();
        if host.package_id() != self.module.manifest.id || &expected != host.manifest() {
            return Err(RuntimeError::Other(
                "unexpected process guest binding".into(),
            ));
        }
        // Installation and explicit activation must fail inside the reversible
        // mount. A normal boot of the verified release needs only its proxies.
        let cache = MountCache::default();
        if !self.restoring {
            Worker::start(&self.module, &cache, transport::Purpose::Preflight)
                .await
                .map_err(|error| RuntimeError::Other(error.into()))?
                .shutdown()
                .await;
        }
        let pool = Arc::new(Pool {
            module: self.module.clone(),
            cache,
            stats: self.diagnostics.mount(host)?,
            slots: Mutex::new(Some(BTreeMap::new())),
        });
        let retired = pool.clone();
        host.on_dispose_async(move || async move { retired.close().await });
        for route in &expected.routes {
            let pool = pool.clone();
            let api = host.clone();
            let cap = format!("route:register:{}", route.path);
            host.routes_register(
                &route.method,
                &route.path,
                route_handler(move |req| {
                    let (pool, api, cap) = (pool.clone(), api.clone(), cap.clone());
                    async move { pool.request(&api, &cap, req).await }
                }),
            )?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Slot {
    current: Option<Arc<Client>>,
    failures: VecDeque<Instant>,
}
impl Slot {
    fn allows_start(&mut self, now: Instant) -> bool {
        self.failures
            .retain(|last| now.duration_since(*last) < RESTART_WINDOW);
        // The initial attempt consumes no restart allowance.
        self.failures.len() <= MAX_RESTARTS
    }
}

struct Pool {
    module: Arc<Module>,
    cache: MountCache,
    stats: ProcessStats,
    slots: Mutex<Option<BTreeMap<String, Slot>>>,
}

impl Pool {
    fn connect(self: &Arc<Self>, tenant: &str) -> Option<Arc<Client>> {
        let mut guard = self.slots.lock().ok()?;
        let slots = guard.as_mut()?;
        let now = Instant::now();
        if slots.len() >= MAX_TENANTS && !slots.contains_key(tenant) {
            slots.retain(|id, slot| {
                slot.allows_start(now);
                if slot.current.is_none() && slot.failures.is_empty() {
                    self.stats.dormant(id);
                    return false;
                }
                true
            });
            if slots.len() >= MAX_TENANTS {
                return None;
            }
        }
        let slot = slots.entry(tenant.into()).or_default();
        if let Some(client) = &slot.current {
            return Some(client.clone());
        }
        if !slot.allows_start(now) {
            self.stats.failed(tenant, "restart_limit");
            return None;
        }
        self.stats.starting(
            tenant,
            if slot.failures.is_empty() {
                "request"
            } else {
                "restart"
            },
        );
        let client = Client::launch(self, tenant.to_owned());
        slot.current = Some(client.clone());
        Some(client)
    }

    async fn request(
        self: &Arc<Self>,
        host: &ScopedHostApi,
        cap: &str,
        req: PluginHttpRequest,
    ) -> PluginHttpResponse {
        let tenant = &req.principal.tenant_id;
        let denied = || PluginHttpResponse::error(403, "forbidden");
        let unavailable = || PluginHttpResponse::error(503, "plugin worker unavailable");
        if !authorized(host, tenant, cap) {
            return denied();
        }
        // At least one digit and a separator per byte in the guest JSON array.
        // Reject impossible sizes before cloning the body or launching a process.
        if req.body.len() >= MAX_GUEST_FRAME_BYTES / 2
            || (!req.body.is_empty()
                && !serde_json::to_vec(&abi::PluginHttpRequest::from(&req))
                    .is_ok_and(|bytes| bytes.len() <= MAX_GUEST_FRAME_BYTES))
        {
            return PluginHttpResponse::error(413, "plugin request too large");
        }
        let duration = Duration::from_millis(
            self.module
                .manifest
                .runtime
                .limits
                .max_wall_ms
                .unwrap_or(5000),
        );
        for attempt in 0..2 {
            let Some(mut client) = self.connect(tenant) else {
                return unavailable();
            };
            if client.stopping() {
                // This request has never been dispatched. Finish draining the
                // previous process before acquiring a new slot for this tenant.
                client.wait_closed().await;
                if !authorized(host, tenant, cap) {
                    return denied();
                }
                let Some(next) = self.connect(tenant) else {
                    return unavailable();
                };
                client = next;
            }
            let _permit = match client.admit().await {
                Ok(permit) => permit,
                Err(client::AdmitError::ClosedAfterReady) if attempt == 0 => {
                    client.wait_closed().await;
                    if !authorized(host, tenant, cap) {
                        return denied();
                    }
                    continue;
                }
                Err(_) => return unavailable(),
            };
            if !authorized(host, tenant, cap) {
                return denied();
            }
            let result = timeout(duration, client.invoke(host, cap, &req)).await;
            if !authorized(host, tenant, cap) {
                return denied();
            }
            return match result {
                Ok(client::InvokeOutcome::Response(response)) => response.into(),
                Ok(client::InvokeOutcome::NotDispatchedClosed) if attempt == 0 => {
                    drop(_permit);
                    client.wait_closed().await;
                    if !authorized(host, tenant, cap) {
                        return denied();
                    }
                    continue;
                }
                Ok(_) => unavailable(),
                Err(_) => {
                    self.stats.record_timeout();
                    PluginHttpResponse::error(504, "plugin request timed out")
                }
            };
        }
        unavailable()
    }

    async fn close(&self) {
        let slots = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_default();
        let clients: Vec<_> = slots.into_values().filter_map(|s| s.current).collect();
        for client in &clients {
            client.stop();
        }
        futures::future::join_all(clients.iter().map(|client| client.wait_closed())).await;
        self.cache.retire();
    }
}

fn authorized(host: &ScopedHostApi, tenant: &str, cap: &str) -> bool {
    host.require_capability(tenant, cap).is_ok()
        && host
            .manifest()
            .permissions
            .required
            .iter()
            .filter(|p| p.starts_with("event:request:"))
            .all(|p| host.require_capability(tenant, p).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permits_three_restarts_in_a_sliding_window() {
        let mut slot = Slot::default();
        let now = Instant::now();
        for _ in 0..=MAX_RESTARTS {
            assert!(slot.allows_start(now));
            slot.failures.push_back(now);
        }
        assert!(!slot.allows_start(now + RESTART_WINDOW - Duration::from_millis(1)));
        assert!(slot.allows_start(now + RESTART_WINDOW));
        assert!(slot.failures.is_empty());
    }
}
