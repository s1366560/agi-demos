//! Zero-privilege `agistack.agent-runtime` plugin:
//! Owns `Arc<HarnessRuntime>` (running in pure `event_bus_only_tools = true` mode),
//! bridges `HarnessEvent` to `HostEventBus` canonical 3-frame `wire.*` topics,
//! handles `agent.*` inter-plugin commands, subscribes to `llm.model.rebound` and
//! `sandbox.config.updated`, and exposes isolated routes under
//! `/api/v1/p/agistack.agent-runtime/*`.

use std::sync::Arc;

use agistack_api::contracts::{
    format_turn_end_reason, ServerWireFrame, SessionEventDto, SessionSnapshotDto, StreamFrameDto,
};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_AUDIT_RECORD, TOPIC_AGENT_CMD_APPROVAL,
    TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_SNAPSHOT, TOPIC_AGENT_CMD_STEER,
    TOPIC_AGENT_SESSION_DISTILL, TOPIC_AGENT_SESSION_EVENTS, TOPIC_AGENT_SUBAGENT_SPAWN,
    TOPIC_AGENT_TELEMETRY_SUMMARY, TOPIC_LLM_REBIND, TOPIC_SANDBOX_CONFIG_UPDATED,
    TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};
use agistack_harness::{
    ApprovalDecision, AuditRecordInput, HarnessEvent, HarnessRuntime, PermissionPreset,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    DeclaredPermission, EventHandleSpec, EventPublishSpec, EventSubscribeSpec, PluginManifestV2,
    PluginRouteSpec, PluginRuntimeKind, PluginUiCommandSpec, PluginUiRenderer, PluginUiViewSpec,
    PrincipalContext, RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::plugins::llm_and_tools::SharedModelSlot;

pub const AGENT_RUNTIME_PLUGIN_ID: &str = "agistack.agent-runtime";

pub struct AgentRuntimePlugin {
    pub(super) harness: Arc<HarnessRuntime>,
    model_slot: SharedModelSlot,
    initial_permission_preset: String,
    pub(super) session_tenants: Arc<std::sync::RwLock<std::collections::BTreeMap<String, String>>>,
}

impl AgentRuntimePlugin {
    pub fn new(
        harness: Arc<HarnessRuntime>,
        model_slot: SharedModelSlot,
        initial_permission_preset: String,
    ) -> Self {
        Self {
            harness,
            model_slot,
            initial_permission_preset,
            session_tenants: Arc::new(std::sync::RwLock::new(std::collections::BTreeMap::new())),
        }
    }

    pub fn build_manifest(initial_preset: &str) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            AGENT_RUNTIME_PLUGIN_ID,
            "Agent Loop & Sessions",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Event-sourced SessionLog, AgentLoopDriver, CompactionSeam, HITL approvals, and attachments."
                .into();
        m.category = "runtime".into();
        m.provides = vec!["capability:agent-runtime".into()];
        m.permissions.required = vec![
            format!("event:publish:{TOPIC_WIRE_SESSION_EVENT}"),
            format!("event:publish:{TOPIC_WIRE_STREAM_FRAME}"),
            format!("event:publish:{TOPIC_WIRE_PROJECTION}"),
            "event:handle:agent.*".into(),
            format!("event:subscribe:{TOPIC_LLM_REBIND}"),
            format!("event:subscribe:{TOPIC_SANDBOX_CONFIG_UPDATED}"),
            "route:register:/presets".into(),
            "route:register:/permissions".into(),
            "route:register:/sessions*".into(),
            "route:register:/attachments/*".into(),
            "ui:view".into(),
        ];
        m.permissions.declares = vec![
            DeclaredPermission {
                id: format!("{AGENT_RUNTIME_PLUGIN_ID}:read"),
                description: "Read sessions, transcripts, presets, and attachments".into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            DeclaredPermission {
                id: format!("{AGENT_RUNTIME_PLUGIN_ID}:write"),
                description: "Create sessions, send prompts, fork, steer, and resolve approvals"
                    .into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            },
        ];
        m.events.publishes = vec![
            EventPublishSpec {
                topic: TOPIC_WIRE_SESSION_EVENT.into(),
                description: "Canonical session_event wire frame".into(),
                payload_schema: None,
            },
            EventPublishSpec {
                topic: TOPIC_WIRE_STREAM_FRAME.into(),
                description: "Canonical stream_frame wire frame".into(),
                payload_schema: None,
            },
            EventPublishSpec {
                topic: TOPIC_WIRE_PROJECTION.into(),
                description: "Canonical projection wire frame".into(),
                payload_schema: None,
            },
        ];
        m.events.subscribes = vec![
            EventSubscribeSpec {
                topic: TOPIC_LLM_REBIND.into(),
                description: "Hot-rebind active LLM provider/model on HarnessRuntime".into(),
            },
            EventSubscribeSpec {
                topic: TOPIC_SANDBOX_CONFIG_UPDATED.into(),
                description: "Update live tool timeout budget".into(),
            },
        ];
        for topic in [
            TOPIC_AGENT_CMD_SNAPSHOT,
            TOPIC_AGENT_CMD_SEND,
            TOPIC_AGENT_CMD_STEER,
            TOPIC_AGENT_CMD_CANCEL,
            TOPIC_AGENT_CMD_APPROVAL,
            TOPIC_AGENT_SUBAGENT_SPAWN,
            TOPIC_AGENT_AUDIT_RECORD,
            TOPIC_AGENT_AUDIT_LIST,
            TOPIC_AGENT_TELEMETRY_SUMMARY,
            TOPIC_AGENT_SESSION_EVENTS,
            TOPIC_AGENT_SESSION_DISTILL,
        ] {
            m.events.handles.push(EventHandleSpec {
                topic: topic.into(),
                description: format!("Agent runtime handler for {topic}"),
                input_schema: None,
                output_schema: None,
            });
        }

        let read_p = Some(format!("{AGENT_RUNTIME_PLUGIN_ID}:read"));
        let write_p = Some(format!("{AGENT_RUNTIME_PLUGIN_ID}:write"));
        let route = |method: &str, path: &str, perm: Option<String>, desc: &str| PluginRouteSpec {
            method: method.into(),
            path: path.into(),
            auth: RouteAuthMode::Required,
            permission: perm,
            description: desc.into(),
            request_schema: None,
            response_schema: None,
        };
        m.routes = vec![
            route("GET", "/presets", read_p.clone(), "List agent presets"),
            route(
                "GET",
                "/permissions",
                read_p.clone(),
                "Get permission preset",
            ),
            route(
                "PUT",
                "/permissions",
                write_p.clone(),
                "Update permission preset",
            ),
            route("GET", "/sessions", read_p.clone(), "List sessions"),
            route("POST", "/sessions", write_p.clone(), "Create a session"),
            route(
                "GET",
                "/sessions/search",
                read_p.clone(),
                "Full-text search sessions",
            ),
            route(
                "GET",
                "/sessions/{id}",
                read_p.clone(),
                "Get session snapshot",
            ),
            route(
                "DELETE",
                "/sessions/{id}",
                write_p.clone(),
                "Delete a session",
            ),
            route(
                "PUT",
                "/sessions/{id}/title",
                write_p.clone(),
                "Rename a session",
            ),
            route(
                "PUT",
                "/sessions/{id}/meta",
                write_p.clone(),
                "Update session workspace, pin, archive, or title metadata",
            ),
            route(
                "GET",
                "/sessions/{id}/events",
                read_p.clone(),
                "List session events",
            ),
            route(
                "GET",
                "/sessions/{id}/lineage",
                read_p.clone(),
                "Get session fork lineage",
            ),
            route(
                "GET",
                "/sessions/{id}/export",
                read_p.clone(),
                "Export session as md or jsonl",
            ),
            route(
                "POST",
                "/sessions/{id}/messages",
                write_p.clone(),
                "Send message and run turn",
            ),
            route(
                "POST",
                "/sessions/{id}/steer",
                write_p.clone(),
                "Enqueue mid-turn steer",
            ),
            route(
                "POST",
                "/sessions/{id}/cancel",
                write_p.clone(),
                "Cancel active turn",
            ),
            route(
                "POST",
                "/sessions/{id}/fork",
                write_p.clone(),
                "Fork session",
            ),
            route(
                "GET",
                "/sessions/{id}/approvals",
                read_p.clone(),
                "List pending approvals",
            ),
            route(
                "POST",
                "/sessions/{id}/approvals/{call_id}",
                write_p.clone(),
                "Resolve pending approval",
            ),
            route(
                "GET",
                "/sessions/{id}/attachments",
                read_p.clone(),
                "List session attachments",
            ),
            route(
                "POST",
                "/sessions/{id}/attachments",
                write_p,
                "Upload local attachment",
            ),
            route(
                "GET",
                "/attachments/{id}",
                read_p,
                "Download local attachment bytes",
            ),
        ];

        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "preset": {
                    "type": "string",
                    "enum": ["read_only", "workspace_write", "full_access"],
                    "title": "Tool Permission Preset"
                }
            }
        }));
        m.settings.defaults = json!({ "preset": initial_preset });
        m.settings.ui_schema = json!({
            "preset": {
                "label": "Tool Permission Preset",
                "help": "Controls live approval gating for mutating and elevated tools."
            }
        });

        m.ui.views.push(PluginUiViewSpec {
            id: "chat".into(),
            title: "Agent Chat".into(),
            description: "Streaming agent sessions, tool cards, plan approvals, and attachments"
                .into(),
            icon: "message-square".into(),
            nav_group: "workspace".into(),
            order: 10,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-chat".into(),
            title: "Open Agent Chat".into(),
            keywords: vec!["chat".into(), "agent".into(), "sessions".into()],
            view_id: Some(format!("{AGENT_RUNTIME_PLUGIN_ID}:chat")),
            event_topic: None,
        });
        m
    }
}

pub(super) fn parse_approval_decision(
    decision: &str,
    text: Option<&str>,
) -> Option<ApprovalDecision> {
    match decision.trim().to_ascii_lowercase().as_str() {
        "approve_once" => Some(ApprovalDecision::ApproveOnce),
        "approve_session" => Some(ApprovalDecision::ApproveSession),
        "deny" => Some(ApprovalDecision::Deny {
            reason: text.unwrap_or("denied by user").to_string(),
        }),
        "answer" => Some(ApprovalDecision::Answer {
            text: text.unwrap_or("").to_string(),
        }),
        _ => None,
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for AgentRuntimePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest(&self.initial_permission_preset)
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // 1. Live settings listener for permission preset.
        {
            let h = Arc::clone(&self.harness);
            host.on_settings_change(move |val| {
                if let Some(raw) = val.get("preset").and_then(Value::as_str) {
                    if let Some(parsed) = PermissionPreset::parse(raw) {
                        h.set_permission_preset(parsed);
                    }
                }
            });
        }

        // 2. Bridge HarnessEvent broadcast -> HostEventBus canonical 3-frame `wire.*` topics.
        {
            let mut rx = self.harness.subscribe();
            let host_bg = host.clone();
            let tenants_bg = Arc::clone(&self.session_tenants);
            let handle = tokio::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(ev) => {
                            let (sid_for_tenant, topic, frame) = match ev {
                                HarnessEvent::SessionEvent { session_id, event } => (
                                    session_id.clone(),
                                    TOPIC_WIRE_SESSION_EVENT,
                                    ServerWireFrame::SessionEvent {
                                        session_id,
                                        event: SessionEventDto::from(&event),
                                    },
                                ),
                                HarnessEvent::StreamFrame { session_id, frame } => (
                                    session_id.clone(),
                                    TOPIC_WIRE_STREAM_FRAME,
                                    ServerWireFrame::StreamFrame {
                                        session_id,
                                        frame: StreamFrameDto::from(&frame),
                                    },
                                ),
                                HarnessEvent::Projection {
                                    session_id,
                                    snapshot,
                                } => (
                                    session_id.clone(),
                                    TOPIC_WIRE_PROJECTION,
                                    ServerWireFrame::Projection {
                                        session_id,
                                        snapshot: SessionSnapshotDto::from(&snapshot),
                                    },
                                ),
                            };
                            let tenant_id = tenants_bg
                                .read()
                                .ok()
                                .and_then(|g| g.get(&sid_for_tenant).cloned())
                                .unwrap_or_else(|| "default".to_string());
                            let mut pub_principal = PrincipalContext::system();
                            pub_principal.tenant_id = tenant_id;
                            if let Ok(payload) = serde_json::to_value(&frame) {
                                let _ =
                                    host_bg.events_publish(&pub_principal, topic, payload).await;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                skipped = skipped,
                                "agent_runtime wire bridge lagged behind HarnessEvent broadcast"
                            );
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            host.on_dispose_sync(move || handle.abort());
        }

        // 3. Subscribe to `llm.model.rebound` and `sandbox.config.updated`.
        {
            let harness = Arc::clone(&self.harness);
            let slot = self.model_slot.clone();
            host.events_subscribe(
                TOPIC_LLM_REBIND,
                "*",
                Arc::new(move |_| {
                    let h = Arc::clone(&harness);
                    let s = slot.clone();
                    Box::pin(async move {
                        let current = s.inner.read().ok().map(|g| g.clone());
                        if let Some((provider, model, port, intel)) = current {
                            h.rebind_model(provider, model, port, intel);
                        }
                    })
                }),
            )?;
        }
        {
            let harness = Arc::clone(&self.harness);
            host.events_subscribe(
                TOPIC_SANDBOX_CONFIG_UPDATED,
                "*",
                Arc::new(move |env| {
                    let h = Arc::clone(&harness);
                    Box::pin(async move {
                        if let Some(ms) = env.payload.get("timeout_ms").and_then(Value::as_u64) {
                            h.set_tool_timeout_ms(ms);
                        }
                    })
                }),
            )?;
        }

        // 4. Register EventBus Request/Reply handlers (`agent.*`).
        self.register_event_handlers(host)?;

        // 5. Register isolated HTTP routes under `/api/v1/p/agistack.agent-runtime/*`.
        self.register_http_routes(host)?;

        Ok(())
    }
}

impl AgentRuntimePlugin {
    fn register_event_handlers(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_CMD_SNAPSHOT,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let snap = rt
                            .snapshot(sid)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let frame = ServerWireFrame::Projection {
                            session_id: sid.to_string(),
                            snapshot: SessionSnapshotDto::from(&snap),
                        };
                        serde_json::to_value(&frame).map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.events_handle(
                TOPIC_AGENT_CMD_SEND,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    let tmap = Arc::clone(&tenants);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        if !env.tenant_id.is_empty() {
                            if let Ok(mut g) = tmap.write() {
                                g.insert(sid.to_string(), env.tenant_id.clone());
                            }
                        }
                        let msg = env
                            .payload
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let preset = env.payload.get("preset_id").and_then(Value::as_str);
                        let attachments: Vec<String> = env
                            .payload
                            .get("attachment_ids")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let res = rt
                            .send_message_with_attachments(sid, msg, preset, &attachments)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({
                            "session_id": sid,
                            "turn": res.turn,
                            "steps_executed": res.steps_executed,
                            "reason": format_turn_end_reason(res.reason),
                            "final_text": res.final_text,
                        }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.events_handle(
                TOPIC_AGENT_CMD_STEER,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    let tmap = Arc::clone(&tenants);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        if !env.tenant_id.is_empty() {
                            if let Ok(mut g) = tmap.write() {
                                g.insert(sid.to_string(), env.tenant_id.clone());
                            }
                        }
                        let msg = env
                            .payload
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        rt.steer_message(sid, msg)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "ok": true }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_CMD_CANCEL,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let cancelled = rt.cancel_session(sid).await;
                        Ok(json!({ "cancelled": cancelled }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_CMD_APPROVAL,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let call_id = env
                            .payload
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let decision_raw = env
                            .payload
                            .get("decision")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let text = env.payload.get("text").and_then(Value::as_str);
                        let decision =
                            parse_approval_decision(decision_raw, text).ok_or_else(|| {
                                RuntimeError::Other("invalid approval decision".into())
                            })?;
                        let res = rt
                            .resolve_approval(sid, call_id, decision)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({
                            "session_id": sid,
                            "turn": res.turn,
                            "reason": format_turn_end_reason(res.reason),
                            "final_text": res.final_text,
                        }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_SUBAGENT_SPAWN,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let parent = env
                            .payload
                            .get("parent_session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let prompt = env
                            .payload
                            .get("prompt")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let preset = env.payload.get("preset_id").and_then(Value::as_str);
                        let outcome = rt
                            .spawn_subagent_turn(parent, prompt, preset, 1)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        serde_json::to_value(&outcome)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_AUDIT_RECORD,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let entry = rt.audit().record(AuditRecordInput {
                            kind: env
                                .payload
                                .get("kind")
                                .and_then(Value::as_str)
                                .unwrap_or("plugin")
                                .to_string(),
                            session_id: env
                                .payload
                                .get("session_id")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            agent_id: env
                                .payload
                                .get("agent_id")
                                .and_then(Value::as_str)
                                .unwrap_or(&env.source_plugin)
                                .to_string(),
                            tool_name: env
                                .payload
                                .get("tool_name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            verdict: env
                                .payload
                                .get("verdict")
                                .and_then(Value::as_str)
                                .unwrap_or("ok")
                                .to_string(),
                            rationale: env
                                .payload
                                .get("rationale")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            latency_ms: env
                                .payload
                                .get("latency_ms")
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                            payload: env
                                .payload
                                .get("payload")
                                .cloned()
                                .unwrap_or_else(|| json!({})),
                        });
                        serde_json::to_value(&entry).map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_AUDIT_LIST,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let limit = env
                            .payload
                            .get("limit")
                            .and_then(Value::as_u64)
                            .unwrap_or(100) as usize;
                        let kind = env.payload.get("kind").and_then(Value::as_str);
                        let list = rt.audit().list(kind, None, limit);
                        serde_json::to_value(&list).map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_TELEMETRY_SUMMARY,
                Arc::new(move |_| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let summary = rt
                            .telemetry_summary()
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        serde_json::to_value(&summary)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_SESSION_EVENTS,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let log = rt
                            .load_session(sid)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "session_id": sid, "events": log.events() }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.events_handle(
                TOPIC_AGENT_SESSION_DISTILL,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let outcome = rt
                            .distill_session_memory(sid)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        serde_json::to_value(&outcome)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        Ok(())
    }
}

pub struct AgentRuntimeFactory {
    harness: Arc<HarnessRuntime>,
    model_slot: SharedModelSlot,
    initial_permission_preset: String,
}

impl AgentRuntimeFactory {
    pub fn new(
        harness: Arc<HarnessRuntime>,
        model_slot: SharedModelSlot,
        initial_permission_preset: String,
    ) -> Self {
        Self {
            harness,
            model_slot,
            initial_permission_preset,
        }
    }
}

impl PluginFactory for AgentRuntimeFactory {
    fn manifest(&self) -> PluginManifestV2 {
        AgentRuntimePlugin::build_manifest(&self.initial_permission_preset)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(AgentRuntimePlugin::new(
            Arc::clone(&self.harness),
            self.model_slot.clone(),
            self.initial_permission_preset.clone(),
        ))
    }
}
