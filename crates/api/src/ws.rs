//! Pure Host Multiplexed WebSocket RPC bridge streaming strictly the 3 canonical
//! frames (`session_event`, `stream_frame`, `projection`, plus terminal `error`)
//! over `HostEventBus` with strict tenant isolation and zero business coupling.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_contracts::recovery::{FailureDomain, FailureInfo};
use agistack_contracts::{ClientWireCommand, ServerWireFrame, SessionEventDto};
use agistack_runtime::{EffectStack, EventEnvelope, PrincipalContext};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{mpsc, watch, Mutex, Notify};

use crate::contracts_host::WsTicketResponse;
use crate::state::{ApiState, WsAuthOutcome};

#[derive(Deserialize)]
pub struct WsQuery {
    #[serde(default)]
    pub ticket: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Mint a single-use, 30-second CSPRNG WebSocket ticket bound to the authenticated principal.
///
/// Mounted under `auth_guard` at `POST /api/v1/ws/ticket` with `Cache-Control: no-store`.
/// Rejects anonymous (`auth_method == "none"`) principals with `401 Unauthorized`.
pub async fn mint_ws_ticket(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> impl IntoResponse {
    if principal.auth_method == "none" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response();
    }
    match state.ws_tickets.issue(principal) {
        Ok((ticket, expires_in_secs)) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(WsTicketResponse {
                ticket,
                expires_in_secs,
            }),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "failed to mint websocket ticket" })),
        )
            .into_response(),
    }
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
) -> impl IntoResponse {
    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    let ipc_hdr = headers
        .get("x-agistack-ipc-secret")
        .and_then(|v| v.to_str().ok());
    let api_key_hdr = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let principal = match state.resolve_ws_principal(
        auth_hdr,
        ipc_hdr,
        api_key_hdr,
        query.ticket.as_deref(),
        "/api/v1/ws",
    ) {
        WsAuthOutcome::Authenticated(p) => p,
        WsAuthOutcome::InvalidTicket | WsAuthOutcome::Unauthenticated => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "missing or invalid credentials" })),
            )
                .into_response();
        }
    };
    if let Some(resp) = crate::governance::enforce_tenant_active(&state, &principal).await {
        return resp;
    }
    ws.on_upgrade(move |socket| {
        handle_socket_with_ping_interval(
            socket,
            state,
            principal,
            query.session_id,
            Duration::from_secs(WS_PING_INTERVAL_SECS),
        )
    })
}

pub(crate) const WS_OUTBOX_CAPACITY: usize = 512;
const WS_PING_INTERVAL_SECS: u64 = 25;
pub(crate) const WS_MAX_MISSED_PONGS: u8 = 2;
const MAX_SUB_BUFFER_FRAMES: usize = 1024;
const AGENT_READ_PERM: &str = "agistack.agent-runtime:read";
const AGENT_WRITE_PERM: &str = "agistack.agent-runtime:write";

const MAX_SESSION_ID_LEN: usize = 128;

enum OutboundWsMsg {
    Frame(ServerWireFrame),
}

enum SubState {
    Buffering {
        frames: Vec<ServerWireFrame>,
        overflowed: bool,
    },
    // The journal can be ahead of its asynchronous live publisher. Keep
    // the replay boundary for this subscription, including after the flush.
    Live(Option<u64>),
}

fn already_replayed(through: Option<u64>, frame: &ServerWireFrame) -> bool {
    matches!((through, frame), (Some(last), ServerWireFrame::SessionEvent { event, .. }) if event.seq <= last)
}

type SubMap = Arc<Mutex<BTreeMap<String, SubState>>>;
type LaggedSet = Arc<StdMutex<BTreeSet<String>>>;

struct WsConnCtx {
    state: ApiState,
    principal: PrincipalContext,
    subscribed: SubMap,
    lagged_sessions: LaggedSet,
    resync_notify: Arc<Notify>,
    close_rx: watch::Receiver<bool>,
    out_tx: mpsc::Sender<OutboundWsMsg>,
}

async fn wait_closed(close_rx: &mut watch::Receiver<bool>) {
    if *close_rx.borrow() {
        return;
    }
    while close_rx.changed().await.is_ok() {
        if *close_rx.borrow() {
            return;
        }
    }
}

async fn send_frame_or_closed(
    out_tx: &mpsc::Sender<OutboundWsMsg>,
    close_rx: &watch::Receiver<bool>,
    msg: OutboundWsMsg,
) -> bool {
    if *close_rx.borrow() {
        return false;
    }
    let mut rx = close_rx.clone();
    tokio::select! {
        biased;
        _ = wait_closed(&mut rx) => false,
        res = out_tx.send(msg) => res.is_ok(),
    }
}

fn mark_lagged(lagged_sessions: &LaggedSet, resync_notify: &Notify, session_id: &str) {
    let mut guard = lagged_sessions.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(session_id.to_string());
    drop(guard);
    resync_notify.notify_one();
}

fn restore_previous_sub(
    map: &mut BTreeMap<String, SubState>,
    session_id: &str,
    previous: Option<SubState>,
) {
    if let Some(sub) = previous {
        map.insert(session_id.to_string(), sub);
    } else {
        map.remove(session_id);
    }
}

pub(crate) fn validate_ws_session_id(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() {
        return Err("session_id must not be empty");
    }
    if raw.len() > MAX_SESSION_ID_LEN {
        return Err("session_id must not exceed 128 bytes");
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("session_id must not contain control characters or whitespace");
    }
    if raw.contains('/') || raw.contains('\\') || raw.contains("..") {
        return Err("session_id must not contain '/', '\\', or '..'");
    }
    if raw
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"tenant:"))
    {
        return Err("session_id must not start with reserved prefix 'tenant:'");
    }
    Ok(())
}

mod commands;

impl WsConnCtx {
    fn send_error(&self, session_id: Option<&str>, code: &str, message: impl Into<String>) {
        let domain = match code {
            "PERMISSION_DENIED" | "SESSION_UNAVAILABLE" => FailureDomain::Permission,
            "INVALID_COMMAND" | "INVALID_SESSION" => FailureDomain::Client,
            _ => FailureDomain::Transport,
        };
        let _ = self
            .out_tx
            .try_send(OutboundWsMsg::Frame(ServerWireFrame::Error {
                message: message.into(),
                session_id: session_id.map(str::to_owned),
                operation_id: None,
                failure: Some(FailureInfo::new(domain, code)),
            }));
    }

    async fn subscribe_session(&self, session_id: String, after_seq: Option<u64>) {
        if let Err(msg) = validate_ws_session_id(&session_id) {
            return self.send_error(None, "INVALID_SESSION", msg);
        }
        if !self.principal.is_platform_superadmin()
            && self
                .state
                .kernel
                .permissions()
                .check_principal_permission(&self.principal, AGENT_READ_PERM)
                .is_err()
        {
            return self.send_error(
                Some(&session_id),
                "PERMISSION_DENIED",
                format!("forbidden ({AGENT_READ_PERM})"),
            );
        }
        if self
            .state
            .kernel
            .events()
            .request(EventEnvelope::new(
                "agent.command.authorize",
                "host.ws",
                &self.principal,
                json!({ "session_id": session_id, "create_if_missing": false }),
            ))
            .await
            .is_err()
        {
            self.send_error(
                Some(&session_id),
                "SESSION_UNAVAILABLE",
                "session unavailable or permission denied",
            );
            return;
        }

        let previous = self.subscribed.lock().await.insert(
            session_id.clone(),
            SubState::Buffering {
                frames: Vec::new(),
                overflowed: false,
            },
        );

        let mut max_replayed_seq: Option<u64> = None;
        if let Some(after) = after_seq {
            match self
                .state
                .kernel
                .events()
                .request(EventEnvelope::new(
                    "agent.session.events",
                    "host.ws",
                    &self.principal,
                    json!({
                        "session_id": session_id,
                        "after_seq": after,
                        "wire_dtos": true,
                    }),
                ))
                .await
            {
                Ok(val) => {
                    let Ok(mut events) =
                        serde_json::from_value::<Vec<SessionEventDto>>(val["events"].clone())
                    else {
                        let mut guard = self.subscribed.lock().await;
                        restore_previous_sub(&mut guard, &session_id, previous);
                        return self.send_error(
                            Some(&session_id),
                            "REPLAY_INVALID",
                            "session event replay unavailable",
                        );
                    };
                    events.retain(|ev| ev.seq > after);
                    events.sort_by_key(|ev| ev.seq);
                    for event in events {
                        max_replayed_seq =
                            Some(max_replayed_seq.map_or(event.seq, |m| m.max(event.seq)));
                        let frame = ServerWireFrame::SessionEvent {
                            session_id: session_id.clone(),
                            event,
                        };
                        if !send_frame_or_closed(
                            &self.out_tx,
                            &self.close_rx,
                            OutboundWsMsg::Frame(frame),
                        )
                        .await
                        {
                            let mut guard = self.subscribed.lock().await;
                            restore_previous_sub(&mut guard, &session_id, previous);
                            return;
                        }
                    }
                }
                Err(_) => {
                    let mut guard = self.subscribed.lock().await;
                    restore_previous_sub(&mut guard, &session_id, previous);
                    self.send_error(
                        Some(&session_id),
                        "REPLAY_FAILED",
                        "session event replay unavailable",
                    );
                    return;
                }
            }
        }

        let snapshot_frame = match self
            .state
            .kernel
            .events()
            .request(EventEnvelope::new(
                "agent.command.snapshot",
                "host.ws",
                &self.principal,
                json!({ "session_id": session_id }),
            ))
            .await
        {
            Ok(val) => match serde_json::from_value::<ServerWireFrame>(val) {
                Ok(frame) => frame,
                Err(_) => {
                    let mut guard = self.subscribed.lock().await;
                    restore_previous_sub(&mut guard, &session_id, previous);
                    self.send_error(
                        Some(&session_id),
                        "SNAPSHOT_INVALID",
                        "invalid snapshot frame",
                    );
                    return;
                }
            },
            Err(_) => {
                let mut guard = self.subscribed.lock().await;
                restore_previous_sub(&mut guard, &session_id, previous);
                self.send_error(
                    Some(&session_id),
                    "SNAPSHOT_FAILED",
                    "session snapshot unavailable",
                );
                return;
            }
        };

        if !send_frame_or_closed(
            &self.out_tx,
            &self.close_rx,
            OutboundWsMsg::Frame(snapshot_frame),
        )
        .await
        {
            let mut guard = self.subscribed.lock().await;
            restore_previous_sub(&mut guard, &session_id, previous);
            return;
        }

        // Atomically transition Buffering -> Live and flush buffered frames synchronously
        // via non-blocking `try_send` BEFORE dropping `guard` (zero `.await` under lock)
        // so live frames cannot overtake buffered frames.
        let dedup_watermark = max_replayed_seq.or(after_seq);
        let mut needs_resync = false;
        {
            let mut guard = self.subscribed.lock().await;
            let (buffered, overflowed) =
                match guard.insert(session_id.clone(), SubState::Live(dedup_watermark)) {
                    Some(SubState::Buffering { frames, overflowed }) => (frames, overflowed),
                    _ => (Vec::new(), false),
                };
            if overflowed {
                needs_resync = true;
            }
            for frame in buffered {
                if already_replayed(dedup_watermark, &frame) {
                    continue;
                }
                if let Err(mpsc::error::TrySendError::Full(_)) =
                    self.out_tx.try_send(OutboundWsMsg::Frame(frame))
                {
                    needs_resync = true;
                }
            }
        }
        if needs_resync {
            mark_lagged(&self.lagged_sessions, &self.resync_notify, &session_id);
        }
    }

    async fn handle_client_text(&self, text: &str) {
        let cmd: ClientWireCommand = match serde_json::from_str(text) {
            Ok(c) => c,
            Err(_) => {
                self.send_error(None, "INVALID_COMMAND", "invalid wire command");
                return;
            }
        };

        if let ClientWireCommand::Subscribe {
            session_id,
            after_seq,
        } = cmd
        {
            self.subscribe_session(session_id, after_seq).await;
            return;
        }
        self.dispatch_authorized_write(cmd).await
    }
}

pub(crate) async fn handle_socket_with_ping_interval(
    socket: WebSocket,
    state: ApiState,
    principal: PrincipalContext,
    initial_session: Option<String>,
    ping_interval: Duration,
) {
    let _ws_guard = state.metrics.track_ws_connection();
    let (mut sender, mut receiver) = socket.split();
    let subscribed: SubMap = Arc::new(Mutex::new(BTreeMap::new()));
    let lagged_sessions: LaggedSet = Arc::new(StdMutex::new(BTreeSet::new()));
    let resync_notify = Arc::new(Notify::new());
    let (close_tx_raw, mut close_rx) = watch::channel(false);
    let close_tx = Arc::new(close_tx_raw);
    let missed_pongs = Arc::new(AtomicU8::new(0));
    let (out_tx, mut out_rx) = mpsc::channel::<OutboundWsMsg>(WS_OUTBOX_CAPACITY);

    let writer_missed_pongs = Arc::clone(&missed_pongs);
    let writer_close = Arc::clone(&close_tx);
    let writer_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(ping_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                maybe_msg = out_rx.recv() => {
                    let Some(OutboundWsMsg::Frame(frame)) = maybe_msg else { break; };
                    if let Ok(json_text) = serde_json::to_string(&frame) {
                        if sender.send(Message::Text(json_text.into())).await.is_err() {
                            break;
                        }
                    }
                }
                _ = ticker.tick() => {
                    let missed = writer_missed_pongs.fetch_add(1, Ordering::SeqCst);
                    if missed >= WS_MAX_MISSED_PONGS {
                        let _ = sender.send(Message::Close(None)).await;
                        break;
                    }
                    if sender.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = writer_close.send(true);
    });

    let resync_task = {
        let lagged_for_task = Arc::clone(&lagged_sessions);
        let notify_for_task = Arc::clone(&resync_notify);
        let mut close_for_task = close_rx.clone();
        let sub_for_task = Arc::clone(&subscribed);
        let events_for_task = state.kernel.events().clone();
        let principal_for_task = principal.clone();
        let out_tx_for_task = out_tx.clone();
        tokio::spawn(async move {
            loop {
                if *close_for_task.borrow() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = wait_closed(&mut close_for_task) => break,
                    _ = notify_for_task.notified() => {}
                }
                loop {
                    if *close_for_task.borrow() {
                        return;
                    }
                    let pending: Vec<String> = {
                        let mut guard = lagged_for_task.lock().unwrap_or_else(|e| e.into_inner());
                        std::mem::take(&mut *guard).into_iter().collect()
                    };
                    if pending.is_empty() {
                        break;
                    }
                    for sid in pending {
                        let is_live =
                            matches!(sub_for_task.lock().await.get(&sid), Some(SubState::Live(_)));
                        if !is_live {
                            continue;
                        }
                        if let Ok(val) = events_for_task
                            .request(EventEnvelope::new(
                                "agent.command.snapshot",
                                "host.ws",
                                &principal_for_task,
                                json!({ "session_id": sid }),
                            ))
                            .await
                        {
                            let still_live = matches!(
                                sub_for_task.lock().await.get(&sid),
                                Some(SubState::Live(_))
                            );
                            if !still_live {
                                continue;
                            }
                            if let Ok(frame) = serde_json::from_value::<ServerWireFrame>(val) {
                                if !send_frame_or_closed(
                                    &out_tx_for_task,
                                    &close_for_task,
                                    OutboundWsMsg::Frame(frame),
                                )
                                .await
                                {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        })
    };

    // Subscribe on HostEventBus strictly scoped to this principal's tenant_id.
    // Empty `subscribed` NEVER receives wildcard session broadcasts (unconditionally).
    let conn_effects = EffectStack::new();
    {
        let sub_for_events = Arc::clone(&subscribed);
        let lagged_for_events = Arc::clone(&lagged_sessions);
        let resync_for_events = Arc::clone(&resync_notify);
        let tx_for_events = out_tx.clone();
        let is_superadmin = principal.is_platform_superadmin();
        let caller_tenant = principal.tenant_id.clone();
        let tenant_scope = if is_superadmin {
            "*".to_string()
        } else {
            caller_tenant.clone()
        };
        state.kernel.events().subscribe(
            "host.ws",
            "wire.*",
            tenant_scope,
            Arc::new(move |env: EventEnvelope| {
                let sub = Arc::clone(&sub_for_events);
                let lagged = Arc::clone(&lagged_for_events);
                let notify = Arc::clone(&resync_for_events);
                let tx = tx_for_events.clone();
                let caller_tenant = caller_tenant.clone();
                Box::pin(async move {
                    if !is_superadmin && env.tenant_id != caller_tenant {
                        return;
                    }
                    let Ok(frame) = serde_json::from_value::<ServerWireFrame>(env.payload) else {
                        return;
                    };
                    let sid = match &frame {
                        ServerWireFrame::SessionEvent { session_id, .. }
                        | ServerWireFrame::StreamFrame { session_id, .. }
                        | ServerWireFrame::Projection { session_id, .. } => {
                            Some(session_id.clone())
                        }
                        ServerWireFrame::Error { session_id, .. } => session_id.clone(),
                    };
                    let Some(id) = sid else {
                        tracing::warn!(
                            topic = %env.topic,
                            source_plugin = %env.source_plugin,
                            "dropping unscoped ServerWireFrame::Error without session_id from wire.* bus"
                        );
                        return;
                    };
                    let mut guard = sub.lock().await;
                    match guard.get_mut(&id) {
                        Some(SubState::Live(through)) => {
                            if already_replayed(*through, &frame) {
                                return;
                            }
                            let is_full = matches!(
                                tx.try_send(OutboundWsMsg::Frame(frame)),
                                Err(mpsc::error::TrySendError::Full(_))
                            );
                            drop(guard);
                            if is_full {
                                tracing::warn!(
                                    session_id = %id,
                                    "WS outbox full; scheduling Projection resync"
                                );
                                mark_lagged(&lagged, &notify, &id);
                            }
                        }
                        Some(SubState::Buffering { frames, overflowed }) => {
                            if frames.len() < MAX_SUB_BUFFER_FRAMES {
                                frames.push(frame);
                            } else {
                                *overflowed = true;
                            }
                        }
                        None => {}
                    }
                })
            }),
            &conn_effects,
        );
    }

    let ctx = WsConnCtx {
        state,
        principal,
        subscribed,
        lagged_sessions,
        resync_notify,
        close_rx: close_rx.clone(),
        out_tx: out_tx.clone(),
    };

    if let Some(sid) = initial_session {
        ctx.subscribe_session(sid, None).await;
    }

    loop {
        if *close_rx.borrow() || ctx.state.shutdown.is_cancelled() {
            break;
        }
        let next_msg = tokio::select! {
            biased;
            _ = ctx.state.shutdown.cancelled() => break,
            _ = wait_closed(&mut close_rx) => break,
            msg = receiver.next() => msg,
        };
        let Some(Ok(msg)) = next_msg else {
            break;
        };
        match msg {
            // Axum's underlying tungstenite transport automatically replies with
            // RFC 6455 Pong echoing the exact Ping payload; reset liveness counter here.
            Message::Ping(_) | Message::Pong(_) => {
                missed_pongs.store(0, Ordering::SeqCst);
            }
            Message::Close(_) => break,
            Message::Binary(_) => {}
            Message::Text(text) => {
                ctx.handle_client_text(&text).await;
            }
        }
    }

    let _ = close_tx.send(true);
    conn_effects.dispose().await;
    resync_task.abort();
    writer_task.abort();
}

#[cfg(test)]
#[path = "ws_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ws_iter2_tests.rs"]
mod iter2_tests;
