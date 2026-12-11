//! `agistack-cua-mcp`: standalone MCP stdio sidecar exposing
//! `agistack-adapters-cua` out-of-process with a properly initialized
//! `CuaCallContext` (fixing the previous `cua_session_required` defect) and
//! accurate read/mutate annotations.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_adapters_cua::{
    tool_effects, CuaCallContext, CuaClient, CuaInputMode, CuaToolEffect, CuaToolHost,
};
use agistack_core::ports::ToolHost;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

const PROTOCOL_VERSION: &str = "2025-03-26";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let helper_bin = parse_arg("--helper-bin")
        .or_else(|| std::env::var("AGISTACK_CUA_HELPER_BIN").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut builder = CuaClient::builder();
    if let Some(path) = helper_bin {
        builder = builder.helper_path(PathBuf::from(path));
    }
    let client = Arc::new(builder.build());

    let input_mode = match std::env::var("AGISTACK_CUA_INPUT_MODE")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "foreground" => CuaInputMode::Foreground,
        _ => CuaInputMode::Background,
    };

    let ctx = CuaCallContext {
        user_id: env_or("AGISTACK_USER_ID", "desktop-local"),
        tenant_id: env_or("AGISTACK_TENANT_ID", "default"),
        project_id: env_or("AGISTACK_PROJECT_ID", "default"),
        device_id: env_or("AGISTACK_DEVICE_ID", "local-device"),
        conversation_id: env_or("AGISTACK_CONVERSATION_ID", "cua-sidecar"),
        run_id: format!("cua-run-{}", Uuid::new_v4().simple()),
        session_id: env_or("AGISTACK_SESSION_ID", "cua-session"),
        input_mode,
    };

    let host = CuaToolHost::new(client).with_context(ctx);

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

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

async fn handle_rpc(host: &CuaToolHost, id: Value, method: &str, params: Value) -> Value {
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "agistack-cua-mcp", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        "tools/list" => {
            let effects = tool_effects();
            let tools: Vec<Value> = host
                .tool_definitions()
                .unwrap_or_default()
                .into_iter()
                .map(|def| {
                    let read_only =
                        matches!(effects.get(def.name.as_str()), Some(CuaToolEffect::Read));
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
            match host.call_with_content(name, &raw_args).await {
                Ok(result) => {
                    let mut content = vec![json!({ "type": "text", "text": result.output_json })];
                    for media in result.media {
                        content.push(json!({
                            "type": "resource",
                            "resource": {
                                "uri": format!("file://{}", media.artifact_path),
                                "mimeType": media.mime_type,
                            }
                        }));
                    }
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": content,
                            "isError": false
                        }
                    })
                }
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
