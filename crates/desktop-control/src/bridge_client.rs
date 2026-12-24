//! Electron loopback Surface Bridge WebSocket client and pluggable transport.
//!
//! Speaks JSON-RPC 2.0 over `ws://127.0.0.1:<port>/api/v1/desktop-surface/ws`
//! authenticated with `Authorization: Bearer <token>` and NO `Origin` header
//! (matching `apps/desktop/electron/surfaceBridge.ts`). Inbound `epoch.bump`
//! notifications automatically advance [`DesktopHardwareArbiter`].
//!
//! Each live WebSocket session owns its own dedicated `mpsc::Sender<String>`
//! stored alongside `waiters` under one short synchronous mutex (never held
//! across `.await`). When a session drops, its sender is removed and its
//! receiver dropped immediately so frames from a disconnected session can
//! NEVER be replayed onto a subsequent reconnected session.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_runtime::DesktopLeaseScope;
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, ORIGIN};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::arbiter::DesktopHardwareArbiter;

pub const SURFACE_BRIDGE_PATH: &str = "/api/v1/desktop-surface/ws";

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;
type PendingMap = HashMap<u64, oneshot::Sender<Result<Value, String>>>;

const OUTBOUND_BUFFER: usize = 64;
const NOTIFICATION_BUFFER: usize = 256;
const BACKOFF_STEPS: [Duration; 4] = [
    Duration::from_millis(150),
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// Server-initiated JSON-RPC 2.0 notification from Electron's `SurfaceBridgeServer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SurfaceBridgeNotification {
    pub method: String,
    pub params: Value,
}

/// Pluggable RPC transport implemented by [`SurfaceBridgeClient`],
/// [`NoopUnavailableBridge`], and [`FakeSurfaceBridge`].
#[async_trait]
pub trait SurfaceBridgeTransport: Send + Sync {
    async fn request(
        &self,
        method: &str,
        scope: Option<&DesktopLeaseScope>,
        params: Value,
    ) -> Result<Value, String>;

    fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification>;

    fn is_connected(&self) -> bool {
        true
    }
}

struct BridgeSessionState {
    outbound: Option<mpsc::Sender<String>>,
    waiters: PendingMap,
}

struct SharedState {
    session: StdMutex<BridgeSessionState>,
    notifications: broadcast::Sender<SurfaceBridgeNotification>,
    arbiter: Arc<DesktopHardwareArbiter>,
    shutdown: AtomicBool,
    notify_shutdown: Notify,
}

/// Removes a waiter entry automatically if a `request()` future is cancelled or dropped.
struct WaiterDropGuard {
    shared: Arc<SharedState>,
    id: u64,
    armed: bool,
}

impl Drop for WaiterDropGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut session = self
                .shared
                .session
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            session.waiters.remove(&self.id);
        }
    }
}

/// Authenticated loopback WebSocket client for Electron's `SurfaceBridgeServer`.
pub struct SurfaceBridgeClient {
    next_id: AtomicU64,
    shared: Arc<SharedState>,
    task: StdMutex<Option<JoinHandle<()>>>,
}

impl SurfaceBridgeClient {
    /// Builds the canonical loopback WebSocket URL for the given port.
    pub fn ws_url(port: u16) -> String {
        format!("ws://127.0.0.1:{port}{SURFACE_BRIDGE_PATH}")
    }

    /// Connects eagerly to the loopback surface bridge and returns a live client.
    pub async fn connect(
        port: u16,
        token: String,
        arbiter: Arc<DesktopHardwareArbiter>,
    ) -> Result<Arc<Self>, String> {
        let url = Self::ws_url(port);
        let ws = establish_ws(&url, &token).await?;
        let (tx, rx) = mpsc::channel(OUTBOUND_BUFFER);
        let (notifications, _) = broadcast::channel(NOTIFICATION_BUFFER);
        let shared = Arc::new(SharedState {
            session: StdMutex::new(BridgeSessionState {
                outbound: Some(tx),
                waiters: HashMap::new(),
            }),
            notifications,
            arbiter,
            shutdown: AtomicBool::new(false),
            notify_shutdown: Notify::new(),
        });
        let task = tokio::spawn(run_ws_loop(url, token, Some((ws, rx)), Arc::clone(&shared)));
        Ok(Arc::new(Self {
            next_id: AtomicU64::new(1),
            shared,
            task: StdMutex::new(Some(task)),
        }))
    }

    /// Spawns a non-blocking reconnecting client for Desktop host boot.
    pub fn spawn_reconnecting(
        port: u16,
        token: String,
        arbiter: Arc<DesktopHardwareArbiter>,
    ) -> Arc<Self> {
        let url = Self::ws_url(port);
        let (notifications, _) = broadcast::channel(NOTIFICATION_BUFFER);
        let shared = Arc::new(SharedState {
            session: StdMutex::new(BridgeSessionState {
                outbound: None,
                waiters: HashMap::new(),
            }),
            notifications,
            arbiter,
            shutdown: AtomicBool::new(false),
            notify_shutdown: Notify::new(),
        });
        let task = tokio::spawn(run_ws_loop(url, token, None, Arc::clone(&shared)));
        Arc::new(Self {
            next_id: AtomicU64::new(1),
            shared,
            task: StdMutex::new(Some(task)),
        })
    }

    /// Stops the background WebSocket loop and fails all pending RPC calls.
    pub async fn shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.notify_shutdown.notify_waiters();
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = task {
            handle.abort();
            let _ = handle.await;
        }
        clear_session_and_fail_waiters(&self.shared, "desktop surface bridge client shut down");
    }

    #[cfg(test)]
    fn pending_waiter_count(&self) -> usize {
        self.shared
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiters
            .len()
    }
}

impl Drop for SurfaceBridgeClient {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        clear_session_and_fail_waiters(&self.shared, "desktop surface bridge client dropped");
        if let Some(handle) = self.task.lock().unwrap_or_else(|e| e.into_inner()).take() {
            handle.abort();
        }
    }
}

#[async_trait]
impl SurfaceBridgeTransport for SurfaceBridgeClient {
    async fn request(
        &self,
        method: &str,
        scope: Option<&DesktopLeaseScope>,
        params: Value,
    ) -> Result<Value, String> {
        if self.shared.shutdown.load(Ordering::SeqCst) {
            return Err("desktop surface bridge client is shut down".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        let outbound = {
            let mut session = self
                .shared
                .session
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(sender) = session.outbound.as_ref().cloned() else {
                return Err("desktop surface bridge is not connected".into());
            };
            session.waiters.insert(id, tx);
            sender
        };

        let mut drop_guard = WaiterDropGuard {
            shared: Arc::clone(&self.shared),
            id,
            armed: true,
        };

        let frame = encode_rpc_request(id, method, scope, params);
        if outbound.send(frame).await.is_err() {
            return Err("desktop surface bridge session disconnected before send".into());
        }
        let result = match rx.await {
            Ok(res) => res,
            Err(_) => Err("desktop surface bridge dropped pending response".into()),
        };
        drop_guard.armed = false;
        result
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
        self.shared.notifications.subscribe()
    }

    fn is_connected(&self) -> bool {
        if self.shared.shutdown.load(Ordering::SeqCst) {
            return false;
        }
        self.shared
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outbound
            .is_some()
    }
}

fn encode_rpc_request(
    id: u64,
    method: &str,
    scope: Option<&DesktopLeaseScope>,
    params: Value,
) -> String {
    let mut obj = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    if let (Some(scope), Some(map)) = (scope, obj.as_object_mut()) {
        map.insert(
            "scope".into(),
            json!({
                "plugin_id": scope.plugin_id,
                "generation": scope.generation,
                "lease_id": scope.lease_id,
            }),
        );
    }
    obj.to_string()
}

async fn establish_ws(url: &str, token: &str) -> Result<WsStream, String> {
    let mut req = url
        .into_client_request()
        .map_err(|e| format!("invalid surface bridge url: {e}"))?;
    req.headers_mut().remove(ORIGIN);
    let auth_value = format!("Bearer {token}")
        .parse()
        .map_err(|_| "invalid surface bridge bearer token".to_string())?;
    req.headers_mut().insert(AUTHORIZATION, auth_value);
    let ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
        max_frame_size: Some(64 << 20),
        max_message_size: Some(64 << 20),
        ..Default::default()
    };
    let (ws, _) = tokio_tungstenite::connect_async_with_config(req, Some(ws_cfg), false)
        .await
        .map_err(|e| format!("surface bridge connect failed: {e}"))?;
    Ok(ws)
}

async fn run_ws_loop(
    url: String,
    token: String,
    mut initial: Option<(WsStream, mpsc::Receiver<String>)>,
    shared: Arc<SharedState>,
) {
    let mut attempts = 0usize;
    loop {
        if shared.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let (ws, mut outbound_rx) = match initial.take() {
            Some(pair) => pair,
            None => match establish_ws(&url, &token).await {
                Ok(ws) => {
                    attempts = 0;
                    let (tx, rx) = mpsc::channel(OUTBOUND_BUFFER);
                    let mut session = shared.session.lock().unwrap_or_else(|e| e.into_inner());
                    session.outbound = Some(tx);
                    (ws, rx)
                }
                Err(err) => {
                    clear_session_and_fail_waiters(&shared, &err);
                    let delay = BACKOFF_STEPS[attempts.min(BACKOFF_STEPS.len() - 1)];
                    attempts = attempts.saturating_add(1);
                    tracing::debug!(error = %err, "desktop surface bridge connect retry scheduled");
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => continue,
                        _ = shared.notify_shutdown.notified() => return,
                    }
                }
            },
        };

        serve_ws_session(ws, &mut outbound_rx, &shared).await;
        // Drop the per-session receiver and clear session.outbound atomically so
        // no in-flight frame from this session can ever reach a reconnected socket.
        clear_session_and_fail_waiters(&shared, "desktop surface bridge connection lost");
        drop(outbound_rx);
    }
}

async fn serve_ws_session(
    ws: WsStream,
    outbound: &mut mpsc::Receiver<String>,
    shared: &Arc<SharedState>,
) {
    let (mut sink, mut stream) = ws.split();
    loop {
        tokio::select! {
            _ = shared.notify_shutdown.notified() => {
                let _ = sink.close().await;
                return;
            }
            maybe_out = outbound.recv() => {
                let Some(frame) = maybe_out else {
                    let _ = sink.close().await;
                    return;
                };
                if sink.send(Message::Text(frame)).await.is_err() {
                    return;
                }
            }
            maybe_in = stream.next() => {
                match maybe_in {
                    Some(Ok(Message::Text(text))) => handle_inbound_frame(&text, shared),
                    Some(Ok(Message::Ping(payload))) => {
                        if sink.send(Message::Pong(payload)).await.is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

fn handle_inbound_frame(raw: &str, shared: &Arc<SharedState>) {
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    if let Some(id) = parsed.get("id").and_then(Value::as_u64) {
        let waiter = shared
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiters
            .remove(&id);
        if let Some(tx) = waiter {
            if let Some(err_obj) = parsed.get("error") {
                let msg = err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("surface bridge RPC error");
                let _ = tx.send(Err(msg.to_string()));
            } else {
                let result = parsed.get("result").cloned().unwrap_or(Value::Null);
                let _ = tx.send(Ok(result));
            }
        }
        return;
    }

    if let Some(method) = parsed.get("method").and_then(Value::as_str) {
        let params = parsed.get("params").cloned().unwrap_or(json!({}));
        if method == "epoch.bump" {
            shared.arbiter.bump_epoch();
        }
        let _ = shared.notifications.send(SurfaceBridgeNotification {
            method: method.to_string(),
            params,
        });
    }
}

fn clear_session_and_fail_waiters(shared: &Arc<SharedState>, reason: &str) {
    let drained: Vec<oneshot::Sender<Result<Value, String>>> = {
        let mut session = shared.session.lock().unwrap_or_else(|e| e.into_inner());
        session.outbound = None;
        session.waiters.drain().map(|(_, tx)| tx).collect()
    };
    for tx in drained {
        let _ = tx.send(Err(reason.to_string()));
    }
}

/// Fail-closed transport used when Desktop profile starts without Electron bridge env vars.
pub struct NoopUnavailableBridge {
    notifications: broadcast::Sender<SurfaceBridgeNotification>,
}

impl Default for NoopUnavailableBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl NoopUnavailableBridge {
    pub fn new() -> Self {
        Self {
            notifications: broadcast::channel(16).0,
        }
    }
}

#[async_trait]
impl SurfaceBridgeTransport for NoopUnavailableBridge {
    async fn request(
        &self,
        _method: &str,
        _scope: Option<&DesktopLeaseScope>,
        _params: Value,
    ) -> Result<Value, String> {
        Err("desktop surface bridge is not configured".into())
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
        self.notifications.subscribe()
    }

    fn is_connected(&self) -> bool {
        false
    }
}

type FakeRpcHandler =
    Arc<dyn Fn(&str, Option<&DesktopLeaseScope>, &Value) -> Result<Value, String> + Send + Sync>;

/// Recorded call captured by [`FakeSurfaceBridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedBridgeCall {
    pub method: String,
    pub scope: Option<DesktopLeaseScope>,
    pub params: Value,
}

/// Deterministic in-memory surface bridge for unit tests without Electron.
pub struct FakeSurfaceBridge {
    calls: StdMutex<Vec<RecordedBridgeCall>>,
    handler: StdMutex<Option<FakeRpcHandler>>,
    notifications: broadcast::Sender<SurfaceBridgeNotification>,
}

impl Default for FakeSurfaceBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeSurfaceBridge {
    pub fn new() -> Self {
        Self {
            calls: StdMutex::new(Vec::new()),
            handler: StdMutex::new(None),
            notifications: broadcast::channel(64).0,
        }
    }

    pub fn set_handler(&self, handler: FakeRpcHandler) {
        let mut guard = self.handler.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(handler);
    }

    pub fn recorded_calls(&self) -> Vec<RecordedBridgeCall> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn emit_notification(&self, method: impl Into<String>, params: Value) {
        let _ = self.notifications.send(SurfaceBridgeNotification {
            method: method.into(),
            params,
        });
    }
}

#[async_trait]
impl SurfaceBridgeTransport for FakeSurfaceBridge {
    async fn request(
        &self,
        method: &str,
        scope: Option<&DesktopLeaseScope>,
        params: Value,
    ) -> Result<Value, String> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(RecordedBridgeCall {
                method: method.to_string(),
                scope: scope.cloned(),
                params: params.clone(),
            });
        let handler = self
            .handler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(handler) = handler {
            return handler(method, scope, &params);
        }
        Ok(json!({ "ok": true, "method": method }))
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
        self.notifications.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::tungstenite::http::StatusCode;

    #[tokio::test]
    async fn surface_bridge_ws_authenticates_sends_scope_and_propagates_epoch_bump() {
        let token = "test-surface-bearer-token-123".to_string();
        let expected_auth = format!("Bearer {token}");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_hdr_async(
                stream,
                move |req: &Request, resp: Response| {
                    assert_eq!(req.uri().path(), SURFACE_BRIDGE_PATH);
                    assert!(
                        req.headers().get(ORIGIN).is_none(),
                        "Origin header must be absent"
                    );
                    let auth = req
                        .headers()
                        .get(AUTHORIZATION)
                        .and_then(|v| v.to_str().ok());
                    if auth != Some(expected_auth.as_str()) {
                        return Err(tokio_tungstenite::tungstenite::http::Response::builder()
                            .status(StatusCode::UNAUTHORIZED)
                            .body(None)
                            .unwrap());
                    }
                    Ok(resp)
                },
            )
            .await
            .unwrap();

            // Receive one JSON-RPC request and verify its scope + params.
            let msg = ws.next().await.unwrap().unwrap();
            let text = msg.into_text().unwrap();
            let rpc: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(rpc["jsonrpc"], "2.0");
            assert_eq!(rpc["method"], "surface.query_state");
            assert_eq!(rpc["scope"]["plugin_id"], "agistack.opensky");
            assert_eq!(rpc["scope"]["generation"], 3);
            let reply = json!({
                "jsonrpc": "2.0",
                "id": rpc["id"],
                "result": { "tray_active": true }
            });
            ws.send(Message::Text(reply.to_string())).await.unwrap();

            // Emit outbound epoch.bump notification as Electron does on Escape / Tray Stop.
            let bump = json!({
                "jsonrpc": "2.0",
                "method": "epoch.bump",
                "params": { "epoch": 1, "reason": "escape_hotkey" }
            });
            ws.send(Message::Text(bump.to_string())).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        });

        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let initial_epoch = arbiter.current_epoch();
        let mut epoch_rx = arbiter.subscribe_epoch();
        let client = SurfaceBridgeClient::connect(port, token, Arc::clone(&arbiter))
            .await
            .unwrap();
        assert!(client.is_connected());

        let scope = DesktopLeaseScope {
            plugin_id: "agistack.opensky".into(),
            generation: 3,
            lease_id: "agistack.opensky:3:0".into(),
        };
        let res = client
            .request("surface.query_state", Some(&scope), json!({}))
            .await
            .unwrap();
        assert_eq!(res["tray_active"], true);

        tokio::time::timeout(Duration::from_secs(2), epoch_rx.changed())
            .await
            .expect("inbound epoch.bump must notify arbiter subscribers")
            .unwrap();
        assert!(arbiter.current_epoch() > initial_epoch);

        client.shutdown().await;
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn surface_bridge_cleans_up_cancelled_waiters_and_never_replays_across_reconnect() {
        let token = "test-reconnect-token".to_string();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let second_session_methods = Arc::new(StdMutex::new(Vec::<String>::new()));
        let methods_for_server = Arc::clone(&second_session_methods);

        let server_task = tokio::spawn(async move {
            // Session 1: accept, read request 1 (never reply), then drop socket on request 2.
            let (s1, _) = listener.accept().await.unwrap();
            let mut ws1 = tokio_tungstenite::accept_async(s1).await.unwrap();
            let _req1 = ws1.next().await;
            let _req2 = ws1.next().await;
            let _ = ws1.close(None).await;
            drop(ws1);

            // Session 2: accept reconnect and record every method received.
            let (s2, _) = listener.accept().await.unwrap();
            let mut ws2 = tokio_tungstenite::accept_async(s2).await.unwrap();
            if let Some(Ok(Message::Text(text))) = ws2.next().await {
                if let Ok(rpc) = serde_json::from_str::<Value>(&text) {
                    if let Some(method) = rpc.get("method").and_then(Value::as_str) {
                        methods_for_server.lock().unwrap().push(method.to_string());
                    }
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": rpc["id"],
                        "result": { "reconnected": true }
                    });
                    let _ = ws2.send(Message::Text(reply.to_string())).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        });

        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let client = SurfaceBridgeClient::connect(port, token, arbiter)
            .await
            .unwrap();

        // 1. Cancel an in-flight request via timeout -> WaiterDropGuard must clean up waiters.
        let timed_out = tokio::time::timeout(
            Duration::from_millis(40),
            client.request("surface.never_replies", None, json!({})),
        )
        .await;
        assert!(timed_out.is_err());
        assert_eq!(
            client.pending_waiter_count(),
            0,
            "cancelled request must not leak waiter entry"
        );

        // 2. Request that triggers disconnect must fail and NEVER replay onto session 2.
        let dropped = client
            .request("surface.stale_from_session_1", None, json!({}))
            .await;
        assert!(dropped.is_err());

        // Wait for reconnect to session 2, then send fresh request.
        for _ in 0..40 {
            if client.is_connected() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            client.is_connected(),
            "client should reconnect to session 2"
        );
        let fresh = client
            .request("surface.fresh_session_2", None, json!({}))
            .await
            .unwrap();
        assert_eq!(fresh["reconnected"], true);

        client.shutdown().await;
        let _ = server_task.await;
        assert_eq!(
            *second_session_methods.lock().unwrap(),
            vec!["surface.fresh_session_2".to_string()],
            "session 2 must never receive stale frames from session 1"
        );
    }
}
