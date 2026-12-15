//! A prepared plugin belongs to exactly one mount. Only compiled code can be
//! shared between mounts. Live contexts are further partitioned by principal.
pub(super) mod cache;
mod guest;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use agistack_core::ports::CoreError;
use agistack_runtime::host_ports::{JsWarmStats, PreparedJsPlugin};
use agistack_runtime::{
    JsExecOutcome, JsExecQuota, JsExecRequest, JsToolInvoker, PrincipalContext, RuntimeError,
    RuntimeResult,
};
use async_trait::async_trait;
use futures::channel::{mpsc, oneshot};

use super::{serve_host_calls, RuntimeToolInvokerAdapter};
use crate::host_bridge::HostCommand;
use guest::Guest;

const MAX_RESIDENT: usize = 4;

struct Slot {
    principal: PrincipalContext,
    tools: Vec<String>,
    guest: Guest,
}

#[derive(Default)]
struct State {
    idle: VecDeque<Slot>,
    active: usize,
    closed: bool,
    stats: JsWarmStats,
}

struct Pool {
    code: Arc<[u8]>,
    quota: JsExecQuota,
    state: Mutex<State>,
}

struct Prepared(Arc<Pool>);

fn runtime_error(e: CoreError) -> RuntimeError {
    RuntimeError::Other(e.to_string())
}

pub(super) fn prepare(
    source: &str,
    script: &str,
    quota: &JsExecQuota,
    cache: Option<&Path>,
    verified: Option<&[u8]>,
) -> RuntimeResult<Arc<dyn PreparedJsPlugin>> {
    if !(1024 * 1024..=256 * 1024 * 1024).contains(&quota.max_memory_bytes)
        || quota.max_fuel == 0
        || !(1..=30_000).contains(&quota.max_wall_ms)
    {
        return Err(RuntimeError::Other("invalid plugin execution quota".into()));
    }
    // Never populate the process-wide cache with externally compiled bytes.
    let code = match verified.and_then(|bytes| cache::compatible(source, script, bytes)) {
        Some(code) => Arc::from(code),
        None => cache::get(source, script, cache).map_err(runtime_error)?,
    };
    Ok(Arc::new(Prepared(Arc::new(Pool {
        code,
        quota: quota.clone(),
        state: Mutex::new(State {
            stats: JsWarmStats {
                max_memory_bytes: quota.max_memory_bytes,
                ..Default::default()
            },
            ..Default::default()
        }),
    }))))
}

impl Pool {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn retire(&self, slot: Slot) {
        if slot.guest.dispose(&self.quota) {
            self.state().stats.disposed += 1;
        } else {
            self.state().stats.discarded += 1;
        }
    }

    fn acquire(&self, caller: PrincipalContext, request: &JsExecRequest) -> RuntimeResult<Slot> {
        let evicted =
            {
                let mut state = self.state();
                if state.closed {
                    return Err(RuntimeError::Other("plugin is disposed".into()));
                }
                if state.active >= MAX_RESIDENT {
                    return Err(RuntimeError::Other("QuickJS instance pool is busy".into()));
                }
                state.active += 1;
                if let Some(pos) = state.idle.iter().position(|slot| {
                    slot.principal == caller && slot.tools == request.allowed_tools
                }) {
                    state.stats.reused += 1;
                    return Ok(state.idle.remove(pos).expect("existing warm slot"));
                }
                if state.active + state.idle.len() > MAX_RESIDENT {
                    state.idle.pop_front()
                } else {
                    None
                }
            };
        // Never run plugin code under the pool lock, including cleanup hooks.
        if let Some(slot) = evicted {
            self.retire(slot);
        }
        match Guest::load(&self.code, request) {
            Ok(guest) => {
                self.state().stats.created += 1;
                Ok(Slot {
                    principal: caller,
                    tools: request.allowed_tools.clone(),
                    guest,
                })
            }
            Err(err) => {
                let mut state = self.state();
                state.active -= 1;
                state.stats.discarded += 1;
                Err(runtime_error(err))
            }
        }
    }

    fn run(
        &self,
        kind: &str,
        request: JsExecRequest,
        principal: PrincipalContext,
        tx: mpsc::UnboundedSender<HostCommand>,
    ) -> RuntimeResult<JsExecOutcome> {
        let mut slot = self.acquire(principal, &request)?;
        let result = slot.guest.invoke(kind, &request, tx).map_err(runtime_error);
        let bytes = slot.guest.memory_used();
        let mut state = self.state();
        state.stats.peak_memory_bytes = state.stats.peak_memory_bytes.max(bytes);
        state.active -= 1;
        if result.is_err() {
            // Never re-enter a trapped guest, even for disposal.
            state.stats.discarded += 1;
        } else if state.closed || bytes >= self.quota.max_memory_bytes * 9 / 10 {
            drop(state);
            self.retire(slot);
        } else {
            state.idle.push_back(slot);
        }
        result
    }

    fn close(&self) {
        let retired = {
            let mut state = self.state();
            state.closed = true;
            std::mem::take(&mut state.idle)
        };
        for slot in retired {
            self.retire(slot);
        }
    }
}

/// Host imports synchronously wait for responses while the caller drives
/// asynchronous tools. A warm invocation reuses Tokio's blocking workers.
fn blocking<T: Send + 'static>(task: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (tx, rx) = oneshot::channel();
    let run = move || {
        if !tx.is_canceled() {
            let _ = tx.send(task());
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(run);
    } else {
        std::thread::spawn(run);
    }
    rx
}

#[async_trait]
impl PreparedJsPlugin for Prepared {
    async fn invoke(
        &self,
        kind: &'static str,
        request: &JsExecRequest,
        principal: &PrincipalContext,
        invoker: &dyn JsToolInvoker,
    ) -> RuntimeResult<JsExecOutcome> {
        if request.quota != self.0.quota {
            return Err(RuntimeError::Other(
                "plugin quota changed without remount".into(),
            ));
        }
        let pool = Arc::clone(&self.0);
        let request = request.clone();
        let principal = principal.clone();
        let (tx, rx) = mpsc::unbounded();
        let worker = blocking(move || pool.run(kind, request, principal, tx));
        serve_host_calls(rx, &RuntimeToolInvokerAdapter(invoker)).await;
        worker
            .await
            .map_err(|_| RuntimeError::Other("QuickJS worker stopped".into()))?
    }

    async fn dispose(&self) {
        let pool = Arc::clone(&self.0);
        let _ = blocking(move || pool.close()).await;
    }

    fn stats(&self) -> JsWarmStats {
        self.0.state().stats
    }
}
