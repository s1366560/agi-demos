//! Tenant-scoped telemetry and Agent decision audit over the public plugin SDK.
use agistack_observability_contracts::ObservabilityRefreshDto;
use agistack_observability_contracts::{TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_TELEMETRY_SUMMARY};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, GuestHostApi, PluginError, PluginHttpRequest,
    PluginHttpResponse, PluginManifestV2,
};
use serde_json::json;

fn audit_query(req: &PluginHttpRequest) -> serde_json::Value {
    let limit = req
        .query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100)
        .min(500);
    json!({"limit":limit,"kind":req.query.get("kind")})
}

async fn refresh(host: &GuestHostApi, req: &PluginHttpRequest) -> ObservabilityRefreshDto {
    const AGENT: &str = "capability:agent-runtime";
    let mut panel = ObservabilityRefreshDto {
        version: ObservabilityPlugin::build_manifest().version,
        source_instance: None,
        summary: None,
        average_turns_per_session: None,
        audit: Vec::new(),
        failed_stage: Some("summary".into()),
    };
    let Ok((source, summary)) = host
        .events_request_capability_bound(AGENT, TOPIC_AGENT_TELEMETRY_SUMMARY, json!({}))
        .await
    else {
        return panel;
    };
    panel.source_instance = Some(source.clone());
    let Ok(summary) = serde_json::from_value(summary) else {
        return panel;
    };
    panel.summary = Some(summary);
    panel.failed_stage = Some("audit".into());
    let Ok((next, audit)) = host
        .events_request_capability_bound(AGENT, TOPIC_AGENT_AUDIT_LIST, audit_query(req))
        .await
    else {
        return panel;
    };
    if source != next {
        panel.failed_stage = Some("binding".into());
        panel.summary = None;
        panel.source_instance = None;
        return panel;
    }
    if let Ok(entries) = serde_json::from_value(audit) {
        panel.average_turns_per_session = panel
            .summary
            .as_ref()
            .filter(|summary| summary.total_sessions > 0)
            .map(|summary| summary.total_turns as f64 / summary.total_sessions as f64);
        panel.audit = entries;
        panel.failed_stage = None;
    }
    panel
}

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
        let result = match (req.method.as_str(), req.relative_path.as_str()) {
            ("GET", "/summary") if req.query.get("include_audit").is_some_and(|s| s == "true") => {
                json!(refresh(host, &req).await)
            }
            ("GET", "/summary") => {
                host.events_request(TOPIC_AGENT_TELEMETRY_SUMMARY, json!({}))
                    .await?
            }
            ("GET", "/audit") => {
                host.events_request(TOPIC_AGENT_AUDIT_LIST, audit_query(&req))
                    .await?
            }
            _ => return Ok(PluginHttpResponse::not_found()),
        };
        Ok(PluginHttpResponse {
            status: 200,
            headers: [("content-type".into(), "application/json".into())].into(),
            body: serde_json::to_vec(&result)
                .map_err(|e| PluginError::new("encoding", e.to_string()))?,
        })
    }
}
