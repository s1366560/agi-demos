//! Concurrent multiplexed stdio MCP client with background reader dispatch and
//! live `notifications/tools/list_changed` change counter.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, watch, Mutex};

use crate::protocol::{parse_rpc_result, McpError, McpToolInfo, MCP_PROTOCOL_VERSION};

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, McpError>>>>>;

pub struct StdioMcpClient {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: PendingMap,
    next_id: AtomicI64,
    call_timeout: Duration,
    tools_changed_rx: watch::Receiver<u64>,
    _child: Mutex<Child>,
}

impl StdioMcpClient {
    pub async fn connect(
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
        cwd: Option<&str>,
        call_timeout_ms: u64,
    ) -> Result<Self, McpError> {
        let mut cmd = Command::new(command);
        // Do not inherit the host vault bootstrap, desktop IPC secret or API keys.
        // Explicit per-server settings are applied after the system allowlist.
        cmd.env_clear();
        for key in [
            "PATH",
            "HOME",
            "TMPDIR",
            "LANG",
            "LC_ALL",
            "SystemRoot",
            "PATHEXT",
            "TEMP",
            "TMP",
            "USERPROFILE",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        if !env.is_empty() {
            cmd.envs(env);
        }

        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Disconnected("missing child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Disconnected("missing child stdout".into()))?;

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let (changed_tx, changed_rx) = watch::channel(0u64);
        let change_counter = Arc::new(AtomicU64::new(0));

        let reader_pending = Arc::clone(&pending);
        let reader_counter = Arc::clone(&change_counter);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if let Some(id) = msg.get("id").and_then(Value::as_i64) {
                    if let Some(tx) = reader_pending.lock().await.remove(&id) {
                        let _ = tx.send(parse_rpc_result(&msg));
                    }
                } else if msg.get("method").and_then(Value::as_str)
                    == Some("notifications/tools/list_changed")
                {
                    let next = reader_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = changed_tx.send(next);
                }
            }
            let mut guard = reader_pending.lock().await;
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err(McpError::Disconnected("stdio server exited".into())));
            }
        });

        let client = Self {
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            next_id: AtomicI64::new(1),
            call_timeout: Duration::from_millis(call_timeout_ms.max(100)),
            tools_changed_rx: changed_rx,
            _child: Mutex::new(child),
        };
        client.initialize().await?;
        Ok(client)
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.tools_changed_rx.has_changed().is_ok()
    }

    pub fn tools_changed_generation(&self) -> u64 {
        *self.tools_changed_rx.borrow()
    }

    async fn initialize(&self) -> Result<(), McpError> {
        let _ = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": { "listChanged": true } },
                    "clientInfo": { "name": "agistack", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        self.notify("notifications/initialized", json!({})).await
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))?;
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(payload.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        Ok(())
    }

    /// Issue a concurrent JSON-RPC request multiplexed by `id`.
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

        {
            let mut stdin = self.stdin.lock().await;
            if let Err(err) = stdin.write_all(payload.as_bytes()).await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
            if let Err(err) = stdin.write_all(b"\n").await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
            if let Err(err) = stdin.flush().await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
        }

        match tokio::time::timeout(self.call_timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(McpError::Disconnected("response channel closed".into())),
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
            json!({
                "name": name,
                "arguments": arguments,
            }),
        )
        .await
    }
}
