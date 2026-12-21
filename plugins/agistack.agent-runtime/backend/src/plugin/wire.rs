//! There is one receiver per harness, including during a staged replacement.
//! The pump is independent of any turn. It borrows the currently published
//! authority only while publishing a frame to the existing subscription bus.
use super::*;
use agistack_plugin_sdk::native::RuntimeError;
use std::sync::{Mutex, Weak};
use tokio::sync::broadcast::{error::RecvError, Receiver};
use tokio::task::AbortHandle;
use tokio::time::{timeout, Duration};

const DELIVERY_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct WireDispatcher(Mutex<State>);

#[derive(Default)]
struct State {
    publishers: Vec<Arc<ScopedHostApi>>,
    pump: Option<AbortHandle>,
}

impl WireDispatcher {
    pub(super) fn attach(self: &Arc<Self>, host: &ScopedHostApi) {
        let publisher = Arc::new(host.clone());
        self.0
            .lock()
            .expect("wire state")
            .publishers
            .push(publisher.clone());
        let dispatcher = self.clone();
        host.on_dispose_sync(move || {
            let mut state = dispatcher.0.lock().expect("wire state");
            state.publishers.retain(|h| !Arc::ptr_eq(h, &publisher));
            if state.publishers.is_empty() {
                if let Some(pump) = state.pump.take() {
                    pump.abort();
                }
            }
        });
    }

    pub(super) fn start(self: &Arc<Self>, rt: Arc<HarnessRuntime>) -> bool {
        let mut state = self.0.lock().expect("wire state");
        if state.pump.as_ref().is_some_and(|pump| !pump.is_finished()) {
            return false;
        }
        let rx = rt.subscribe();
        state.pump = Some(tokio::spawn(run(Arc::downgrade(self), rt, rx)).abort_handle());
        true
    }

    fn current(&self) -> Option<Arc<ScopedHostApi>> {
        // Never take a registry lock while holding the dispatcher's mutex.
        let publishers = self.0.lock().expect("wire state").publishers.clone();
        publishers.into_iter().rev().find(|host| host.is_current())
    }

    async fn publish(&self, tenant: String, topic: &str, frame: ServerWireFrame) -> bool {
        let mut principal = PrincipalContext::system();
        principal.tenant_id = tenant;
        for _ in 0..2 {
            let Some(host) = self.current() else {
                continue;
            };
            let Ok(payload) = serde_json::to_value(&frame) else {
                return false;
            };
            match timeout(
                DELIVERY_TIMEOUT,
                host.events_publish(&principal, topic, payload),
            )
            .await
            {
                Ok(Ok(_)) => return true,
                // A cutover can revoke the publisher between selection and
                // admission. Retry only pre-dispatch denial, never a timeout
                // where a subscriber may have already seen this frame.
                Ok(Err(RuntimeError::PermissionDenied { .. })) if !host.is_current() => continue,
                _ => return false,
            }
        }
        false
    }
}

fn canonical(event: HarnessEvent) -> (String, Option<String>, &'static str, ServerWireFrame) {
    match event {
        HarnessEvent::SessionEvent {
            session_id,
            tenant_id,
            event,
        } => (
            session_id.clone(),
            tenant_id,
            TOPIC_WIRE_SESSION_EVENT,
            ServerWireFrame::SessionEvent {
                session_id,
                event: SessionEventDto::from(&event),
            },
        ),
        HarnessEvent::StreamFrame {
            session_id,
            tenant_id,
            frame,
        } => (
            session_id.clone(),
            tenant_id,
            TOPIC_WIRE_STREAM_FRAME,
            ServerWireFrame::StreamFrame {
                session_id,
                frame: StreamFrameDto::from(&frame),
            },
        ),
        HarnessEvent::Projection {
            session_id,
            tenant_id,
            snapshot,
        } => (
            session_id.clone(),
            tenant_id,
            TOPIC_WIRE_PROJECTION,
            ServerWireFrame::Projection {
                session_id,
                snapshot: SessionSnapshotDto::from(&snapshot),
            },
        ),
    }
}

const SESSION_META_CACHE_CAP: usize = 512;
const SESSION_META_CACHE_TTL: Duration = Duration::from_secs(5);

struct CachedSessionMeta {
    tenant: String,
    is_public: bool,
    fetched_at: tokio::time::Instant,
}

type SessionMetaCache = std::collections::HashMap<String, CachedSessionMeta>;

async fn resolve_session_meta(
    cache: &mut SessionMetaCache,
    rt: &HarnessRuntime,
    sid: &str,
    force_refresh: bool,
) -> Option<(String, bool)> {
    let now = tokio::time::Instant::now();
    if !force_refresh {
        if let Some(entry) = cache.get(sid) {
            if now.duration_since(entry.fetched_at) < SESSION_META_CACHE_TTL {
                return Some((entry.tenant.clone(), entry.is_public));
            }
        }
    }
    let header = rt.read_session_header(sid).await.ok()??;
    let tenant = normalize_tenant_id(&header.tenant_id);
    let is_public = header.visibility.is_public();
    if cache.len() >= SESSION_META_CACHE_CAP && !cache.contains_key(sid) {
        cache.retain(|_, v| now.duration_since(v.fetched_at) < SESSION_META_CACHE_TTL);
        if cache.len() >= SESSION_META_CACHE_CAP {
            if let Some(evict_key) = cache
                .iter()
                .min_by_key(|(_, v)| v.fetched_at)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&evict_key);
            }
        }
    }
    cache.insert(
        sid.to_string(),
        CachedSessionMeta {
            tenant: tenant.clone(),
            is_public,
            fetched_at: now,
        },
    );
    Some((tenant, is_public))
}

async fn run(
    dispatcher: Weak<WireDispatcher>,
    rt: Arc<HarnessRuntime>,
    mut rx: Receiver<HarnessEvent>,
) {
    let mut recent = VecDeque::with_capacity(RECENT_WIRE_SESSIONS_CAP);
    let mut meta_cache: SessionMetaCache = SessionMetaCache::with_capacity(64);
    // The bounded broadcast is the sole queue. Process at most one delivery
    // at a time, resyncing from the journal instead of buffering slow readers.
    loop {
        let result = rx.recv().await;
        let Some(dispatcher) = dispatcher.upgrade() else {
            break;
        };
        let resync = match result {
            Ok(event) => {
                let is_stream_frame = matches!(event, HarnessEvent::StreamFrame { .. });
                let (sid, embedded, topic, frame) = canonical(event);
                // Stream frames reuse short-TTL cached session ownership metadata to avoid
                // issuing a DB round-trip per token delta; lifecycle/projection frames refresh.
                let Some((tenant, is_public)) =
                    resolve_session_meta(&mut meta_cache, &rt, &sid, !is_stream_frame).await
                else {
                    meta_cache.remove(&sid);
                    continue;
                };
                if !is_public
                    || embedded
                        .as_deref()
                        .is_some_and(|t| !t.trim().is_empty() && normalize_tenant_id(t) != tenant)
                {
                    continue;
                }
                record_recent_wire_session(&mut recent, &sid);
                if dispatcher.publish(tenant, topic, frame).await {
                    continue;
                }
                tracing::warn!(topic, "wire delivery interrupted, resyncing this session");
                BTreeSet::from([sid])
            }
            Err(RecvError::Lagged(skipped)) => {
                tracing::warn!(skipped, "agent wire bridge lagged, resyncing projections");
                meta_cache.clear();
                lagged_sessions(&rt, &recent).await
            }
            Err(RecvError::Closed) => break,
        };
        // Revalidate the owner immediately before each delivery. Never
        // accumulate snapshots behind an unresponsive subscriber.
        for sid in resync {
            if let Some((tenant, frame)) = lagged_projection(&rt, sid).await {
                dispatcher
                    .publish(tenant, TOPIC_WIRE_PROJECTION, frame)
                    .await;
            }
        }
    }
}
