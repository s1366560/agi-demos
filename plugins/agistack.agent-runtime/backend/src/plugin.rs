//! Zero-privilege `agistack.agent-runtime` plugin:
//! Owns `Arc<HarnessRuntime>` (single-mode EventBus architecture),
//! bridges `HarnessEvent` to `HostEventBus` canonical 3-frame `wire.*` topics,
//! handles `agent.*` inter-plugin commands, subscribes to `llm.model.rebound` and
//! `sandbox.config.updated`, and exposes isolated routes under
//! `/api/v1/p/agistack.agent-runtime/*`.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use agistack_contracts::{ServerWireFrame, SessionEventDto, SessionSnapshotDto, StreamFrameDto};
use agistack_dev_workspace_contracts::WorkspaceAccess;
use agistack_harness::event_contracts::{
    TOPIC_AGENT_CMD_APPROVAL, TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_STEER,
    TOPIC_AGENT_SESSION_EVENTS, TOPIC_LLM_REBIND, TOPIC_SANDBOX_CONFIG_UPDATED,
    TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};
use agistack_harness::{ApprovalDecision, HarnessEvent, HarnessRuntime, PermissionPreset};
use agistack_plugin_sdk::native::{
    PluginFactory, PluginManifestV2, PrincipalContext, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use self::auth::normalize_tenant_id;
use agistack_llm_router_contracts::BoundModelHandle;

mod auth;
mod commands;
mod events;
mod execution_router;
mod live_input;
mod operations;
mod plugin_event;
mod routes;
mod workspace;

pub const RECENT_WIRE_SESSIONS_CAP: usize = 64;

pub fn record_recent_wire_session(recent_sessions: &mut VecDeque<String>, session_id: &str) {
    if let Some(pos) = recent_sessions.iter().position(|s| s == session_id) {
        recent_sessions.remove(pos);
    }
    recent_sessions.push_back(session_id.to_string());
    while recent_sessions.len() > RECENT_WIRE_SESSIONS_CAP {
        recent_sessions.pop_front();
    }
}

pub async fn collect_lagged_wire_projections(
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
    harness: Arc<HarnessRuntime>,
    operations: operations::Operations,
    initial_permission_preset: String,
    workspace: Arc<dyn WorkspaceAccess>,
    recovery: Arc<tokio::sync::OnceCell<()>>,
}

impl AgentRuntimePlugin {
    pub fn new(
        harness: Arc<HarnessRuntime>,
        initial_permission_preset: String,
        workspace: Arc<dyn WorkspaceAccess>,
    ) -> Self {
        Self::with_recovery(
            harness,
            initial_permission_preset,
            workspace,
            Default::default(),
        )
    }

    fn with_recovery(
        harness: Arc<HarnessRuntime>,
        initial_permission_preset: String,
        workspace: Arc<dyn WorkspaceAccess>,
        recovery: Arc<tokio::sync::OnceCell<()>>,
    ) -> Self {
        Self {
            recovery,
            operations: operations::Operations::new(harness.clone()),
            harness,
            initial_permission_preset,
            workspace,
        }
    }

    pub fn build_manifest(initial_preset: &str) -> PluginManifestV2 {
        let mut m = crate::manifest();
        m.settings.defaults["preset"] = json!(initial_preset);
        m
    }
}

fn parse_approval_decision(decision: &str, text: Option<&str>) -> Option<ApprovalDecision> {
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
        self.workspace
            .subscribe_with_optional_reload(
                host,
                Arc::new(move |roots, revision| {
                    if let Some((primary, extra)) = roots.split_first() {
                        harness.apply_workspace_snapshot(primary, extra, revision);
                    } else {
                        harness.clear_workspace_roots();
                    }
                }),
            )
            .await?;

        // 4. Register EventBus Request/Reply handlers (`agent.*`).
        self.register_event_handlers(host)?;

        // 5. Register isolated HTTP routes under `/api/v1/p/agistack.agent-runtime/*`.
        self.register_http_routes(host)?;

        // The first activation can be a manual enable long after boot. A
        // remount must never consume a live turn's pending input as recovery.
        self.recovery.get_or_init(|| async {
            match self.harness.recover_durable_inbox().await {
                Ok(0) => {}
                Ok(count) => tracing::info!(
                    recovered_steers = count,
                    "recovered pending durable steers into session logs"
                ),
                Err(error) => tracing::warn!(%error, "failed to recover pending durable steers on activation"),
            }
        }).await;

        Ok(())
    }
}

pub struct AgentRuntimeFactory {
    harness: Arc<HarnessRuntime>,
    initial_permission_preset: String,
    workspace: Arc<dyn WorkspaceAccess>,
    recovery: Arc<tokio::sync::OnceCell<()>>,
}

impl AgentRuntimeFactory {
    pub fn new(
        harness: Arc<HarnessRuntime>,
        initial_permission_preset: String,
        workspace: Arc<dyn WorkspaceAccess>,
    ) -> Self {
        Self {
            harness,
            initial_permission_preset,
            workspace,
            recovery: Default::default(),
        }
    }
}

impl PluginFactory for AgentRuntimeFactory {
    fn manifest(&self) -> PluginManifestV2 {
        AgentRuntimePlugin::build_manifest(&self.initial_permission_preset)
    }
    fn legacy_guest_contract(&self, profile: &str, base_version: &str) -> Option<PluginManifestV2> {
        let mut contract = self.guest_contract();
        match (profile, base_version) {
            ("desktop", "0.2.1" | "0.2.2" | "0.2.3" | "0.2.4" | "0.2.5") => {
                contract
                    .permissions
                    .required
                    .retain(|cap| !execution_router::ROUTING_CAPABILITIES.contains(&cap.as_str()));
            }
            (_, "0.2.6") => {}
            _ => return None,
        }
        contract
            .routes
            .retain(|route| route.path != "/operations/{id}/resume");
        contract
            .permissions
            .required
            .retain(|cap| cap != "route:register:/operations/{id}/resume");
        Some(contract)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(AgentRuntimePlugin::with_recovery(
            Arc::clone(&self.harness),
            self.initial_permission_preset.clone(),
            self.workspace.clone(),
            self.recovery.clone(),
        ))
    }
}
