//! Concurrent multiplexed stdio MCP client with background reader dispatch and
//! live `notifications/tools/list_changed` change counter.

use std::process::Stdio;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::pending::Pending;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch, Mutex};

use crate::protocol::{parse_rpc_result, McpError, McpToolInfo, MCP_PROTOCOL_VERSION};

/// Hash only a regular file selected by absolute path. In particular a
/// symlink cannot stand in for an approved private executable.
pub fn program_sha256(path: &std::path::Path) -> Result<String, McpError> {
    use sha2::{Digest, Sha256};
    if !path.is_absolute() || path.is_symlink() || !path.is_file() {
        return Err(McpError::Disconnected("invalid sidecar executable".into()));
    }
    let mut digest = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub struct StdioMcpClient {
    tx: mpsc::Sender<String>,
    pending: Pending,
    next_id: AtomicI64,
    call_timeout: Duration,
    tools_changed_rx: watch::Receiver<u64>,
    #[cfg(unix)]
    child_pgid: Option<i32>,
    _child: Mutex<Child>,
}

#[cfg(unix)]
impl Drop for StdioMcpClient {
    fn drop(&mut self) {
        if let Some(pgid) = self.child_pgid {
            if pgid > 1 {
                // Terminate the entire spawned process group so grandchildren (e.g. npx/uvx/browser workers) do not leak.
                unsafe {
                    libc::kill(-pgid, libc::SIGTERM);
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
    }
}

impl StdioMcpClient {
    pub async fn connect(
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
        cwd: Option<&str>,
        call_timeout_ms: u64,
    ) -> Result<Self, McpError> {
        Self::connect_verified(command, args, env, cwd, call_timeout_ms, None).await
    }

    pub(crate) async fn connect_verified(
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
        cwd: Option<&str>,
        call_timeout_ms: u64,
        expected: Option<&str>,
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
        #[cfg(unix)]
        cmd.process_group(0);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        if !env.is_empty() {
            cmd.envs(env);
        }

        // Repeat at every spawn, including a reconnect in a new MCP instance.
        if let Some(expected) = expected {
            if program_sha256(std::path::Path::new(command))? != expected {
                return Err(McpError::Disconnected("sidecar executable changed".into()));
            }
        }
        let mut child = cmd.spawn()?;
        #[cfg(unix)]
        let child_pgid = child.id().and_then(|pid| i32::try_from(pid).ok());
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Disconnected("missing child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Disconnected("missing child stdout".into()))?;

        let pending = Pending::default();
        // Write complete frames from a transport-owned task. Dropping the
        // caller during a partial write must not corrupt the next frame.
        let (tx, mut outgoing) = mpsc::channel::<String>(64);
        let writer_pending = pending.clone();
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(mut frame) = outgoing.recv().await {
                frame.push('\n');
                if stdin.write_all(frame.as_bytes()).await.is_err() || stdin.flush().await.is_err()
                {
                    writer_pending.close();
                    break;
                }
            }
        });
        let (changed_tx, changed_rx) = watch::channel(0u64);
        let change_counter = Arc::new(AtomicU64::new(0));

        let reader_pending = pending.clone();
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
                    reader_pending.resolve(id, parse_rpc_result(&msg));
                } else if msg.get("method").and_then(Value::as_str)
                    == Some("notifications/tools/list_changed")
                {
                    let next = reader_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = changed_tx.send(next);
                }
            }
            reader_pending.close();
        });

        let client = Self {
            tx,
            pending,
            next_id: AtomicI64::new(1),
            call_timeout: Duration::from_millis(call_timeout_ms.max(100)),
            tools_changed_rx: changed_rx,
            #[cfg(unix)]
            child_pgid,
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
        self.tx
            .send(payload)
            .await
            .map_err(|_| McpError::Disconnected("stdio writer closed".into()))
    }

    /// Issue a concurrent JSON-RPC request multiplexed by `id`.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending
            .request(&self.tx, id, method, params, self.call_timeout)
            .await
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn changed_program_is_refused_before_any_side_effect() {
        let base = std::env::temp_dir().join(format!(
            "agi-mcp-sidecar-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let program = base.join("agent");
        std::fs::write(&program, b"#!/bin/sh\nexit 0\n").unwrap();
        let approved = program_sha256(&program).unwrap();
        std::fs::write(&program, b"#!/bin/sh\ntouch changed\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let result = StdioMcpClient::connect_verified(
            program.to_str().unwrap(),
            &[],
            &Default::default(),
            base.to_str(),
            1000,
            Some(&approved),
        )
        .await;
        assert!(matches!(result, Err(McpError::Disconnected(_))));
        assert!(!base.join("changed").exists());
        std::fs::remove_dir_all(base).unwrap();
    }
}
