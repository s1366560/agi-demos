//! Declarative MCP sidecar resolution for portable `runtime.kind = "mcp"` bundles.

use agistack_runtime::{
    route_handler, PluginHttpResponse, PluginManifestV2, PluginRuntimeKind, PrincipalContext,
    RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedMcpServer {
    pub name: String,
    pub command: Option<String>,
    pub config: Value,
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
/// `args_from_settings`, `env_from_settings`, `env_passthrough`) against live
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

    if let Some(default_bin) = cfg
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

    if let Some(Value::Array(keys)) = cfg.remove("env_passthrough") {
        for key in keys {
            if let Some(env_key) = key.as_str().filter(|k| !k.is_empty()) {
                if let Ok(val) = std::env::var(env_key) {
                    if !val.is_empty() {
                        env_map.insert(env_key.to_string(), Value::String(val));
                    }
                }
            }
        }
    }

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
    })
}

pub(crate) async fn activate_mcp_servers(
    manifest: &PluginManifestV2,
    host: &ScopedHostApi,
    plugin_id: &str,
) -> RuntimeResult<()> {
    let system = PrincipalContext::system();
    let settings = host.settings_get();
    let mut statuses = Vec::new();

    for raw in &manifest.runtime.mcp_servers {
        let Some(resolved) = resolve_mcp_server_config(raw, plugin_id, &settings) else {
            continue;
        };
        let connected = match host
            .events_request_with_cleanup(
                &system,
                "mcp.server.connect",
                json!({ "plugin_id": plugin_id, "config": resolved.config }),
                "mcp.server.disconnect",
                json!({ "name": resolved.name }),
            )
            .await
        {
            Ok(_) => true,
            Err(err) => {
                tracing::warn!(
                    plugin = %plugin_id,
                    server = %resolved.name,
                    error = %err,
                    "failed to connect plugin MCP server"
                );
                false
            }
        };
        statuses.push(json!({
            "name": resolved.name,
            "command": resolved.command,
            "connected": connected,
        }));
    }

    if manifest.runtime.kind == PluginRuntimeKind::Mcp
        && manifest
            .routes
            .iter()
            .any(|r| r.method.eq_ignore_ascii_case("GET") && r.path == "/status")
    {
        let primary = statuses.first().cloned();
        let any_connected = statuses
            .iter()
            .any(|s| s.get("connected").and_then(Value::as_bool).unwrap_or(false));
        let sidecar_bin = primary
            .as_ref()
            .and_then(|s| s.get("command"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_default();
        let mcp_server = primary
            .as_ref()
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| plugin_id.to_string());
        host.routes_register(
            "GET",
            "/status",
            route_handler(move |_| {
                let servers = statuses.clone();
                let bin = sidecar_bin.clone();
                let srv = mcp_server.clone();
                async move {
                    PluginHttpResponse::ok_json(&json!({
                        "mounted": true,
                        "connected": any_connected,
                        "mode": "mcp_sidecar",
                        "sidecar_bin": bin,
                        "mcp_server": srv,
                        "servers": servers,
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
