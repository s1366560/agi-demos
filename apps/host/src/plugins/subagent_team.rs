//! Zero-privilege `agistack.subagent-team` plugin:
//! Hierarchical subagent spawning and collaborative team task board orchestration.

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_core::agent::session::{SessionEventPayload, SubagentCatalogEntry};
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_SUBAGENT_CANCEL, TOPIC_AGENT_SUBAGENT_LIST,
    TOPIC_AGENT_SUBAGENT_SPAWN, TOPIC_AGENT_SUBAGENT_WAIT, TOPIC_TOOLS_CATALOG,
};
use agistack_harness::{
    CANCEL_SUBAGENT_TOOL, LIST_SUBAGENTS_TOOL, SPAWN_SUBAGENT_TOOL, TEAM_TASK_CREATE_TOOL,
    TEAM_TASK_LIST_TOOL, TEAM_TASK_UPDATE_TOOL, WAIT_SUBAGENT_TOOL,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, EventHandleSpec, EventInterceptSpec, PluginDependencySpec, PluginHttpResponse,
    PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginUiCommandSpec, PluginUiRenderer,
    PluginUiViewChrome, PluginUiViewSpec, PrincipalContext, RouteAuthMode, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::agent_runtime_auth::normalize_tenant_id;

pub const TEAM_PLUGIN_ID: &str = "agistack.subagent-team";

pub struct SubagentTeamPlugin;

impl SubagentTeamPlugin {
    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            TEAM_PLUGIN_ID,
            "Subagent & Team Task Board",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Hierarchical subagent spawning and collaborative team task board orchestration."
                .into();
        m.category = "collaboration".into();
        m.provides = vec![
            "capability:subagent-team".into(),
            format!("tool:{SPAWN_SUBAGENT_TOOL}"),
            format!("tool:{WAIT_SUBAGENT_TOOL}"),
            format!("tool:{LIST_SUBAGENTS_TOOL}"),
            format!("tool:{CANCEL_SUBAGENT_TOOL}"),
            format!("tool:{TEAM_TASK_CREATE_TOOL}"),
            format!("tool:{TEAM_TASK_LIST_TOOL}"),
            format!("tool:{TEAM_TASK_UPDATE_TOOL}"),
        ];
        m.dependencies = vec![PluginDependencySpec {
            target: "capability:agent-runtime".into(),
            version_range: None,
            optional: false,
        }];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:handle:{}", tool_invoke_topic(SPAWN_SUBAGENT_TOOL)),
            format!("event:handle:{}", tool_invoke_topic(WAIT_SUBAGENT_TOOL)),
            format!("event:handle:{}", tool_invoke_topic(LIST_SUBAGENTS_TOOL)),
            format!("event:handle:{}", tool_invoke_topic(CANCEL_SUBAGENT_TOOL)),
            format!("event:request:{TOPIC_AGENT_SUBAGENT_SPAWN}"),
            format!("event:request:{TOPIC_AGENT_SUBAGENT_LIST}"),
            format!("event:request:{TOPIC_AGENT_SUBAGENT_WAIT}"),
            format!("event:request:{TOPIC_AGENT_SUBAGENT_CANCEL}"),
            "route:register:/status".into(),
            "ui:view".into(),
        ];
        m.events.intercepts = vec![EventInterceptSpec {
            short_circuit: false,
            topic: TOPIC_TOOLS_CATALOG.into(),
            priority: 30,
            description: "Advertise subagent coordination tools".into(),
        }];
        m.events.handles = vec![
            EventHandleSpec {
                topic: tool_invoke_topic(SPAWN_SUBAGENT_TOOL),
                description: "Spawn or fork a child subagent via Host Event Bus".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: tool_invoke_topic(WAIT_SUBAGENT_TOOL),
                description: "Wait for a background child subagent to settle".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: tool_invoke_topic(LIST_SUBAGENTS_TOOL),
                description: "List subagents in this session tree".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: tool_invoke_topic(CANCEL_SUBAGENT_TOOL),
                description: "Cancel an active subagent and its descendants".into(),
                input_schema: None,
                output_schema: None,
            },
        ];
        m.routes = vec![PluginRouteSpec {
            response_mode: Default::default(),
            method: "GET".into(),
            path: "/status".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Inspect subagent & team plugin status".into(),
            request_schema: None,
            response_schema: None,
        }];
        m.ui.views.push(PluginUiViewSpec {
            id: "team".into(),
            title: "Team".into(),
            description: "Subagent hierarchy and collaborative team task board".into(),
            icon: "git-branch".into(),
            nav_group: "workspace".into(),
            order: 40,
            chrome: PluginUiViewChrome::Standard,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-team".into(),
            title: "Open Team & Subagents".into(),
            keywords: vec!["team".into(), "subagent".into(), "tasks".into()],
            view_id: Some(format!("{TEAM_PLUGIN_ID}:team")),
            event_topic: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for SubagentTeamPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            30,
            Arc::new(|mut env, next| {
                Box::pin(async move {
                    let mut arr = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let can_spawn = env
                        .payload
                        .get("can_spawn")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    if can_spawn {
                        arr.push(json!({
                            "plugin_id": TEAM_PLUGIN_ID,
                            "name": SPAWN_SUBAGENT_TOOL,
                            "description": "Spawn or zero-copy fork an isolated child subagent (supports wait=false and external_backend).",
                            "input_schema": {
                                "type": "object",
                                "required": ["prompt"],
                                "properties": {
                                    "prompt": { "type": "string" },
                                    "preset_id": { "type": "string" },
                                    "role": { "type": "string" },
                                    "mode": { "type": "string", "enum": ["fork", "spawn", "external"] },
                                    "external_backend": { "type": "string" },
                                    "wait": { "type": "boolean" },
                                    "allowed_tools": { "type": "array", "items": { "type": "string" } },
                                    "max_steps": { "type": "integer", "minimum": 1 },
                                    "writable_scopes": { "type": "array", "items": { "type": "string" } }
                                }
                            },
                            "read_only": false,
                            "mutating": true,
                            "elevated": false,
                        }));
                    }
                    arr.push(json!({
                        "plugin_id": TEAM_PLUGIN_ID,
                        "name": WAIT_SUBAGENT_TOOL,
                        "description": "Wait for a background subagent to settle and return its summary.",
                        "input_schema": {
                            "type": "object",
                            "required": ["target"],
                            "properties": { "target": { "type": "string" } }
                        },
                        "read_only": true,
                        "mutating": false,
                        "elevated": false,
                    }));
                    arr.push(json!({
                        "plugin_id": TEAM_PLUGIN_ID,
                        "name": LIST_SUBAGENTS_TOOL,
                        "description": "List subagents in this session tree.",
                        "input_schema": { "type": "object", "properties": {} },
                        "read_only": true,
                        "mutating": false,
                        "elevated": false,
                    }));
                    arr.push(json!({
                        "plugin_id": TEAM_PLUGIN_ID,
                        "name": CANCEL_SUBAGENT_TOOL,
                        "description": "Cancel an active subagent and all of its descendants.",
                        "input_schema": {
                            "type": "object",
                            "required": ["target"],
                            "properties": { "target": { "type": "string" } }
                        },
                        "read_only": false,
                        "mutating": false,
                        "elevated": false,
                    }));
                    env.payload["tools"] = Value::Array(arr);
                    next(env).await
                })
            }),
        )?;

        let build_principal = |env: &agistack_runtime::EventEnvelope| {
            if env.caller_superadmin {
                let mut p = PrincipalContext::system();
                p.tenant_id = normalize_tenant_id(&env.tenant_id);
                p
            } else {
                PrincipalContext {
                    tenant_id: normalize_tenant_id(&env.tenant_id),
                    user_id: env.user_id.clone(),
                    email: String::new(),
                    role: "member".to_string(),
                    permissions: BTreeSet::from([
                        "agistack.agent-runtime:read".to_string(),
                        "agistack.agent-runtime:write".to_string(),
                    ]),
                    auth_method: "event_bus".to_string(),
                }
            }
        };

        {
            let host_c = host.clone();
            host.events_handle(
                tool_invoke_topic(SPAWN_SUBAGENT_TOOL),
                Arc::new(move |env| {
                    let h = host_c.clone();
                    let caller_principal = build_principal(&env);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let mut req_payload = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let role_label = req_payload
                            .get("role")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("subagent")
                            .to_string();
                        if let Some(obj) = req_payload.as_object_mut() {
                            obj.insert("parent_session_id".into(), json!(sid));
                        }
                        let res = h
                            .events_request(
                                &caller_principal,
                                TOPIC_AGENT_SUBAGENT_SPAWN,
                                req_payload,
                            )
                            .await?;
                        Ok(build_spawn_tool_reply(sid, &role_label, &res))
                    })
                }),
            )?;
        }
        for (tool_name, topic) in [
            (WAIT_SUBAGENT_TOOL, TOPIC_AGENT_SUBAGENT_WAIT),
            (LIST_SUBAGENTS_TOOL, TOPIC_AGENT_SUBAGENT_LIST),
            (CANCEL_SUBAGENT_TOOL, TOPIC_AGENT_SUBAGENT_CANCEL),
        ] {
            let host_c = host.clone();
            host.events_handle(
                tool_invoke_topic(tool_name),
                Arc::new(move |env| {
                    let h = host_c.clone();
                    let caller_principal = build_principal(&env);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let mut req_payload = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        if let Some(obj) = req_payload.as_object_mut() {
                            obj.insert("session_id".into(), json!(sid));
                        }
                        let res = h
                            .events_request(&caller_principal, topic, req_payload)
                            .await?;
                        Ok(json!({ "output": serde_json::to_string_pretty(&res).unwrap_or_default() }))
                    })
                }),
            )?;
        }

        host.routes_register(
            "GET",
            "/status",
            route_handler(|_| async {
                PluginHttpResponse::ok_json(&json!({ "plugin_id": TEAM_PLUGIN_ID, "active": true }))
            }),
        )?;
        Ok(())
    }
}

pub struct SubagentTeamFactory;

impl PluginFactory for SubagentTeamFactory {
    fn manifest(&self) -> PluginManifestV2 {
        SubagentTeamPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(SubagentTeamPlugin)
    }
}

fn build_spawn_tool_reply(sid: &str, role_label: &str, res: &Value) -> Value {
    let mut reply = json!({
        "output": serde_json::to_string_pretty(res).unwrap_or_default()
    });
    let Some(child_id) = res
        .get("child_session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return reply;
    };
    let path = res.get("path").and_then(Value::as_str).unwrap_or("");
    let preset_id = res
        .get("preset_id")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let ev = SessionEventPayload::SubagentCatalogAdded {
        entry: SubagentCatalogEntry {
            child_session_id: child_id.to_string(),
            parent_session_id: sid.to_string(),
            name: if path.is_empty() {
                role_label.to_string()
            } else {
                path.to_string()
            },
            mode: preset_id.to_string(),
            label: format!("{role_label} ({preset_id})"),
        },
    };
    if let Ok(ev_val) = serde_json::to_value(&ev) {
        reply["session_events"] = Value::Array(vec![ev_val]);
    }
    reply
}
