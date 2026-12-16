//! Thin Host capability seam (`host.sandbox.tool_exec`) exposing
//! `BuiltinToolsHost` (OS-confined local/Docker sandbox tools) to the
//! portable `agistack.tools-workspace` `wasm_module` plugin.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::ports::ToolHost;
use agistack_core::SandboxMode;
use agistack_plugins::PluginManager;
use agistack_runtime::RuntimeError;
use agistack_tools_builtin::{BuiltinToolsHost, SandboxBackendMode};
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_SANDBOX_TOOL_EXEC: &str = "host.sandbox.tool_exec";

pub(crate) fn register_host_sandbox_seam(
    manager: &Arc<PluginManager>,
    workspace_root: PathBuf,
    default_sandbox_backend: String,
    default_sandbox_mode: SandboxMode,
    default_allow_network: bool,
    default_docker_image: String,
) {
    let canonical_root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.clone());
    let host = BuiltinToolsHost::new(&canonical_root, "default");
    host.set_sandbox_mode(default_sandbox_mode);
    host.set_allow_network(default_allow_network);
    host.set_docker_image(default_docker_image.clone());
    let backend_mode = if default_sandbox_backend.eq_ignore_ascii_case("docker") {
        SandboxBackendMode::Docker
    } else {
        SandboxBackendMode::Local
    };
    host.set_sandbox_backend(backend_mode);

    let effects = manager.kernel().context().effects();
    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_SANDBOX_TOOL_EXEC,
        Arc::new(move |env| {
            let tools = host.clone();
            let root = canonical_root.clone();
            let backend = default_sandbox_backend.clone();
            let mode = default_sandbox_mode;
            let net = default_allow_network;
            let image = default_docker_image.clone();
            Box::pin(async move {
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "status" => Ok(json!({
                        "ready": true,
                        "backend": backend,
                        "sandbox_mode": format!("{mode:?}").to_lowercase(),
                        "allow_network": net,
                        "docker_image": image,
                        "workspace_root": root.to_string_lossy(),
                        "tools": tools.list_tools(),
                    })),
                    "catalog" => {
                        let defs: Vec<Value> = tools
                            .tool_definitions()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|d| {
                                let risk = tools.tool_risk(&d.name);
                                json!({
                                    "plugin_id": "agistack.tools-workspace",
                                    "name": d.name,
                                    "description": d.description,
                                    "input_schema": d.input_schema,
                                    "read_only": risk.read_only,
                                    "mutating": risk.mutating,
                                    "elevated": risk.elevated,
                                })
                            })
                            .collect();
                        Ok(json!({ "tools": defs }))
                    }
                    "invoke" => {
                        let tool = env
                            .payload
                            .get("tool")
                            .and_then(Value::as_str)
                            .ok_or_else(|| RuntimeError::Other("missing tool name".into()))?;
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let output = tools
                            .call(tool, &raw)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": output }))
                    }
                    "bot_root" => Ok(json!({
                        "roots": [root.to_string_lossy()],
                    })),
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.sandbox.tool_exec action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}
