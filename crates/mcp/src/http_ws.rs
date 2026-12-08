//! Streamable HTTP (MCP 2025-03-26) and concurrent WebSocket MCP clients.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch, Mutex};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

use crate::protocol::{parse_rpc_result, McpError, McpToolInfo, MCP_PROTOCOL_VERSION};

/// MCP Streamable HTTP client with `Mcp-Session-Id` negotiation and OAuth Bearer auth.
pub struct StreamableHttpMcpClient {
    http: reqwest::Client,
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
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(call_timeout_ms.max(100)))
            .build()
            .map_err(|e| McpError::Disconnected(e.to_string()))?;

        let client = Self {
            http,
            url,
            bearer_token,
            headers,
            session_id: Mutex::new(None),
            next_id: AtomicI64::new(1),
            call_timeout: Duration::from_millis(call_timeout_ms.max(100)),
        };
        let _ = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "memstack", "version": env!("CARGO_PKG_VERSION") }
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

        let mut req = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .json(&body);

        if let Some(token) = &self.bearer_token {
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
        let text = resp
            .text()
            .await
            .map_err(|e| McpError::Disconnected(e.to_string()))?;

        if !(200..300).contains(&status) {
            return Err(McpError::Http { status, body: text });
        }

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

/// Concurrent multiplexed WebSocket MCP client.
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
        let mut req = url
            .into_client_request()
            .map_err(|e| McpError::Disconnected(e.to_string()))?;
        if let Some(token) = bearer_token {
            if let Ok(val) = format!("Bearer {token}").parse() {
                req.headers_mut().insert("Authorization", val);
            }
        }
        let (ws_stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| McpError::Disconnected(e.to_string()))?;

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
            call_timeout: Duration::from_millis(call_timeout_ms.max(100)),
            tools_changed_rx: changed_rx,
        };
        let _ = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": { "listChanged": true } },
                    "clientInfo": { "name": "memstack", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        Ok(client)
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
