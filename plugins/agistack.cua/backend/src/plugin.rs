//! CUA sidecar delegation through the MCP server contract.
use agistack_mcp_contracts::{TOPIC_MCP_CONNECT, TOPIC_MCP_DISCONNECT};
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

pub const CUA_PLUGIN_ID: &str = "agistack.cua";
const CUA_MCP_SERVER_NAME: &str = "agistack_cua";

pub struct CuaAdapterPlugin;

impl CuaAdapterPlugin {
    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
    }
}

fn sidecar_config(sidecar: &str, helper: &str) -> Value {
    let args = if helper.is_empty() {
        Vec::new()
    } else {
        vec!["--helper-bin", helper]
    };
    json!({
        "name": CUA_MCP_SERVER_NAME,
        "transport": "stdio",
        "command": sidecar,
        "args": args,
        "enabled": true,
    })
}

#[async_trait]
impl ZeroPrivilegePlugin for CuaAdapterPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let settings = host.settings_get();
        let helper = settings
            .get("helper_bin")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let sidecar = agistack_mcp::resolve_sidecar_bin(
            settings
                .get("sidecar_bin")
                .and_then(Value::as_str)
                .unwrap_or(""),
            "agistack-cua-mcp",
        );

        let cfg = sidecar_config(&sidecar, &helper);
        let connected = match host
            .events_request_with_cleanup(
                &PrincipalContext::system(),
                TOPIC_MCP_CONNECT,
                json!({ "plugin_id": CUA_PLUGIN_ID, "config": cfg }),
                TOPIC_MCP_DISCONNECT,
                json!({ "name": CUA_MCP_SERVER_NAME }),
            )
            .await
        {
            Ok(_) => true,
            Err(err) => {
                tracing::warn!(
                    sidecar = %sidecar,
                    error = %err,
                    "CUA MCP sidecar unavailable on activation"
                );
                false
            }
        };

        host.routes_register(
            "GET",
            "/status",
            route_handler(move |_| {
                let h_bin = helper.clone();
                let s_bin = sidecar.clone();
                async move {
                    PluginHttpResponse::ok_json(&json!({
                        "mounted": true,
                        "connected": connected,
                        "mode": "mcp_sidecar",
                        "sidecar_bin": s_bin,
                        "mcp_server": CUA_MCP_SERVER_NAME,
                        "helper_bin": if h_bin.is_empty() { "default" } else { h_bin.as_str() },
                    }))
                }
            }),
        )?;
        Ok(())
    }
}

pub struct CuaAdapterFactory;

impl PluginFactory for CuaAdapterFactory {
    fn manifest(&self) -> PluginManifestV2 {
        CuaAdapterPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(CuaAdapterPlugin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_is_optional_and_a_path_with_spaces_stays_one_argument() {
        assert_eq!(sidecar_config("cua", "")["args"], json!([]));
        let helper = "/Applications/Local Tool/Contents/MacOS/helper";
        let config = sidecar_config("cua", helper);
        assert_eq!(config["command"], "cua");
        assert_eq!(config["args"], json!(["--helper-bin", helper]));
    }
}
