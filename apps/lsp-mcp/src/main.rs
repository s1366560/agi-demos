//! `agistack-lsp-mcp`: standalone MCP stdio sidecar exposing `agistack-lsp`
//! (4 closed read-only code intelligence operations) out-of-process.

use std::path::{Path, PathBuf};

use agistack_core::ports::{mcp_sidecar::SidecarCaller, ToolHost, ToolResult};
use agistack_lsp::{LspHost, LspServerConfig};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2025-03-26";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let instance = std::env::var("AGISTACK_MCP_INSTANCE_ID").ok();
    let workspace = parse_arg("--workspace")
        .or_else(|| std::env::var("AGISTACK_WORKSPACE_ROOT").ok())
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let revision = std::env::var("AGISTACK_WORKSPACE_REVISION")
        .ok()
        .and_then(|r| r.parse::<u64>().ok())
        .filter(|r| *r > 0);
    if instance.is_some() {
        let root = PathBuf::from(std::env::var("AGISTACK_WORKSPACE_ROOT")?);
        if revision.is_none()
            || !root.is_absolute()
            || workspace != root
            || root.canonicalize()? != std::env::current_dir()?.canonicalize()?
        {
            return Err("workspace binding unavailable".into());
        }
    }

    let command = parse_arg("--command")
        .or_else(|| std::env::var("AGISTACK_LSP_COMMAND").ok())
        .filter(|s| !s.trim().is_empty());
    let language = parse_arg("--language")
        .or_else(|| std::env::var("AGISTACK_LSP_LANGUAGE").ok())
        .filter(|s| !s.trim().is_empty());

    let host = build_lsp_host(&workspace, command, language);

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

        let response = if method == "tools/call"
            && instance.as_deref().is_some_and(|instance| {
                SidecarCaller::checked(&params, instance).is_none()
                    || params["_meta"]["agistack"]["workspace_revision"].as_u64() != revision
            }) {
            json!({"jsonrpc":"2.0","id":req_id,"result":{
                "isError":true,"content":[{"type":"text","text":"LSP workspace binding denied"}]
            }})
        } else {
            handle_rpc(host.as_ref(), req_id, method, params).await
        };
        let out = serde_json::to_string(&response)?;
        stdout.write_all(out.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

fn build_lsp_host(
    workspace: &Path,
    command: Option<String>,
    language: Option<String>,
) -> Option<LspHost> {
    let (lang, cmd, args) = if let Some(cmd) = command {
        if !in_path(&cmd) {
            return None;
        }
        let lang = language.unwrap_or_else(|| "rust".into());
        let args = std::env::var("AGISTACK_LSP_ARGS")
            .ok()
            .map(|r| r.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        (lang, cmd, args)
    } else {
        auto_detect_lsp(workspace)?
    };
    LspHost::new(LspServerConfig {
        language_id: lang,
        command: cmd,
        args,
        workspace_root: workspace.to_path_buf(),
        request_timeout_ms: 15_000,
    })
    .ok()
}

fn auto_detect_lsp(workspace: &Path) -> Option<(String, String, Vec<String>)> {
    let candidates: &[(&str, &str, &str, &[&str])] = &[
        ("Cargo.toml", "rust", "rust-analyzer", &[]),
        (
            "package.json",
            "typescript",
            "typescript-language-server",
            &["--stdio"],
        ),
        ("go.mod", "go", "gopls", &[]),
        (
            "pyproject.toml",
            "python",
            "pyright-langserver",
            &["--stdio"],
        ),
    ];
    for (marker, lang, bin, args) in candidates {
        if workspace.join(marker).exists() && in_path(bin) {
            return Some((
                (*lang).into(),
                (*bin).into(),
                args.iter().map(|s| (*s).into()).collect(),
            ));
        }
    }
    None
}

fn in_path(bin: &str) -> bool {
    if Path::new(bin).is_absolute() {
        return Path::new(bin).is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file())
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

async fn handle_rpc(host: Option<&LspHost>, id: Value, method: &str, params: Value) -> Value {
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "agistack-lsp-mcp", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        "tools/list" => {
            let tools: Vec<Value> = host
                .and_then(|h| h.tool_definitions().ok())
                .unwrap_or_default()
                .into_iter()
                .map(|def| {
                    json!({
                        "name": def.name,
                        "description": def.description,
                        "inputSchema": def.input_schema,
                        "annotations": {
                            "readOnlyHint": true,
                            "destructiveHint": false,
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
            let Some(host) = host else {
                return json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": "no LSP server configured or detected for workspace" }]
                    }
                });
            };
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let raw_args = arguments.to_string();
            let res: Result<ToolResult, _> = host.call_with_content(name, &raw_args).await;
            match res {
                Ok(tr) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": false,
                        "content": [{ "type": "text", "text": tr.output_json }]
                    }
                }),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": err.to_string() }]
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("unsupported method: {method}") }
        }),
    }
}
