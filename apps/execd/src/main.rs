//! `agistack-execd`: tiny static Rust MCP stdio daemon for Docker & SSH sandboxes.
//!
//! Reuses the EXACT same `BuiltinToolsHost` (`O_NOFOLLOW` atomic FS, pure-Rust
//! unified patch, glob/grep, OS-sandboxed bash, git-filter-hardened worktree)
//! used by desktop and cloud hosts — guaranteeing 100% byte-identical tool
//! semantics while replacing the legacy 35,000-line Python `sandbox-mcp-server`.

use std::path::PathBuf;

use agistack_core::ports::ToolHost;
use agistack_tools_builtin::BuiltinToolsHost;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2025-03-26";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = parse_workspace_arg();
    let project_id = std::env::var("AGISTACK_PROJECT_ID").unwrap_or_else(|_| "sandbox".to_string());
    let host = BuiltinToolsHost::new(workspace, project_id);

    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // JSON-RPC notifications have no `id` and expect no reply.
        let Some(req_id) = id else {
            continue;
        };

        let response = handle_rpc(&host, req_id, method, params).await;
        let out = serde_json::to_string(&response)?;
        stdout.write_all(out.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

fn parse_workspace_arg() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--workspace" {
            if let Some(val) = args.next() {
                return PathBuf::from(val);
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

async fn handle_rpc(host: &BuiltinToolsHost, id: Value, method: &str, params: Value) -> Value {
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "agistack-execd", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        "tools/list" => {
            let tools: Vec<Value> = host
                .tool_definitions()
                .unwrap_or_default()
                .into_iter()
                .map(|def| {
                    json!({
                        "name": def.name,
                        "description": def.description,
                        "inputSchema": def.input_schema,
                    })
                })
                .collect();
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let raw_args = arguments.to_string();
            match host.call(name, &raw_args).await {
                Ok(text) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }
                }),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": err.to_string() }],
                        "isError": true
                    }
                }),
            }
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {other}") }
        }),
    }
}
