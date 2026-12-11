//! `agistack-browser-mcp`: standalone MCP stdio sidecar exposing
//! `agistack-adapters-browser` out-of-process.
//!
//! Keeping browser WebSocket/CDP/image automation in an optional MCP sidecar
//! removes >10k LoC from `agistack-host` while providing accurate tool risk
//! annotations (`readOnlyHint` / `destructiveHint`) over standard MCP stdio.

use agistack_adapters_browser::{BridgeWsClient, BrowserToolHost};
use agistack_core::ports::ToolHost;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2025-03-26";
const DEFAULT_BRIDGE_URL: &str = "ws://127.0.0.1:9229/api/v1/browser-bridge/ws";

const READ_ONLY_BROWSER_TOOLS: &[&str] = &[
    "browser_list_tabs",
    "browser_snapshot",
    "browser_screenshot",
    "browser_console_logs",
    "browser_read",
];

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bridge_url = parse_arg("--bridge-url")
        .or_else(|| std::env::var("AGISTACK_BROWSER_BRIDGE_URL").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BRIDGE_URL.to_string());
    let token = std::env::var("AGISTACK_BROWSER_BRIDGE_TOKEN").unwrap_or_default();

    let client = BridgeWsClient::connect(&bridge_url, &token).await?;
    let host = BrowserToolHost::new(client);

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
        let Some(req_id) = req.get("id").cloned() else {
            continue;
        };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let response = handle_rpc(&host, req_id, method, params).await;
        let out = serde_json::to_string(&response)?;
        stdout.write_all(out.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

fn parse_arg(flag: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == flag {
            return args.next();
        }
    }
    None
}

async fn handle_rpc(
    host: &BrowserToolHost<BridgeWsClient>,
    id: Value,
    method: &str,
    params: Value,
) -> Value {
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "agistack-browser-mcp", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        "tools/list" => {
            let tools: Vec<Value> = host
                .tool_definitions()
                .unwrap_or_default()
                .into_iter()
                .map(|def| {
                    let read_only = READ_ONLY_BROWSER_TOOLS.contains(&def.name.as_str());
                    json!({
                        "name": def.name,
                        "description": def.description,
                        "inputSchema": def.input_schema,
                        "annotations": {
                            "readOnlyHint": read_only,
                            "destructiveHint": !read_only,
                        }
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
