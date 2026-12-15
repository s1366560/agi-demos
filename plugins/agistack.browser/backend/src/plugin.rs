//! Browser bridge delegation through the MCP server contract.
use agistack_mcp_contracts::{TOPIC_MCP_CONNECT, TOPIC_MCP_DISCONNECT};
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

pub const BROWSER_PLUGIN_ID: &str = "agistack.browser";
const BROWSER_MCP_SERVER_NAME: &str = "agistack_browser";

pub struct BrowserAdapterPlugin;

impl BrowserAdapterPlugin {
    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
    }
}

fn sidecar_config(sidecar: &str, url: &str, token: Option<&str>) -> Value {
    let mut env = json!({"AGISTACK_BROWSER_BRIDGE_URL":url});
    if let Some(token) = token.filter(|t| !t.is_empty()) {
        env["AGISTACK_BROWSER_BRIDGE_TOKEN"] = json!(token);
    }
    json!({
        "name": BROWSER_MCP_SERVER_NAME,
        "transport": "stdio",
        "command": sidecar,
        "args": ["--bridge-url", url],
        "env": env,
        "enabled": true,
    })
}

#[async_trait]
impl ZeroPrivilegePlugin for BrowserAdapterPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let settings = host.settings_get();
        let url = settings
            .get("bridge_url")
            .and_then(Value::as_str)
            .unwrap_or("ws://127.0.0.1:9229/api/v1/browser-bridge/ws")
            .to_string();
        let sidecar = agistack_mcp::resolve_sidecar_bin(
            settings
                .get("sidecar_bin")
                .and_then(Value::as_str)
                .unwrap_or(""),
            "agistack-browser-mcp",
        );

        let token = std::env::var("AGISTACK_BROWSER_BRIDGE_TOKEN").ok();
        let cfg = sidecar_config(&sidecar, &url, token.as_deref());
        let connected = match host
            .events_request_with_cleanup(
                &PrincipalContext::system(),
                TOPIC_MCP_CONNECT,
                json!({ "plugin_id": BROWSER_PLUGIN_ID, "config": cfg }),
                TOPIC_MCP_DISCONNECT,
                json!({ "name": BROWSER_MCP_SERVER_NAME }),
            )
            .await
        {
            Ok(_) => true,
            Err(err) => {
                tracing::warn!(
                    sidecar = %sidecar,
                    error = %err,
                    "browser MCP sidecar unavailable on activation"
                );
                false
            }
        };

        host.routes_register(
            "GET",
            "/status",
            route_handler(move |_| {
                let u = url.clone();
                let bin = sidecar.clone();
                async move {
                    PluginHttpResponse::ok_json(&json!({
                        "connected": connected,
                        "mode": "mcp_sidecar",
                        "sidecar_bin": bin,
                        "mcp_server": BROWSER_MCP_SERVER_NAME,
                        "bridge_url": u,
                    }))
                }
            }),
        )?;
        Ok(())
    }
}

pub struct BrowserAdapterFactory;

impl PluginFactory for BrowserAdapterFactory {
    fn manifest(&self) -> PluginManifestV2 {
        BrowserAdapterPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(BrowserAdapterPlugin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_passes_the_bridge_credential_only_through_the_environment() {
        let url = "ws://localhost/browser";
        let config = sidecar_config("browser-bridge", url, Some("example"));
        assert_eq!(config["command"], "browser-bridge");
        assert_eq!(config["args"], json!(["--bridge-url", url]));
        assert_eq!(config["env"]["AGISTACK_BROWSER_BRIDGE_URL"], url);
        assert_eq!(config["env"]["AGISTACK_BROWSER_BRIDGE_TOKEN"], "example");
        for absent in [None, Some("")] {
            let config = sidecar_config("browser-bridge", url, absent);
            assert!(config["env"].get("AGISTACK_BROWSER_BRIDGE_TOKEN").is_none());
        }
    }
}
