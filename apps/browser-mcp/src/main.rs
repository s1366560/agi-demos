//! `agistack-browser-mcp`: standalone MCP stdio sidecar exposing
//! `agistack-adapters-browser` out-of-process.
//!
//! Keeping browser WebSocket/CDP/image automation in an optional MCP sidecar
//! removes >10k LoC from `agistack-host` while providing accurate tool risk
//! annotations (`readOnlyHint` / `destructiveHint`) over standard MCP stdio.

use agistack_adapters_browser::{caller, BridgeWsClient, BrowserToolHost};
use agistack_core::ports::{mcp_sidecar::SidecarCaller, ToolHost, ToolResult};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2025-03-26";
const DEFAULT_BRIDGE_URL: &str = "ws://127.0.0.1:9229/api/v1/browser-bridge/ws";

const READ_ONLY_BROWSER_TOOLS: &[&str] = &[
    "browser_list_tabs",
    "browser_snapshot",
    "browser_screenshot",
    "browser_console_logs",
    "browser_read_operation",
];

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Install the ring CryptoProvider process-wide before `BridgeWsClient::connect`
    // invokes `tokio_tungstenite::connect_async` -> `rustls::ClientConfig::builder()`,
    // because workspace feature unification links both `aws-lc-rs` and `ring`.
    // `rustls` 0.23.48 deprecated `ring::default_provider` solely for lacking PQ KX;
    // `ring` remains the shared non-AWS TLS provider across tokio-tungstenite clients.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let bridge_url = parse_arg("--bridge-url")
        .or_else(|| std::env::var("AGISTACK_BROWSER_BRIDGE_URL").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BRIDGE_URL.to_string());
    let token = std::env::var("AGISTACK_BROWSER_BRIDGE_TOKEN").unwrap_or_default();
    let instance = std::env::var("AGISTACK_MCP_INSTANCE_ID").ok();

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

        let response = handle_bound_rpc(&host, req_id, method, params, instance.as_deref()).await;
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

async fn handle_bound_rpc<H: ToolHost>(
    host: &H,
    id: Value,
    method: &str,
    mut params: Value,
    instance: Option<&str>,
) -> Value {
    let (Some(instance), "tools/call") = (instance, method) else {
        return handle_rpc(host, id, method, params).await;
    };
    let Some(owner) = SidecarCaller::checked(&params, instance) else {
        return json!({"jsonrpc":"2.0","id":id,"result":{"isError":true,
            "content":[{"type":"text","text":"browser_binding_denied"}]}});
    };
    let scope = owner.scope_id();
    if !params["arguments"].is_object() {
        return json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"invalid arguments"}});
    }
    params["arguments"]["_run_id"] = json!(scope);
    let identity = caller::BrowserCaller {
        session_id: scope.clone(),
        main_session_id: scope.clone(),
        caller_id: scope.clone(),
        turn_id: scope,
        allow_dot: false,
    };
    caller::scope(identity, handle_rpc(host, id, method, params)).await
}

async fn handle_rpc<H: ToolHost>(host: &H, id: Value, method: &str, params: Value) -> Value {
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
            match host.call_with_content(name, &raw_args).await {
                Ok(res) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": build_tool_call_content(res),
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

const MAX_SCREENSHOT_WALK_DEPTH: usize = 16;

fn strip_data_uri_prefix(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix("data:") {
        if let Some((_meta, b64)) = rest.split_once(";base64,") {
            return b64.trim();
        }
    }
    raw.trim()
}

fn extract_inline_screenshots(value: &mut Value, depth: usize, out: &mut Vec<(String, String)>) {
    if depth > MAX_SCREENSHOT_WALK_DEPTH {
        return;
    }
    match value {
        Value::Object(map) => {
            let extracted = match (
                map.get("mimeType").and_then(Value::as_str).map(str::trim),
                map.get("dataBase64").and_then(Value::as_str).map(str::trim),
            ) {
                (Some(mime), Some(raw_b64))
                    if mime.starts_with("image/") && !raw_b64.is_empty() =>
                {
                    let b64 = strip_data_uri_prefix(raw_b64);
                    if !b64.is_empty() {
                        Some((mime.to_string(), b64.to_string()))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(pair) = extracted {
                map.remove("dataBase64");
                out.push(pair);
            }
            for child in map.values_mut() {
                extract_inline_screenshots(child, depth + 1, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_inline_screenshots(item, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn build_tool_call_content(res: ToolResult) -> Vec<Value> {
    let mut extracted_images: Vec<(String, String)> = Vec::new();
    let text_output = match serde_json::from_str::<Value>(&res.output_json) {
        Ok(mut parsed) => {
            extract_inline_screenshots(&mut parsed, 0, &mut extracted_images);
            if extracted_images.is_empty() {
                res.output_json
            } else {
                parsed.to_string()
            }
        }
        Err(_) => res.output_json,
    };

    let mut content = vec![json!({ "type": "text", "text": text_output })];
    let mut emitted_images: Vec<(String, String)> = Vec::new();

    for media in res.media {
        if let Some(rest) = media.artifact_path.strip_prefix("data:") {
            if let Some((_meta, b64)) = rest.split_once(";base64,") {
                let b64_trimmed = b64.trim();
                if !b64_trimmed.is_empty() {
                    let key = (media.mime_type.clone(), b64_trimmed.to_string());
                    if !emitted_images.contains(&key) {
                        emitted_images.push(key);
                        content.push(json!({
                            "type": "image",
                            "data": b64_trimmed,
                            "mimeType": media.mime_type,
                        }));
                    }
                    continue;
                }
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

    for (mime_type, b64) in extracted_images {
        let key = (mime_type.clone(), b64.clone());
        if !emitted_images.contains(&key) {
            emitted_images.push(key);
            content.push(json!({
                "type": "image",
                "data": b64,
                "mimeType": mime_type,
            }));
        }
    }

    content
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_adapters_browser::{BridgeEndpoint, BrowserToolHost};
    use agistack_core::agent::types::MediaAttachment;
    use agistack_core::ports::{CoreError, CoreResult};
    use agistack_mcp::parse_mcp_call_result;
    use async_trait::async_trait;

    struct MockBridgeEndpoint;

    #[async_trait]
    impl BridgeEndpoint for MockBridgeEndpoint {
        async fn request(&self, method: &str, params: Value) -> CoreResult<Value> {
            match method {
                "getTabs" => Ok(json!({"tabs":[{"tabId":7,"url":"https://example.com/"}]})),
                "attach" => Ok(json!({})),
                "executeCdp" => match params.get("method").and_then(Value::as_str) {
                    Some("Page.getLayoutMetrics") => Ok(json!({
                        "result": {
                            "cssLayoutViewport": { "clientWidth": 800.0, "clientHeight": 600.0 }
                        }
                    })),
                    Some("Page.captureScreenshot") => Ok(json!({
                        "result": { "data": "iVBORw0KGgo=" }
                    })),
                    other => Err(CoreError::Tool(format!("unexpected CDP method: {other:?}"))),
                },
                other => Err(CoreError::Tool(format!(
                    "unexpected bridge method: {other}"
                ))),
            }
        }

        fn subscribe_notifications(
            &self,
        ) -> tokio::sync::broadcast::Receiver<agistack_adapters_browser::protocol::BridgeNotification>
        {
            tokio::sync::broadcast::channel(1).1
        }
    }

    #[tokio::test]
    async fn authenticated_browser_owner_cannot_be_replaced_by_model_run_id() {
        let host = BrowserToolHost::new(MockBridgeEndpoint);
        let claim = json!({"name":"browser_claim_tab","arguments":{"tabId":7,"_run_id":"spoof"},
            "_meta":{"agistack":{"user_id":"alice","tenant_id":"t","instance_id":"one"}}});
        let rpc = |params| handle_bound_rpc(&host, json!(1), "tools/call", params, Some("one"));
        assert_eq!(rpc(claim.clone()).await["result"]["isError"], false);
        let mut mark = claim;
        mark["name"] = json!("browser_mark_tab");
        mark["arguments"]["mark"] = json!("handoff");
        assert_eq!(rpc(mark.clone()).await["result"]["isError"], false);
        for key in ["user_id", "tenant_id", "session_id", "instance_id"] {
            let mut other = mark.clone();
            other["_meta"]["agistack"][key] = json!("other");
            assert_eq!(rpc(other).await["result"]["isError"], true, "{key}");
        }
    }

    #[tokio::test]
    async fn browser_screenshot_rpc_emits_mcp_image_and_roundtrips_through_mcp_parser() {
        let host = BrowserToolHost::new(MockBridgeEndpoint);
        let resp = handle_rpc(
            &host,
            json!(1),
            "tools/call",
            json!({ "name": "browser_screenshot", "arguments": { "tabId": 1 } }),
        )
        .await;

        assert_eq!(resp["result"]["isError"], false);
        let content = resp["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        let text = content[0]["text"].as_str().unwrap();
        assert!(!text.contains("dataBase64"));
        assert!(!text.contains("iVBORw0KGgo="));
        let meta: Value = serde_json::from_str(text).unwrap();
        assert_eq!(meta["mimeType"], "image/jpeg");
        assert_eq!(meta["width"], 800);
        assert_eq!(meta["height"], 600);

        assert_eq!(
            content[1],
            json!({
                "type": "image",
                "data": "iVBORw0KGgo=",
                "mimeType": "image/jpeg",
            })
        );

        let parsed = parse_mcp_call_result(&resp["result"]).unwrap();
        assert_eq!(parsed.media.len(), 1);
        assert_eq!(
            parsed.media[0],
            MediaAttachment {
                artifact_path: "data:image/jpeg;base64,iVBORw0KGgo=".into(),
                mime_type: "image/jpeg".into(),
            }
        );
        assert!(!parsed.output_json.contains("iVBORw0KGgo="));
    }

    #[tokio::test]
    async fn browser_read_tab_screenshot_emits_mcp_image_without_text_bloat() {
        let host = BrowserToolHost::new(MockBridgeEndpoint);
        let resp = handle_rpc(
            &host,
            json!(2),
            "tools/call",
            json!({
                "name": "browser_read_operation",
                "arguments": { "tabId": 1, "operation": "tab.screenshot" }
            }),
        )
        .await;

        assert_eq!(resp["result"]["isError"], false);
        let content = resp["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        let text = content[0]["text"].as_str().unwrap();
        assert!(!text.contains("dataBase64"));
        assert!(!text.contains("iVBORw0KGgo="));
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["data"], "iVBORw0KGgo=");
        assert_eq!(content[1]["mimeType"], "image/jpeg");

        let parsed = parse_mcp_call_result(&resp["result"]).unwrap();
        assert_eq!(parsed.media.len(), 1);
        assert_eq!(parsed.media[0].mime_type, "image/jpeg");
        assert!(!parsed.output_json.contains("iVBORw0KGgo="));
    }

    #[test]
    fn build_tool_call_content_handles_nested_payloads_and_deduplicates_res_media() {
        let nested = ToolResult {
            output_json: json!({
                "screenshot": { "mimeType": "image/png", "dataBase64": "QUJD" },
                "meta": "ok"
            })
            .to_string(),
            media: vec![MediaAttachment {
                artifact_path: "data:image/png;base64,QUJD".into(),
                mime_type: "image/png".into(),
            }],
            control_outcome: None,
            control_generation: None,
            permission_required: None,
        };
        let blocks = build_tool_call_content(nested);
        assert_eq!(blocks.len(), 2);
        let txt = blocks[0]["text"].as_str().unwrap();
        assert!(!txt.contains("dataBase64"));
        assert!(!txt.contains("QUJD"));
        assert!(txt.contains("\"meta\":\"ok\""));
        assert_eq!(
            blocks[1],
            json!({ "type": "image", "data": "QUJD", "mimeType": "image/png" })
        );

        let plain = ToolResult::text(json!({ "tabs": [{ "id": 1 }] }).to_string());
        let plain_blocks = build_tool_call_content(plain);
        assert_eq!(plain_blocks.len(), 1);
        assert_eq!(plain_blocks[0]["type"], "text");

        let raw_text = ToolResult::text("not-json-plain-text");
        let raw_blocks = build_tool_call_content(raw_text);
        assert_eq!(raw_blocks.len(), 1);
        assert_eq!(raw_blocks[0]["text"], "not-json-plain-text");
    }
}
