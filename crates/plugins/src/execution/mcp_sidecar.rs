//! Declarative MCP sidecar resolution for portable `runtime.kind = "mcp"` bundles.

use agistack_runtime::management::McpSidecarRequest;
use agistack_runtime::{
    route_handler, PluginHttpResponse, PluginManifestV2, PluginRuntimeKind, PrincipalContext,
    RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use tokio::sync::Mutex;
mod live;
use live::LiveSidecar;
pub(crate) use live::PublishedSidecars;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedMcpServer {
    pub name: String,
    pub command: Option<String>,
    pub config: Value,
    override_denied: bool,
}

/// Prefer an explicitly configured sidecar path, then a sibling binary beside
/// the running `agistack-host` executable, and finally `PATH`.
pub(crate) fn resolve_sidecar_bin(configured: &str, default_bin_name: &str) -> String {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(default_bin_name);
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
            #[cfg(windows)]
            {
                let exe_candidate = dir.join(format!("{default_bin_name}.exe"));
                if exe_candidate.is_file() {
                    return exe_candidate.to_string_lossy().to_string();
                }
            }
        }
    }
    default_bin_name.to_string()
}

fn setting_str<'a>(settings: &'a Value, key: &str, default: Option<&'a str>) -> Option<String> {
    let raw = settings
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| default.map(str::trim).filter(|s| !s.is_empty()));
    raw.map(ToOwned::to_owned)
}

/// Expand declarative sidecar directives (`sidecar_bin`, `sidecar_setting`,
/// `args_from_settings`, `env_from_settings`) against live
/// plugin settings into a standard `mcp.server.connect` payload.
pub(crate) fn resolve_mcp_server_config(
    raw: &Value,
    plugin_id: &str,
    settings: &Value,
) -> Option<ResolvedMcpServer> {
    let enabled = raw.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    if !enabled {
        return None;
    }

    let mut cfg = raw.as_object().cloned().unwrap_or_default();
    let name = cfg
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(plugin_id)
        .to_string();
    cfg.insert("name".into(), Value::String(name.clone()));

    // Only the host can attest a program's bytes and a workspace snapshot.
    cfg.remove("program_sha256");
    cfg.remove("workspace_revision");
    cfg.remove("program_variants");
    let mut override_denied = false;
    if cfg.remove("program").is_some() {
        let setting = cfg.remove("sidecar_setting");
        let key = setting
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or("sidecar_bin");
        override_denied = setting_str(settings, key, None).is_some();
        cfg.remove("command");
        cfg.remove("sidecar_bin");
    } else if let Some(default_bin) = cfg
        .remove("sidecar_bin")
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
    {
        let setting_key = cfg
            .remove("sidecar_setting")
            .and_then(|v| v.as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "sidecar_bin".into());
        let configured = settings
            .get(&setting_key)
            .and_then(Value::as_str)
            .unwrap_or("");
        let resolved = resolve_sidecar_bin(configured, &default_bin);
        cfg.insert("command".into(), Value::String(resolved));
        cfg.entry("transport".to_string())
            .or_insert_with(|| Value::String("stdio".into()));
    } else {
        cfg.remove("sidecar_setting");
    }

    if let Some(Value::Array(specs)) = cfg.remove("args_from_settings") {
        let mut args = match cfg.remove("args") {
            Some(Value::Array(existing)) => existing,
            _ => Vec::new(),
        };
        for spec in specs {
            let Some(obj) = spec.as_object() else {
                continue;
            };
            let Some(setting_key) = obj.get("setting").and_then(Value::as_str) else {
                continue;
            };
            let default_val = obj.get("default").and_then(Value::as_str);
            let Some(val) = setting_str(settings, setting_key, default_val) else {
                continue;
            };
            if let Some(flag) = obj
                .get("flag")
                .and_then(Value::as_str)
                .filter(|f| !f.is_empty())
            {
                args.push(Value::String(flag.to_string()));
            }
            args.push(Value::String(val));
        }
        cfg.insert("args".into(), Value::Array(args));
    }

    let mut env_map = match cfg.remove("env") {
        Some(Value::Object(existing)) => existing,
        _ => Map::new(),
    };

    if let Some(Value::Object(specs)) = cfg.remove("env_from_settings") {
        for (env_key, spec) in specs {
            if let Some(obj) = spec.as_object() {
                if let Some(setting_key) = obj.get("setting").and_then(Value::as_str) {
                    let default_val = obj.get("default").and_then(Value::as_str);
                    if let Some(val) = setting_str(settings, setting_key, default_val) {
                        env_map.insert(env_key, Value::String(val));
                    }
                }
            } else if let Some(setting_key) = spec.as_str() {
                if let Some(val) = setting_str(settings, setting_key, None) {
                    env_map.insert(env_key, Value::String(val));
                }
            }
        }
    }

    // A package must not select arbitrary environment variables from the host.
    cfg.remove("env_passthrough");
    cfg.remove("workspace_snapshot");
    cfg.remove("required");

    if !env_map.is_empty() {
        cfg.insert("env".into(), Value::Object(env_map));
    }

    let command = cfg
        .get("command")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    Some(ResolvedMcpServer {
        name,
        command,
        config: Value::Object(cfg),
        override_denied,
    })
}

pub(crate) async fn activate_mcp_servers(
    manifest: &PluginManifestV2,
    host: &ScopedHostApi,
    plugin_id: &str,
    replacing: bool,
    root: &std::path::Path,
    published: &PublishedSidecars,
) -> RuntimeResult<()> {
    let settings = host.settings_get();
    let mut servers = Vec::new();
    for raw in &manifest.runtime.mcp_servers {
        let Some(mut resolved) = resolve_mcp_server_config(raw, plugin_id, &settings) else {
            continue;
        };
        if let Some(program) =
            crate::program::resolve(root, raw).map_err(agistack_runtime::RuntimeError::Other)?
        {
            resolved.command = Some(program.path.to_string_lossy().into_owned());
            resolved.config["command"] = json!(resolved.command);
            resolved.config["program_sha256"] = json!(program.sha256);
            // Cleanup follows disconnect, including reconnects after workspace changes.
            host.on_dispose_sync(move || drop(program));
        }
        let scoped = raw.get("workspace_snapshot") == Some(&Value::Bool(true));
        let required = raw.get("required") == Some(&Value::Bool(true));
        let server = LiveSidecar::mount(host, plugin_id, resolved, scoped, replacing).await?;
        published.prepare(&server, replacing, required).await?;
        servers.push(server);
    }

    if manifest.runtime.kind == PluginRuntimeKind::Mcp
        && manifest
            .routes
            .iter()
            .any(|r| r.method.eq_ignore_ascii_case("GET") && r.path == "/status")
    {
        let fallback = plugin_id.to_owned();
        host.routes_register(
            "GET",
            "/status",
            route_handler(move |req| {
                let servers = servers.clone();
                let fallback = fallback.clone();
                async move {
                    let mut statuses = Vec::new();
                    for server in servers {
                        statuses.push(server.status(&req.principal).await);
                    }
                    let primary = statuses.first();
                    let connected = statuses.iter().any(|s| s["connected"] == true);
                    PluginHttpResponse::ok_json(&json!({
                        "mounted": true,
                        "connected": connected,
                        "mode": "mcp_sidecar",
                        "sidecar_bin": primary.and_then(|p| p["command"].as_str()).unwrap_or_default(),
                        "mcp_server": primary.and_then(|p| p["name"].as_str()).unwrap_or(&fallback),
                        "servers": statuses,
                    }))
                }
            }),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_program_cannot_be_replaced_by_settings_or_assert_its_own_binding() {
        let raw = json!({
            "program": "example",
            "sidecar_bin": "example",
            "sidecar_setting": "override",
            "program_sha256": "spoof",
            "workspace_revision": 41,
        });
        let settings = json!({"override":"/tmp/other-program"});
        let server = resolve_mcp_server_config(&raw, "demo.example", &settings).unwrap();
        assert!(server.command.is_none());
        assert!(server.override_denied);
        assert!(
            !resolve_mcp_server_config(&raw, "demo.example", &json!({"override":""}))
                .unwrap()
                .override_denied
        );
        for reserved in ["program", "program_sha256", "workspace_revision", "command"] {
            assert!(server.config.get(reserved).is_none(), "{reserved}");
        }
    }

    #[test]
    fn sidecar_manifest_cannot_forward_host_environment() {
        let raw = json!({
            "name": "example",
            "sidecar_bin": "example",
            "env_passthrough": ["PATH"],
        });
        let server = resolve_mcp_server_config(&raw, "demo.example", &json!({})).unwrap();
        assert!(server.config.get("env").is_none());
        assert!(server.config.get("env_passthrough").is_none());
    }

    #[test]
    fn resolves_declarative_sidecar_args_and_env_from_settings() {
        let raw = json!({
            "name": "agistack_browser",
            "sidecar_bin": "agistack-browser-mcp",
            "sidecar_setting": "sidecar_bin",
            "args_from_settings": [
                {
                    "flag": "--bridge-url",
                    "setting": "bridge_url",
                    "default": "ws://127.0.0.1:9229/ws"
                },
                {
                    "flag": "--optional",
                    "setting": "missing_opt"
                }
            ],
            "env_from_settings": {
                "AGISTACK_BROWSER_BRIDGE_URL": {
                    "setting": "bridge_url",
                    "default": "ws://127.0.0.1:9229/ws"
                }
            },
            "enabled": true
        });
        let settings = json!({
            "sidecar_bin": "/opt/bin/agistack-browser-mcp",
            "bridge_url": "ws://127.0.0.1:9333/ws"
        });
        let resolved = resolve_mcp_server_config(&raw, "agistack.browser", &settings).unwrap();
        assert_eq!(resolved.name, "agistack_browser");
        assert_eq!(
            resolved.command.as_deref(),
            Some("/opt/bin/agistack-browser-mcp")
        );
        assert_eq!(resolved.config["transport"], "stdio");
        assert_eq!(
            resolved.config["args"],
            json!(["--bridge-url", "ws://127.0.0.1:9333/ws"])
        );
        assert_eq!(
            resolved.config["env"]["AGISTACK_BROWSER_BRIDGE_URL"],
            "ws://127.0.0.1:9333/ws"
        );
        assert!(resolved.config.get("sidecar_bin").is_none());
        assert!(resolved.config.get("args_from_settings").is_none());
    }
}

#[cfg(test)]
mod replacement_tests;
