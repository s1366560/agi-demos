//! Zero-privilege `agistack.agent-runtime` plugin:
//! Owns `Arc<HarnessRuntime>` (single-mode EventBus architecture),
//! bridges `HarnessEvent` to `HostEventBus` canonical 3-frame `wire.*` topics,
//! handles `agent.*` inter-plugin commands, subscribes to `llm.model.rebound` and
//! `sandbox.config.updated`, and exposes isolated routes under
//! `/api/v1/p/agistack.agent-runtime/*`.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use agistack_contracts::{ServerWireFrame, SessionEventDto, SessionSnapshotDto, StreamFrameDto};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_AUDIT_RECORD, TOPIC_AGENT_CMD_APPROVAL,
    TOPIC_AGENT_CMD_APPROVALS_LIST, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_CANCEL,
    TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_SNAPSHOT, TOPIC_AGENT_CMD_STEER,
    TOPIC_AGENT_SESSION_DELETED, TOPIC_AGENT_SESSION_DISTILL, TOPIC_AGENT_SESSION_EVENTS,
    TOPIC_AGENT_SUBAGENT_CANCEL, TOPIC_AGENT_SUBAGENT_LIST, TOPIC_AGENT_SUBAGENT_SPAWN,
    TOPIC_AGENT_SUBAGENT_WAIT, TOPIC_AGENT_TELEMETRY_SUMMARY, TOPIC_LLM_REBIND,
    TOPIC_PROMPT_ASSEMBLE, TOPIC_SANDBOX_CONFIG_UPDATED, TOPIC_WIRE_PROJECTION,
    TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_harness::{ApprovalDecision, HarnessEvent, HarnessRuntime, PermissionPreset};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    DeclaredPermission, EventHandleSpec, EventPublishSpec, EventSubscribeSpec,
    PluginDependencySpec, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind,
    PluginUiCommandSpec, PluginUiRenderer, PluginUiViewChrome, PluginUiViewSpec, PrincipalContext,
    RouteAuthMode, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::agent_runtime_auth::normalize_tenant_id;
use crate::plugins::model_handle::BoundModelHandle;

#[cfg(test)]
mod bot_tests;
pub(super) mod events;
pub(super) mod live_input;
mod operations;
mod plugin_event;

pub use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
pub(super) const RECENT_WIRE_SESSIONS_CAP: usize = 64;

pub(super) fn record_recent_wire_session(recent_sessions: &mut VecDeque<String>, session_id: &str) {
    if let Some(pos) = recent_sessions.iter().position(|s| s == session_id) {
        recent_sessions.remove(pos);
    }
    recent_sessions.push_back(session_id.to_string());
    while recent_sessions.len() > RECENT_WIRE_SESSIONS_CAP {
        recent_sessions.pop_front();
    }
}

pub(super) async fn collect_lagged_wire_projections(
    rt_bg: &HarnessRuntime,
    recent_sessions: &VecDeque<String>,
) -> Vec<(String, ServerWireFrame)> {
    let mut candidates: BTreeSet<String> = recent_sessions.iter().cloned().collect();
    for sid in rt_bg.active_session_ids().await {
        candidates.insert(sid);
    }
    let mut out = Vec::new();
    for sid in candidates {
        let Ok(Some(hdr_before)) = rt_bg.read_session_header(&sid).await else {
            continue;
        };
        if !hdr_before.visibility.is_public() {
            continue;
        }
        let tenant_before = normalize_tenant_id(&hdr_before.tenant_id);
        let Ok(snap) = rt_bg.snapshot(&sid).await else {
            continue;
        };
        let Ok(Some(hdr_after)) = rt_bg.read_session_header(&sid).await else {
            continue;
        };
        let tenant_after = normalize_tenant_id(&hdr_after.tenant_id);
        if !hdr_after.visibility.is_public() || tenant_after != tenant_before {
            tracing::warn!(
                session_id = %sid,
                "skipping lagged projection resync after session tenant changed mid-snapshot"
            );
            continue;
        }
        out.push((
            tenant_after,
            ServerWireFrame::Projection {
                session_id: sid,
                snapshot: SessionSnapshotDto::from(&snap),
            },
        ));
    }
    out
}

pub struct AgentRuntimePlugin {
    pub(super) harness: Arc<HarnessRuntime>,
    pub(super) operations: operations::Operations,
    initial_permission_preset: String,
}

impl AgentRuntimePlugin {
    pub fn new(harness: Arc<HarnessRuntime>, initial_permission_preset: String) -> Self {
        Self {
            operations: operations::Operations::new(harness.clone()),
            harness,
            initial_permission_preset,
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
        m.events.metadata_only_topics = vec![
            "agent.*".into(),
            "tools.*".into(),
            "wire.*".into(),
            "llm.*".into(),
            TOPIC_PROMPT_ASSEMBLE.into(),
        ];
        m.category = "runtime".into();
        m.provides = vec!["capability:agent-runtime".into()];
        m.dependencies = vec![
            PluginDependencySpec {
                target: "capability:llm".into(),
                version_range: None,
                optional: true,
            },
            PluginDependencySpec {
                target: "capability:workspace-tools".into(),
                version_range: None,
                optional: true,
            },
            PluginDependencySpec {
                target: "capability:dev-workspace".into(),
                version_range: None,
                optional: true,
            },
        ];
        m.permissions.required = vec![
            format!("event:publish:{TOPIC_WIRE_SESSION_EVENT}"),
            format!("event:publish:{TOPIC_WIRE_STREAM_FRAME}"),
            format!("event:publish:{TOPIC_WIRE_PROJECTION}"),
            format!("event:publish:{TOPIC_AGENT_SESSION_DELETED}"),
            "event:handle:agent.*".into(),
            format!("event:subscribe:{TOPIC_LLM_REBIND}"),
            format!("event:subscribe:{TOPIC_SANDBOX_CONFIG_UPDATED}"),
            format!("event:subscribe:{TOPIC_WORKSPACE_SWITCHED}"),
            "llm:use".into(),
            "route:register:/presets".into(),
            "route:register:/permissions".into(),
            "route:register:/sessions*".into(),
            "route:register:/operations/*".into(),
            agistack_runtime::journal::JOURNAL_CAPABILITY.into(),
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
                client_visible: false,
                mode: None,
                topic: TOPIC_WIRE_SESSION_EVENT.into(),
                description: "Canonical session_event wire frame".into(),
                payload_schema: None,
            },
            EventPublishSpec {
                client_visible: false,
                mode: None,
                topic: TOPIC_WIRE_STREAM_FRAME.into(),
                description: "Canonical stream_frame wire frame".into(),
                payload_schema: None,
            },
            EventPublishSpec {
                client_visible: false,
                mode: None,
                topic: TOPIC_WIRE_PROJECTION.into(),
                description: "Canonical projection wire frame".into(),
                payload_schema: None,
            },
            EventPublishSpec {
                client_visible: false,
                mode: None,
                topic: TOPIC_AGENT_SESSION_DELETED.into(),
                description: "Emitted when a session is permanently deleted".into(),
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
            EventSubscribeSpec {
                topic: TOPIC_WORKSPACE_SWITCHED.into(),
                description: "Update active host-default workspace root on HarnessRuntime".into(),
            },
        ];
        for topic in [
            agistack_agent_runtime_contracts::TOPIC_AGENT_CMD_PLUGIN_EVENT,
            events::TARGETS,
            events::OPEN_PRIVATE,
            events::STEER_PRIVATE,
            TOPIC_AGENT_CMD_AUTHORIZE,
            TOPIC_AGENT_CMD_SNAPSHOT,
            TOPIC_AGENT_CMD_SEND,
            TOPIC_AGENT_CMD_STEER,
            TOPIC_AGENT_CMD_CANCEL,
            TOPIC_AGENT_CMD_APPROVAL,
            TOPIC_AGENT_CMD_APPROVALS_LIST,
            TOPIC_AGENT_SUBAGENT_SPAWN,
            TOPIC_AGENT_SUBAGENT_LIST,
            TOPIC_AGENT_SUBAGENT_WAIT,
            TOPIC_AGENT_SUBAGENT_CANCEL,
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
            response_mode: Default::default(),
            method: method.into(),
            path: path.into(),
            auth: RouteAuthMode::Required,
            permission: perm,
            description: desc.into(),
            request_schema: None,
            response_schema: None,
        };
        m.routes = vec![
            route(
                "GET",
                "/operations/{id}",
                read_p.clone(),
                "Read an authenticated operation receipt",
            ),
            route(
                "POST",
                "/operations/{id}/review",
                write_p.clone(),
                "Review an unconfirmed tool outcome or stop tracking it",
            ),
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

        m.settings.category = Some("agent-loop".into());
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
            chrome: PluginUiViewChrome::Fullscreen,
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
        super::workspace_sync::declare(&mut m);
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
        // 1. Hydrate persisted permission preset and register live settings listener.
        {
            let initial_settings = host.settings_get();
            if let Some(raw) = initial_settings.get("preset").and_then(Value::as_str) {
                if let Some(parsed) = PermissionPreset::parse(raw) {
                    self.harness.set_permission_preset(parsed);
                }
            }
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
            let rt_bg = Arc::clone(&self.harness);
            let handle = tokio::spawn(async move {
                let mut recent_sessions: VecDeque<String> =
                    VecDeque::with_capacity(RECENT_WIRE_SESSIONS_CAP);
                loop {
                    match rx.recv().await {
                        Ok(ev) => {
                            let (sid_for_tenant, embedded_tenant, topic, frame) = match ev {
                                HarnessEvent::SessionEvent {
                                    session_id,
                                    tenant_id,
                                    event,
                                } => (
                                    session_id.clone(),
                                    tenant_id,
                                    TOPIC_WIRE_SESSION_EVENT,
                                    ServerWireFrame::SessionEvent {
                                        session_id,
                                        event: SessionEventDto::from(&event),
                                    },
                                ),
                                HarnessEvent::StreamFrame {
                                    session_id,
                                    tenant_id,
                                    frame,
                                } => (
                                    session_id.clone(),
                                    tenant_id,
                                    TOPIC_WIRE_STREAM_FRAME,
                                    ServerWireFrame::StreamFrame {
                                        session_id,
                                        frame: StreamFrameDto::from(&frame),
                                    },
                                ),
                                HarnessEvent::Projection {
                                    session_id,
                                    tenant_id,
                                    snapshot,
                                } => (
                                    session_id.clone(),
                                    tenant_id,
                                    TOPIC_WIRE_PROJECTION,
                                    ServerWireFrame::Projection {
                                        session_id,
                                        snapshot: SessionSnapshotDto::from(&snapshot),
                                    },
                                ),
                            };
                            let Ok(Some(header)) = rt_bg.read_session_header(&sid_for_tenant).await
                            else {
                                continue;
                            };
                            let tenant_id = normalize_tenant_id(&header.tenant_id);
                            if !header.visibility.is_public()
                                || embedded_tenant.as_deref().is_some_and(|t| {
                                    !t.trim().is_empty() && normalize_tenant_id(t) != tenant_id
                                })
                            {
                                continue;
                            }
                            record_recent_wire_session(&mut recent_sessions, &sid_for_tenant);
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
                                "agent_runtime wire bridge lagged behind HarnessEvent broadcast; resyncing active and recent session projections"
                            );
                            for (tenant_id, frame) in
                                collect_lagged_wire_projections(&rt_bg, &recent_sessions).await
                            {
                                let mut pub_principal = PrincipalContext::system();
                                pub_principal.tenant_id = tenant_id;
                                if let Ok(payload) = serde_json::to_value(&frame) {
                                    let _ = host_bg
                                        .events_publish(
                                            &pub_principal,
                                            TOPIC_WIRE_PROJECTION,
                                            payload,
                                        )
                                        .await;
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            host.on_dispose_sync(move || handle.abort());
        }

        // 3. Bind active zero-copy model from Host kernel (`llm:use`) and subscribe to updates.
        if let Some((meta, bound)) = host.model_current::<BoundModelHandle>()? {
            self.harness.rebind_model_with_context_limit(
                meta.provider,
                meta.model,
                Arc::clone(&bound.0),
                meta.llm_intelligence,
                meta.context_limit.map(|n| n as u64),
            );
        }
        {
            let harness = Arc::clone(&self.harness);
            let host_c = host.clone();
            host.events_subscribe(
                TOPIC_LLM_REBIND,
                "*",
                Arc::new(move |env| {
                    let h = Arc::clone(&harness);
                    let host_inner = host_c.clone();
                    Box::pin(async move {
                        if !env.caller_superadmin {
                            return;
                        }
                        if let Ok(Some((meta, bound))) =
                            host_inner.model_current::<BoundModelHandle>()
                        {
                            let context_limit = env
                                .payload
                                .get("context_limit")
                                .and_then(Value::as_u64)
                                .filter(|&n| n > 0)
                                .or_else(|| meta.context_limit.map(|n| n as u64));
                            h.rebind_model_with_context_limit(
                                meta.provider,
                                meta.model,
                                Arc::clone(&bound.0),
                                meta.llm_intelligence,
                                context_limit,
                            );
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
                        if !env.caller_superadmin {
                            return;
                        }
                        if let Some(ms) = env.payload.get("timeout_ms").and_then(Value::as_u64) {
                            h.set_tool_timeout_ms(ms);
                        }
                    })
                }),
            )?;
        }
        let harness = Arc::clone(&self.harness);
        super::workspace_sync::bind(host, move |roots, _| {
            if let Some((primary, extra)) = roots.split_first() {
                harness.switch_workspace_roots(primary, extra);
            } else {
                harness.clear_workspace_roots();
            }
        })
        .await?;

        // 4. Register EventBus Request/Reply handlers (`agent.*`).
        self.register_event_handlers(host)?;

        // 5. Register isolated HTTP routes under `/api/v1/p/agistack.agent-runtime/*`.
        self.register_http_routes(host)?;

        Ok(())
    }
}

pub struct AgentRuntimeFactory {
    harness: Arc<HarnessRuntime>,
    initial_permission_preset: String,
}

impl AgentRuntimeFactory {
    pub fn new(harness: Arc<HarnessRuntime>, initial_permission_preset: String) -> Self {
        Self {
            harness,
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
            self.initial_permission_preset.clone(),
        ))
    }
}
