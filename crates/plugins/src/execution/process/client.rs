//! The reader only demultiplexes frames. Each SDK callback is polled inside
//! its original HTTP future, preserving the ExecutionBinding at every await.
use super::*;
use agistack_plugin_host_protocol::MAX_HOST_CALLS;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::{AcquireError, SemaphorePermit, TryAcquireError};

pub(super) type Pending = Mutex<BTreeMap<u64, mpsc::Sender<WorkerFrame>>>;

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Starting,
    Ready,
    Stopping,
    Closed,
}

pub(super) enum AdmitError {
    /// Worker had already reached Ready and closed before admitting this call.
    ClosedAfterReady,
    /// Queue saturated, timed out waiting for slot, or worker failed during startup.
    Unavailable,
}

pub(super) enum InvokeOutcome {
    Response(abi::PluginHttpResponse),
    /// Pipe closed before `HostFrame::Invoke` was ever queued — guaranteed zero dispatch.
    NotDispatchedClosed,
    Unavailable,
}

pub(super) struct Client {
    pending: Pending,
    outbound: mpsc::Sender<HostFrame>,
    status: watch::Sender<Status>,
    stop: watch::Sender<bool>,
    ever_ready: AtomicBool,
    next: AtomicU64,
    invocations: Semaphore,
    waiting: Semaphore,
    last_used: Mutex<Instant>,
}

struct Ticket<'a> {
    client: &'a Client,
    id: u64,
    cancel: Option<mpsc::Permit<'a, HostFrame>>,
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.client
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
        if let Some(permit) = self.cancel.take() {
            permit.send(HostFrame::Cancel { id: self.id });
        }
        *self
            .client
            .last_used
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }
}

impl Client {
    pub(super) fn launch(pool: &Arc<Pool>, tenant: String) -> Arc<Self> {
        let (outbound, rx) = mpsc::channel(MAX_IN_FLIGHT * 3);
        let client = Arc::new(Self {
            pending: Mutex::default(),
            outbound,
            status: watch::channel(Status::Starting).0,
            stop: watch::channel(false).0,
            ever_ready: AtomicBool::new(false),
            next: AtomicU64::new(1),
            invocations: Semaphore::new(MAX_IN_FLIGHT),
            waiting: Semaphore::new(128),
            last_used: Mutex::new(Instant::now()),
        });
        // Activation is shared. Cancelling the first waiter must not abort it.
        tokio::spawn(client.clone().supervise(pool.clone(), tenant, rx));
        client
    }

    pub(super) fn stopping(&self) -> bool {
        matches!(*self.status.borrow(), Status::Stopping | Status::Closed)
            && self.ever_ready.load(Ordering::Acquire)
    }

    pub(super) fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub(super) async fn wait_closed(&self) {
        let _ = self
            .status
            .subscribe()
            .wait_for(|s| *s == Status::Closed)
            .await;
    }

    pub(super) async fn admit(&self) -> Result<SemaphorePermit<'_>, AdmitError> {
        let _queue = match self.waiting.try_acquire() {
            Ok(permit) => permit,
            Err(TryAcquireError::Closed) if self.ever_ready.load(Ordering::Acquire) => {
                return Err(AdmitError::ClosedAfterReady);
            }
            Err(_) => return Err(AdmitError::Unavailable),
        };
        let mut status = self.status.subscribe();
        let state = *status
            .wait_for(|s| *s != Status::Starting)
            .await
            .map_err(|_| AdmitError::Unavailable)?;
        if state != Status::Ready {
            return Err(if self.ever_ready.load(Ordering::Acquire) {
                AdmitError::ClosedAfterReady
            } else {
                AdmitError::Unavailable
            });
        }
        match timeout(Duration::from_secs(30), self.invocations.acquire()).await {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(AcquireError { .. })) if self.ever_ready.load(Ordering::Acquire) => {
                Err(AdmitError::ClosedAfterReady)
            }
            _ => Err(AdmitError::Unavailable),
        }
    }

    async fn supervise(
        self: Arc<Self>,
        pool: Arc<Pool>,
        tenant: String,
        outbound: mpsc::Receiver<HostFrame>,
    ) {
        let mut stop = self.stop.subscribe();
        let mut worker = tokio::select! {
            _=stop.wait_for(|stopping|*stopping)=>None,
            started=Worker::start(&pool.module, &pool.cache, transport::Purpose::Request)=>started.ok(),
        };
        let reason = if let Some(worker) = worker.as_mut() {
            pool.stats.running(&tenant);
            self.ever_ready.store(true, Ordering::Release);
            self.status.send_replace(Status::Ready);
            tokio::select! {
                _=stop.wait_for(|stopping|*stopping)=>"closed",
                _=self.idle(&pool)=>"idle",
                code=worker.serve(outbound,&self.pending,&pool.stats)=>code,
            }
        } else if *stop.borrow() {
            "closed"
        } else {
            "start_failed"
        };
        self.invocations.close();
        self.waiting.close();
        self.status.send_replace(Status::Stopping);
        pool.stats.stopping(&tenant);
        if let Some(worker) = worker {
            worker.shutdown().await;
        }
        // Detach the dead connection before releasing callers. A *new* request
        // can start its successor. Never replay an in-flight business call.
        let mut guard = pool.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard
            .as_mut()
            .and_then(|slots| slots.get_mut(&tenant))
            .filter(|slot| {
                slot.current
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &self))
            })
        {
            slot.current = None;
            if !matches!(reason, "closed" | "idle") {
                slot.failures.push_back(Instant::now());
                pool.stats.failed(&tenant, reason);
            } else {
                pool.stats.dormant(&tenant);
            }
        }
        self.status.send_replace(Status::Closed);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    async fn idle(self: &Arc<Self>, pool: &Pool) {
        loop {
            let deadline = *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) + IDLE;
            tokio::time::sleep_until(deadline).await;
            let _guard = pool.slots.lock().unwrap_or_else(|e| e.into_inner());
            // Only the supervisor and the slot hold a reference when idle.
            if Arc::strong_count(self) == 2
                && self
                    .last_used
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .elapsed()
                    >= IDLE
            {
                // Keep the slot visible until the OS process has been reaped.
                // No new caller can race us between the idle check and this transition.
                self.status.send_replace(Status::Stopping);
                return;
            }
            let mut last = self.last_used.lock().unwrap_or_else(|e| e.into_inner());
            if last.elapsed() >= IDLE {
                *last = Instant::now();
            }
        }
    }

    pub(super) async fn invoke(
        &self,
        host: &ScopedHostApi,
        cap: &str,
        req: &PluginHttpRequest,
    ) -> InvokeOutcome {
        let Ok(request) = serde_json::to_value(abi::PluginHttpRequest::from(req)) else {
            return InvokeOutcome::Unavailable;
        };
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        // Reserve cancellation capacity before dispatch. Even a saturated queue
        // must allow Drop to stop a callback without spawning another task.
        let Ok(mut reserved) = self.outbound.reserve_many(2).await else {
            return if self.ever_ready.load(Ordering::Acquire) {
                InvokeOutcome::NotDispatchedClosed
            } else {
                InvokeOutcome::Unavailable
            };
        };
        let (Some(dispatch), Some(cancel)) = (reserved.next(), reserved.next()) else {
            return InvokeOutcome::Unavailable;
        };
        let (tx, mut incoming) = mpsc::channel(2);
        {
            let Ok(mut pending) = self.pending.lock() else {
                return InvokeOutcome::Unavailable;
            };
            pending.insert(id, tx);
        }
        let mut ticket = Ticket {
            client: self,
            id,
            cancel: Some(cancel),
        };
        let mut closed = self.status.subscribe();
        dispatch.send(HostFrame::Invoke {
            id,
            kind: 2,
            config: serde_json::json!({}),
            request,
        });
        let mut expected = 1u32;
        loop {
            let Some(frame) = incoming.recv().await else {
                return InvokeOutcome::Unavailable;
            };
            match frame {
                WorkerFrame::Call { call_id, call, .. }
                    if call_id == expected && expected <= MAX_HOST_CALLS =>
                {
                    if !authorized(host, &req.principal.tenant_id, cap) {
                        return InvokeOutcome::Unavailable;
                    }
                    expected += 1;
                    let result = tokio::select! {
                        biased;
                        _=closed.wait_for(|s|*s!=Status::Ready)=>return InvokeOutcome::Unavailable,
                        reply=callback(host,&req.principal,call)=>reply,
                    };
                    if self
                        .outbound
                        .send(HostFrame::Reply {
                            id,
                            call_id,
                            result,
                        })
                        .await
                        .is_err()
                    {
                        return InvokeOutcome::Unavailable;
                    }
                }
                WorkerFrame::Response { result, .. } => {
                    ticket.cancel = None;
                    return match result.ok().and_then(|v| serde_json::from_value(v).ok()) {
                        Some(response) => InvokeOutcome::Response(response),
                        None => InvokeOutcome::Unavailable,
                    };
                }
                _ => return InvokeOutcome::Unavailable,
            }
        }
    }
}

async fn callback(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    call: HostCall,
) -> Result<Value, abi::PluginError> {
    let result = match call {
        HostCall::EventsRequest { topic, payload } => {
            host.events_request(principal, topic, payload).await
        }
        HostCall::EventsRequestCapabilityBound {
            capability,
            topic,
            payload,
        } => host
            .events_request_capability_bound(principal, &capability, &topic, payload)
            .await
            .map(|v| serde_json::json!(v)),
        HostCall::EventsRequestBound {
            target_plugin_id,
            topic,
            payload,
        } => host
            .events_request_bound(principal, &target_plugin_id, &topic, payload)
            .await
            .map(|v| serde_json::json!(v)),
    };
    result.map_err(|_| abi::PluginError::new("event_request", "event request unavailable"))
}
