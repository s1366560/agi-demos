//! `agistack-execd`: tiny static Rust MCP stdio daemon for Docker & SSH sandboxes.
//!
//! Reuses the EXACT same `BuiltinToolsHost` (`O_NOFOLLOW` atomic FS, pure-Rust
//! unified patch, glob/grep, OS-sandboxed bash, git-filter-hardened worktree)
//! used by desktop and cloud hosts — guaranteeing 100% byte-identical tool
//! semantics while replacing the legacy 35,000-line Python `sandbox-mcp-server`.

use std::path::PathBuf;

use agistack_core::ports::ToolHost;
use agistack_core::SandboxMode;
use agistack_tools_builtin::BuiltinToolsHost;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

mod skills_discover;

const PROTOCOL_VERSION: &str = "2025-03-26";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (workspace, sandbox_mode) = parse_cli_args();
    let project_id = std::env::var("AGISTACK_PROJECT_ID").unwrap_or_else(|_| "sandbox".to_string());
    let host = BuiltinToolsHost::new(workspace.clone(), project_id).with_sandbox_mode(sandbox_mode);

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

        let response = handle_rpc(&host, &workspace, req_id, method, params).await;
        let out = serde_json::to_string(&response)?;
        stdout.write_all(out.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

fn parse_cli_args() -> (PathBuf, SandboxMode) {
    let mut workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut sandbox_mode = std::env::var("AGISTACK_SANDBOX_MODE")
        .ok()
        .and_then(|s| SandboxMode::parse(&s))
        .unwrap_or(SandboxMode::WorkspaceWrite);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--workspace" {
            if let Some(val) = args.next() {
                workspace = PathBuf::from(val);
            }
        } else if arg == "--sandbox-mode" {
            if let Some(val) = args.next() {
                if let Some(parsed) = SandboxMode::parse(&val) {
                    sandbox_mode = parsed;
                }
            }
        }
    }
    (workspace, sandbox_mode)
}

async fn handle_rpc(
    host: &BuiltinToolsHost,
    workspace: &std::path::Path,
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
                "capabilities": { "tools": { "listChanged": false }, "skills": { "discover": true } },
                "serverInfo": { "name": "agistack-execd", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        "skills/discover" => {
            let parsed: skills_discover::DiscoverSkillsParams =
                serde_json::from_value(params).unwrap_or_default();
            let result = skills_discover::discover_skills_batched(workspace, &parsed);
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            })
        }
        "skills/load" => match serde_json::from_value::<skills_discover::LoadSkillParams>(params) {
            Ok(parsed) => match skills_discover::load_remote_skill(workspace, &parsed) {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": err }
                }),
            },
            Err(err) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32602, "message": format!("invalid skills/load params: {err}") }
            }),
        },
        "tools/list" => {
            let tools: Vec<Value> = host
                .tool_definitions()
                .unwrap_or_default()
                .into_iter()
                .map(|def| {
                    let risk = host.tool_risk(&def.name);
                    json!({
                        "name": def.name,
                        "description": def.description,
                        "inputSchema": def.input_schema,
                        "annotations": {
                            "readOnlyHint": risk.read_only,
                            "destructiveHint": risk.elevated,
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
                Ok(res) => {
                    let mut content = vec![json!({ "type": "text", "text": res.output_json })];
                    for media in res.media {
                        if let Some(rest) = media.artifact_path.strip_prefix("data:") {
                            if let Some((_meta, b64)) = rest.split_once(";base64,") {
                                content.push(json!({
                                    "type": "image",
                                    "data": b64,
                                    "mimeType": media.mime_type,
                                }));
                                continue;
                            }
                        }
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
