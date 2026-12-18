//! `agistack-cua-mcp`: standalone MCP stdio server exposing DeepSeek Harness's
//! 3-tool Computer Use surface (`cua_get_api_reference`, `cua_run_code`, `cua_reset`)
//! backed by `DshCuaEngine` and `WasmtimePtcRuntime`.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_adapters_cua::{
    cua_bridge::wrap_cua_program, CuaClient, CuaPermissionStore, CuaProvider, CuaProviderRegistry,
    DshCuaEngine, DshCuaRequest, HelperCuaProvider,
};
use agistack_core::agent::ptc::{PtcQuota, PtcRequest, PtcToolCallRecord, PtcToolInvoker};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_cua_contracts::{
    TOOL_CUA, TOOL_CUA_GET_API_REFERENCE, TOOL_CUA_RESET, TOOL_CUA_RUN_CODE,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

const PROTOCOL_VERSION: &str = "2025-03-26";

struct McpCuaInvoker {
    engine: Arc<DshCuaEngine>,
    session_id: String,
}

#[async_trait]
impl PtcToolInvoker for McpCuaInvoker {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> CoreResult<PtcToolCallRecord> {
        if tool != TOOL_CUA {
            return Err(CoreError::Tool(format!(
                "CUA_PTC_TOOL_DENIED: cua_run_code may only call '{TOOL_CUA}', not '{tool}'"
            )));
        }
        let req: DshCuaRequest = serde_json::from_value(arguments.clone())
            .map_err(|e| CoreError::Tool(format!("INVALID_PARAMS: {e}")))?;
        match self.engine.execute(&self.session_id, &req).await {
            Ok(result) => {
                let preview = result.to_string();
                Ok(PtcToolCallRecord {
                    call_id: call_id.to_string(),
                    tool: tool.to_string(),
                    arguments,
                    output: result,
                    is_error: false,
                    result_preview: preview.chars().take(200).collect(),
                })
            }
            Err(err) => {
                let msg = err.to_string();
                Ok(PtcToolCallRecord {
                    call_id: call_id.to_string(),
                    tool: tool.to_string(),
                    arguments,
                    output: json!({ "error": msg }),
                    is_error: true,
                    result_preview: msg.chars().take(200).collect(),
                })
            }
        }
    }
}

struct ServerState {
    engine: Arc<DshCuaEngine>,
    ptc: Arc<WasmtimePtcRuntime>,
    session_id: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let helper_bin = parse_arg("--helper-bin")
        .or_else(|| std::env::var("AGISTACK_CUA_HELPER_BIN").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let allow_system_input = has_flag("--allow-system-input")
        || std::env::var("AGISTACK_CUA_INPUT_MODE")
            .is_ok_and(|v| v.eq_ignore_ascii_case("foreground"));

    let mut builder = CuaClient::builder();
    if let Some(ref path) = helper_bin {
        builder = builder.helper_path(PathBuf::from(path));
    }
    let client = Arc::new(builder.build());
    let provider: Arc<dyn CuaProvider> =
        Arc::new(HelperCuaProvider::new(client, helper_bin.clone()));

    let registry = Arc::new(CuaProviderRegistry::new());
    let provider_name = provider.provider_name().to_string();
    registry
        .register(provider_name, provider)
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    let permissions = Arc::new(CuaPermissionStore::in_memory());
    let _ = permissions.set_system_input_blocked(!allow_system_input);

    // Standalone MCP sessions default to unattended per-session consent while
    // strictly enforcing forbidden targets and system-input policy.
    let engine = Arc::new(
        DshCuaEngine::new(registry, permissions, helper_bin.unwrap_or_default())
            .with_unattended_consent(true),
    );
    let session_id = std::env::var("AGISTACK_SESSION_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("cua-mcp-{}", Uuid::new_v4().simple()));

    let state = ServerState {
        engine,
        ptc: Arc::new(WasmtimePtcRuntime::new()),
        session_id,
    };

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

        let response = handle_rpc(&state, req_id, method, params).await;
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

fn has_flag(flag: &str) -> bool {
    std::env::args().skip(1).any(|a| a == flag)
}

async fn handle_rpc(state: &ServerState, id: Value, method: &str, params: Value) -> Value {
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
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [
                    {
                        "name": TOOL_CUA_GET_API_REFERENCE,
                        "description": "Read the concise Computer Use `cua` object API reference and interaction-level guidance for `cua_run_code`.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {},
                            "additionalProperties": false
                        },
                        "annotations": {
                            "readOnlyHint": true,
                            "destructiveHint": false
                        }
                    },
                    {
                        "name": TOOL_CUA_RUN_CODE,
                        "description": "Run an async JavaScript program to observe and operate desktop applications using the preinstalled global `cua` object and `inspect(...values)`.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "code": {
                                    "type": "string",
                                    "description": "Async JavaScript statements using the global `cua` object."
                                },
                                "timeout_ms": {
                                    "type": "integer",
                                    "minimum": 100,
                                    "maximum": 120000
                                }
                            },
                            "required": ["code"],
                            "additionalProperties": false
                        },
                        "annotations": {
                            "readOnlyHint": false,
                            "destructiveHint": true
                        }
                    },
                    {
                        "name": TOOL_CUA_RESET,
                        "description": "Reset retained Computer Use session handles and release any held keyboard keys or mouse buttons.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {},
                            "additionalProperties": false
                        },
                        "annotations": {
                            "readOnlyHint": false,
                            "destructiveHint": false
                        }
                    }
                ]
            }
        }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(state, name, arguments).await {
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
                        "content": [{ "type": "text", "text": err }],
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

async fn call_tool(state: &ServerState, name: &str, arguments: Value) -> Result<String, String> {
    match name {
        TOOL_CUA_GET_API_REFERENCE => Ok(state.engine.api_reference()),
        TOOL_CUA_RESET => {
            let res = state
                .engine
                .reset_session(&state.session_id)
                .await
                .map_err(|e| e.to_string())?;
            Ok(res.to_string())
        }
        TOOL_CUA_RUN_CODE => {
            let code = arguments
                .get("code")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    "INVALID_PARAMS: cua_run_code requires non-empty 'code'".to_string()
                })?;
            let mut quota = PtcQuota::default();
            if let Some(ms) = arguments.get("timeout_ms").and_then(Value::as_u64) {
                quota.max_wall_ms = ms.clamp(100, 120_000);
            }
            let req = PtcRequest {
                program_id: format!("cua-mcp-ptc-{}", Uuid::new_v4()),
                source: wrap_cua_program(code),
                input: Value::Null,
                allowed_tools: vec![TOOL_CUA.to_string()],
                quota,
            };
            let invoker = Arc::new(McpCuaInvoker {
                engine: Arc::clone(&state.engine),
                session_id: state.session_id.clone(),
            });
            let outcome = state
                .ptc
                .execute_with_arc_invoker(&req, invoker)
                .await
                .map_err(|e| e.to_string())?;
            let held = state.engine.sessions.held_inputs(&state.session_id);
            Ok(json!({
                "output": outcome.output,
                "tool_records": outcome.tool_records,
                "held_inputs": held,
            })
            .to_string())
        }
        other => Err(format!("INVALID_TOOL: unknown computer-use tool '{other}'")),
    }
}
