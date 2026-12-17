//! Streamable HTTP (MCP 2025-03-26) and concurrent WebSocket MCP clients
//! strictly guarded by `agistack-net-guard` (`allow_loopback: false`,
//! `allow_private_ips: false`, `follow_redirects: false` across all profiles).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_net_guard::tokio_tungstenite::tungstenite::Message;
use agistack_net_guard::{
    connect_ws_pinned, read_response_bytes_truncated, read_response_text_strict,
    validate_url_static, NetGuardError, NetGuardPolicy, ValidatedHttpClient,
};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch, Mutex};

use crate::protocol::{parse_rpc_result, McpError, McpToolInfo, MCP_PROTOCOL_VERSION};

const MCP_HTTP_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MCP_ERROR_SNIPPET_BYTES: usize = 64 * 1024;
const MCP_CONNECT_TIMEOUT_CAP_SECS: u64 = 10;

fn mcp_net_guard_policy(call_timeout: Duration) -> NetGuardPolicy {
    NetGuardPolicy::global()
        .with_timeout(call_timeout)
        .with_connect_timeout(call_timeout.min(Duration::from_secs(MCP_CONNECT_TIMEOUT_CAP_SECS)))
        .with_max_response_bytes(MCP_HTTP_MAX_RESPONSE_BYTES)
}

fn map_net_guard_err(err: NetGuardError) -> McpError {
    let msg = err.to_string();
    if msg.starts_with("SSRF_DENIED: ") {
        McpError::SsrfDenied(msg)
    } else {
        McpError::Disconnected(msg)
    }
}

/// MCP Streamable HTTP client with `Mcp-Session-Id` negotiation, OAuth Bearer auth,
/// and per-request `agistack-net-guard` DNS pinning and bounded reads.
pub struct StreamableHttpMcpClient {
    policy: NetGuardPolicy,
    url: String,
    bearer_token: Option<String>,
    headers: BTreeMap<String, String>,
    session_id: Mutex<Option<String>>,
    next_id: AtomicI64,
    call_timeout: Duration,
}

impl StreamableHttpMcpClient {
    pub async fn connect(
        url: String,
        bearer_token: Option<String>,
        headers: BTreeMap<String, String>,
        call_timeout_ms: u64,
    ) -> Result<Self, McpError> {
        let call_timeout = Duration::from_millis(call_timeout_ms.max(100));
        let policy = mcp_net_guard_policy(call_timeout);
        Self::connect_with_policy_inner(url, bearer_token, headers, call_timeout, policy).await
    }

    #[cfg(test)]
    pub(crate) async fn connect_with_policy(
        url: String,
        bearer_token: Option<String>,
        headers: BTreeMap<String, String>,
        call_timeout_ms: u64,
        policy: NetGuardPolicy,
    ) -> Result<Self, McpError> {
        let call_timeout = Duration::from_millis(call_timeout_ms.max(100));
        Self::connect_with_policy_inner(url, bearer_token, headers, call_timeout, policy).await
    }

    async fn connect_with_policy_inner(
        url: String,
        bearer_token: Option<String>,
        headers: BTreeMap<String, String>,
        call_timeout: Duration,
        policy: NetGuardPolicy,
    ) -> Result<Self, McpError> {
        validate_url_static(&url, &policy).map_err(map_net_guard_err)?;
        let client = Self {
            policy,
            url,
            bearer_token,
            headers,
            session_id: Mutex::new(None),
            next_id: AtomicI64::new(1),
            call_timeout,
        };
        let _ = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "agistack", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        Ok(client)
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let (http, parsed) = ValidatedHttpClient::new(self.policy.clone())
            .prepare_url(&self.url)
            .await
            .map_err(map_net_guard_err)?;

        let mut req = http
            .post(parsed)
            .header("Accept", "application/json, text/event-stream")
            .json(&body);

        if let Some(token) = self
            .bearer_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            req = req.bearer_auth(token);
        }
        if let Some(sid) = self.session_id.lock().await.clone() {
            req = req.header("Mcp-Session-Id", sid);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }

        let resp = tokio::time::timeout(self.call_timeout, req.send())
            .await
            .map_err(|_| McpError::TimedOut(self.call_timeout.as_millis() as u64))?
            .map_err(|e| McpError::Disconnected(e.to_string()))?;

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *self.session_id.lock().await = Some(sid.to_string());
        }

        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if !(200..300).contains(&status) {
            let err_body = tokio::time::timeout(
                self.call_timeout,
                read_response_bytes_truncated(resp, MCP_ERROR_SNIPPET_BYTES),
            )
            .await
            .map_err(|_| McpError::TimedOut(self.call_timeout.as_millis() as u64))?
            .map(|b| String::from_utf8_lossy(&b.bytes).into_owned())
            .unwrap_or_default();
            return Err(McpError::Http {
                status,
                body: err_body,
            });
        }

        let text = tokio::time::timeout(
            self.call_timeout,
            read_response_text_strict(resp, self.policy.max_response_bytes),
        )
        .await
        .map_err(|_| McpError::TimedOut(self.call_timeout.as_millis() as u64))?
        .map_err(map_net_guard_err)?;

        if content_type.contains("text/event-stream") {
            // Extract the matching JSON-RPC response from SSE data lines.
            for line in text.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    if let Ok(val) = serde_json::from_str::<Value>(data.trim()) {
                        if val.get("id").and_then(Value::as_i64) == Some(id) {
                            return parse_rpc_result(&val);
                        }
                    }
                }
            }
            return Err(McpError::Disconnected(
                "no matching JSON-RPC SSE response".into(),
            ));
        }

        let val: Value = serde_json::from_str(&text)?;
        parse_rpc_result(&val)
    }

    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        let result = self.request("tools/list", json!({})).await?;
        let tools_val = result.get("tools").cloned().unwrap_or_else(|| json!([]));
        Ok(serde_json::from_value(tools_val)?)
    }

    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, McpError> {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
        .await
    }
}

type WsPending = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, McpError>>>>>;

/// Concurrent multiplexed WebSocket MCP client connected via pinned `agistack-net-guard`.
pub struct WebSocketMcpClient {
    tx: tokio::sync::mpsc::UnboundedSender<String>,
    pending: WsPending,
    next_id: AtomicI64,
    call_timeout: Duration,
    tools_changed_rx: watch::Receiver<u64>,
}

impl WebSocketMcpClient {
    pub async fn connect(
        url: &str,
        bearer_token: Option<&str>,
        call_timeout_ms: u64,
    ) -> Result<Self, McpError> {
        let call_timeout = Duration::from_millis(call_timeout_ms.max(100));
        let policy = mcp_net_guard_policy(call_timeout);
        Self::connect_with_policy_inner(url, bearer_token, call_timeout, policy).await
    }

    #[cfg(test)]
    pub(crate) async fn connect_with_policy(
        url: &str,
        bearer_token: Option<&str>,
        call_timeout_ms: u64,
        policy: NetGuardPolicy,
    ) -> Result<Self, McpError> {
        let call_timeout = Duration::from_millis(call_timeout_ms.max(100));
        Self::connect_with_policy_inner(url, bearer_token, call_timeout, policy).await
    }

    async fn connect_with_policy_inner(
        url: &str,
        bearer_token: Option<&str>,
        call_timeout: Duration,
        policy: NetGuardPolicy,
    ) -> Result<Self, McpError> {
        let mut headers = Vec::new();
        if let Some(token) = bearer_token.map(str::trim).filter(|t| !t.is_empty()) {
            headers.push(("Authorization".to_string(), format!("Bearer {token}")));
        }

        let (ws_stream, _) = connect_ws_pinned(url, &headers, &policy)
            .await
            .map_err(map_net_guard_err)?;

        let (mut write, mut read) = ws_stream.split();
        let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let pending: WsPending = Arc::new(Mutex::new(HashMap::new()));
        let (changed_tx, changed_rx) = watch::channel(0u64);
        let counter = Arc::new(AtomicU64::new(0));

        tokio::spawn(async move {
            while let Some(text) = out_rx.recv().await {
                if write.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
        });

        let read_pending = Arc::clone(&pending);
        tokio::spawn(async move {
            while let Some(Ok(msg)) = read.next().await {
                let Message::Text(text) = msg else {
                    continue;
                };
                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = val.get("id").and_then(Value::as_i64) {
                    if let Some(tx) = read_pending.lock().await.remove(&id) {
                        let _ = tx.send(parse_rpc_result(&val));
                    }
                } else if val.get("method").and_then(Value::as_str)
                    == Some("notifications/tools/list_changed")
                {
                    let next = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = changed_tx.send(next);
                }
            }
            let mut guard = read_pending.lock().await;
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err(McpError::Disconnected("websocket closed".into())));
            }
        });

        let client = Self {
            tx: out_tx,
            pending,
            next_id: AtomicI64::new(1),
            call_timeout,
            tools_changed_rx: changed_rx,
        };
        let _ = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": { "listChanged": true } },
                    "clientInfo": { "name": "agistack", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        Ok(client)
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.tools_changed_rx.has_changed().is_ok()
    }

    pub fn tools_changed_generation(&self) -> u64 {
        *self.tools_changed_rx.borrow()
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        if self.tx.send(payload).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(McpError::Disconnected("websocket writer closed".into()));
        }

        match tokio::time::timeout(self.call_timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(McpError::Disconnected(
                "websocket response channel closed".into(),
            )),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(McpError::TimedOut(self.call_timeout.as_millis() as u64))
            }
        }
    }

    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        let result = self.request("tools/list", json!({})).await?;
        let tools_val = result.get("tools").cloned().unwrap_or_else(|| json!([]));
        Ok(serde_json::from_value(tools_val)?)
    }

    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, McpError> {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agistack_net_guard::tokio_tungstenite::tungstenite::handshake::server::{
        ErrorResponse, Request, Response,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn mcp_http_and_ws_strictly_reject_ssrf_targets_under_strict_policy() {
        agistack_net_guard::with_global_policy_async(
            agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
            || async {
                mcp_http_and_ws_ssrf_inner().await;
            },
        )
        .await;
    }

    async fn mcp_http_and_ws_ssrf_inner() {
        for bad_http in [
            "http://127.0.0.1:8080/mcp",
            "http://localhost:8080/mcp",
            "http://localhost./mcp",
            "http://[::1]:8080/mcp",
            "http://[::ffff:127.0.0.1]:8080/mcp",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/mcp",
            "http://100.64.0.1/mcp",
            "http://metadata.google.internal/mcp",
            "file:///etc/passwd",
            "ws://1.1.1.1/mcp",
        ] {
            let err = StreamableHttpMcpClient::connect(
                bad_http.to_string(),
                None,
                BTreeMap::new(),
                3_000,
            )
            .await
            .err()
            .unwrap();
            assert!(
                matches!(err, McpError::SsrfDenied(_)),
                "expected SsrfDenied for HTTP {bad_http}, got {err}"
            );
            assert!(err.to_string().starts_with("SSRF_DENIED: "));
        }

        for bad_ws in [
            "ws://127.0.0.1:8080/mcp",
            "ws://localhost:8080/mcp",
            "ws://localhost./mcp",
            "ws://[::1]:8080/mcp",
            "ws://[::ffff:127.0.0.1]:8080/mcp",
            "ws://169.254.169.254/mcp",
            "ws://10.0.0.1/mcp",
            "ws://100.64.0.1/mcp",
            "ws://metadata.google.internal/mcp",
            "http://1.1.1.1/mcp",
            "file:///etc/passwd",
        ] {
            let err = WebSocketMcpClient::connect(bad_ws, None, 3_000)
                .await
                .err()
                .unwrap();
            assert!(
                matches!(err, McpError::SsrfDenied(_)),
                "expected SsrfDenied for WS {bad_ws}, got {err}"
            );
            assert!(err.to_string().starts_with("SSRF_DENIED: "));
        }
    }

    #[tokio::test]
    async fn mcp_http_blocks_redirects_and_enforces_response_size_and_auth_headers() {
        // 1. Redirect target receives zero hits.
        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let hits_bg = Arc::clone(&target_hits);
        let target_srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = target_listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let _ = s.shutdown().await;
            }
        });

        let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_addr = redir_listener.local_addr().unwrap();
        let redir_srv = tokio::spawn(async move {
            if let Ok((mut s, _)) = redir_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/mcp\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let test_policy = NetGuardPolicy::strict()
            .with_allow_loopback(true)
            .with_timeout(Duration::from_secs(5))
            .with_max_response_bytes(512);
        let err = StreamableHttpMcpClient::connect_with_policy(
            format!("http://{redir_addr}/mcp"),
            None,
            BTreeMap::new(),
            5_000,
            test_policy.clone(),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, McpError::Http { status: 302, .. }));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);
        redir_srv.abort();
        target_srv.abort();

        // 2. Oversized body rejected cleanly, and auth + custom headers forwarded on valid calls.
        let srv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let srv_addr = srv_listener.local_addr().unwrap();
        let seen_reqs = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_bg = Arc::clone(&seen_reqs);
        let mcp_srv = tokio::spawn(async move {
            for idx in 0..3 {
                let Ok((mut s, _)) = srv_listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                seen_bg.lock().await.push(raw);
                let body = match idx {
                    0 => json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":MCP_PROTOCOL_VERSION}}).to_string(),
                    1 => json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"ping","description":"ok","inputSchema":{"type":"object"}}]}}).to_string(),
                    _ => format!("{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{\"pad\":\"{}\"}}}}", "x".repeat(1024)),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let mut hdrs = BTreeMap::new();
        hdrs.insert("X-Api-Key".into(), "hdr-secret-99".into());
        let client = StreamableHttpMcpClient::connect_with_policy(
            format!("http://{srv_addr}/mcp"),
            Some("tok-http-secret".into()),
            hdrs,
            5_000,
            test_policy,
        )
        .await
        .unwrap();
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "ping");

        let oversize_err = client.call_tool("ping", json!({})).await.unwrap_err();
        assert!(oversize_err
            .to_string()
            .contains("exceeded maximum allowed size"));

        let captured = seen_reqs.lock().await;
        assert!(captured[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer tok-http-secret"));
        assert!(captured[0]
            .to_ascii_lowercase()
            .contains("x-api-key: hdr-secret-99"));
        mcp_srv.abort();
    }

    #[tokio::test]
    async fn mcp_ws_forwards_bearer_header_and_completes_rpc_over_pinned_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_auth = Arc::new(Mutex::new(None::<String>));
        let captured_bg = Arc::clone(&captured_auth);

        let srv = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let auth_slot = Arc::clone(&captured_bg);
            let Ok(mut ws) = agistack_net_guard::tokio_tungstenite::accept_hdr_async(
                stream,
                move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                    if let Some(val) = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                    {
                        if let Ok(mut guard) = auth_slot.try_lock() {
                            *guard = Some(val.to_string());
                        }
                    }
                    Ok(resp)
                },
            )
            .await
            else {
                return;
            };
            while let Some(Ok(Message::Text(txt))) = ws.next().await {
                let req: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                let id = req.get("id").cloned().unwrap_or(json!(1));
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let result = match method {
                    "initialize" => json!({ "protocolVersion": MCP_PROTOCOL_VERSION }),
                    "tools/list" => json!({
                        "tools": [{
                            "name": "ws_ping",
                            "description": "WS ping tool",
                            "inputSchema": { "type": "object", "properties": {} }
                        }]
                    }),
                    _ => json!({ "ok": true }),
                };
                let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
                let _ = ws.send(Message::Text(reply)).await;
            }
        });

        let test_policy = NetGuardPolicy::strict()
            .with_allow_loopback(true)
            .with_timeout(Duration::from_secs(5));
        let client = WebSocketMcpClient::connect_with_policy(
            &format!("ws://{addr}/mcp"),
            Some("tok-ws-secret-42"),
            5_000,
            test_policy,
        )
        .await
        .unwrap();
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "ws_ping");
        assert_eq!(
            captured_auth.lock().await.as_deref(),
            Some("Bearer tok-ws-secret-42")
        );
        srv.abort();
    }
}
