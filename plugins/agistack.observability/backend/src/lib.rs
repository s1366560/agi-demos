//! Tenant-scoped telemetry and Agent decision audit over the public plugin SDK.
use agistack_observability_contracts::{TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_TELEMETRY_SUMMARY};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, GuestHostApi, PluginError, PluginHttpRequest,
    PluginHttpResponse, PluginManifestV2,
};
use serde_json::json;

#[agistack_plugin(ObservabilityFactory)]
#[derive(Default)]
pub struct ObservabilityPlugin;

pub const OBSERVABILITY_PLUGIN_ID: &str = ObservabilityPlugin::PLUGIN_ID;

#[cfg_attr(feature = "in-host", async_trait)]
#[cfg_attr(not(feature="in-host"),async_trait(?Send))]
impl AgiStackPlugin for ObservabilityPlugin {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        let (topic, payload) = match (req.method.as_str(), req.relative_path.as_str()) {
            ("GET", "/summary") => (TOPIC_AGENT_TELEMETRY_SUMMARY, json!({})),
            ("GET", "/audit") => {
                let limit = req
                    .query
                    .get("limit")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(100);
                let kind = req.query.get("kind");
                (TOPIC_AGENT_AUDIT_LIST, json!({"limit":limit,"kind":kind}))
            }
            _ => return Ok(PluginHttpResponse::not_found()),
        };
        let result = host.events_request(topic, payload).await?;
        Ok(PluginHttpResponse {
            status: 200,
            headers: [("content-type".into(), "application/json".into())].into(),
            body: serde_json::to_vec(&result)
                .map_err(|e| PluginError::new("encoding", e.to_string()))?,
        })
    }
}
