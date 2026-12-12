//! Zero-privilege `agistack.observability` plugin:
//! Exposes tenant-scoped token/cache telemetry (`/summary`) and Agent-First
//! audit trail (`/audit`) over `HostEventBus`.

use std::sync::Arc;

use agistack_harness::event_contracts::{TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_TELEMETRY_SUMMARY};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, PluginDependencySpec, PluginHttpResponse, PluginManifestV2, PluginRouteSpec,
    PluginRuntimeKind, PluginUiCommandSpec, PluginUiRenderer, PluginUiViewChrome, PluginUiViewSpec,
    RouteAuthMode, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::json;

pub const OBSERVABILITY_PLUGIN_ID: &str = "agistack.observability";

pub struct ObservabilityPlugin;

impl ObservabilityPlugin {
    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            OBSERVABILITY_PLUGIN_ID,
            "Observability & Audit",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Aggregated token/cache telemetry and Agent-First supervisor/routing audit trail."
                .into();
        m.category = "observability".into();
        m.provides = vec!["capability:observability".into()];
        m.dependencies = vec![PluginDependencySpec {
            target: "capability:agent-runtime".into(),
            version_range: None,
            optional: false,
        }];
        m.permissions.required = vec![
            format!("event:request:{TOPIC_AGENT_TELEMETRY_SUMMARY}"),
            format!("event:request:{TOPIC_AGENT_AUDIT_LIST}"),
            "route:register:/summary".into(),
            "route:register:/audit".into(),
            "ui:view".into(),
        ];
        m.routes = vec![
            PluginRouteSpec {
                method: "GET".into(),
                path: "/summary".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "Fetch aggregated token and cache telemetry".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "GET".into(),
                path: "/audit".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "Fetch recent Agent-First decision audit entries".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m.ui.views.push(PluginUiViewSpec {
            id: "observability".into(),
            title: "Observability".into(),
            description: "Token usage, prompt-cache hit rates, and supervisor decision audit"
                .into(),
            icon: "activity".into(),
            nav_group: "workspace".into(),
            order: 70,
            chrome: PluginUiViewChrome::Standard,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-observability".into(),
            title: "Open Observability & Audit".into(),
            keywords: vec![
                "telemetry".into(),
                "tokens".into(),
                "audit".into(),
                "cost".into(),
            ],
            view_id: Some(format!("{OBSERVABILITY_PLUGIN_ID}:observability")),
            event_topic: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for ObservabilityPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let h = host.clone();
            host.routes_register(
                "GET",
                "/summary",
                route_handler(move |req| {
                    let host_c = h.clone();
                    async move {
                        match host_c
                            .events_request(
                                &req.principal,
                                TOPIC_AGENT_TELEMETRY_SUMMARY,
                                json!({}),
                            )
                            .await
                        {
                            Ok(val) => PluginHttpResponse::ok_json(&val),
                            Err(e) => PluginHttpResponse::error(503, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = host.clone();
            host.routes_register(
                "GET",
                "/audit",
                route_handler(move |req| {
                    let host_c = h.clone();
                    async move {
                        let limit = req
                            .query_param("limit")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(100);
                        let kind = req.query_param("kind");
                        match host_c
                            .events_request(
                                &req.principal,
                                TOPIC_AGENT_AUDIT_LIST,
                                json!({ "limit": limit, "kind": kind }),
                            )
                            .await
                        {
                            Ok(val) => PluginHttpResponse::ok_json(&val),
                            Err(e) => PluginHttpResponse::error(503, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub struct ObservabilityFactory;

impl PluginFactory for ObservabilityFactory {
    fn manifest(&self) -> PluginManifestV2 {
        ObservabilityPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(ObservabilityPlugin)
    }
}
