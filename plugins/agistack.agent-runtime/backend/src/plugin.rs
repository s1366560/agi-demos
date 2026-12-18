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
mod policy;
mod preset_routes;
mod routes;
mod wire;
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

async fn lagged_sessions(rt: &HarnessRuntime, recent: &VecDeque<String>) -> BTreeSet<String> {
    let mut ids: BTreeSet<_> = recent.iter().cloned().collect();
    ids.extend(rt.active_session_ids().await);
    ids
}

async fn lagged_projection(rt: &HarnessRuntime, sid: String) -> Option<(String, ServerWireFrame)> {
    let before = rt.read_session_header(&sid).await.ok()??;
    if !before.visibility.is_public() {
        return None;
    }
    let tenant = normalize_tenant_id(&before.tenant_id);
    let snapshot = rt.snapshot(&sid).await.ok()?;
    let after = rt.read_session_header(&sid).await.ok()??;
    if !after.visibility.is_public()
        || normalize_tenant_id(&after.tenant_id) != tenant
        || after.created_at_ms != before.created_at_ms
    {
        tracing::warn!("skipping projection after session identity changed mid-snapshot");
        return None;
    }
    Some((
        tenant,
        ServerWireFrame::Projection {
            session_id: sid,
            snapshot: SessionSnapshotDto::from(&snapshot),
        },
    ))
}

pub async fn collect_lagged_wire_projections(
    rt: &HarnessRuntime,
    recent: &VecDeque<String>,
) -> Vec<(String, ServerWireFrame)> {
    let mut out = Vec::new();
    for sid in lagged_sessions(rt, recent).await {
        out.extend(lagged_projection(rt, sid).await);
    }
    out
}

#[derive(Clone)]
pub struct AgentRuntimePlugin {
    wire: Arc<wire::WireDispatcher>,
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
        Self {
            recovery: Default::default(),
            wire: Default::default(),
            operations: operations::Operations::new(harness.clone()),
            harness,
            initial_permission_preset,
            workspace,
        }
    }

    pub fn build_manifest(initial_preset: &str) -> PluginManifestV2 {
        let mut m = crate::manifest();
        // Only a signed guest has an independently versioned stream policy.
        m.runtime.parallel = false;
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
        // A candidate can register effects, but it cannot update shared state.
        host.require_execution_capability("llm:use")?;
        let harness = self.harness.clone();
        let current = host.clone();
        self.workspace
            .subscribe_with_optional_reload(
                host,
                Arc::new(move |roots, revision| {
                    if !current.is_current() {
                        return;
                    }
                    if let Some((primary, extra)) = roots.split_first() {
                        harness.apply_workspace_snapshot(primary, extra, revision);
                    } else {
                        harness.clear_workspace_roots();
                    }
                }),
            )
            .await?;
        self.wire.attach(host);
        let publisher = host.clone();
        let shared = self.clone();
        host.on_published(move || async move { shared.start(&publisher).await })?;
        let settings_host = host.clone();
        let h = self.harness.clone();
        host.on_settings_change(move |val| {
            if settings_host.is_current() {
                if let Some(parsed) = val
                    .get("preset")
                    .and_then(Value::as_str)
                    .and_then(PermissionPreset::parse)
                {
                    h.set_permission_preset(parsed);
                }
            }
        });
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
                        if !env.caller_superadmin || !host_inner.is_current() {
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
            let host_c = host.clone();
            host.events_subscribe(
                TOPIC_SANDBOX_CONFIG_UPDATED,
                "*",
                Arc::new(move |env| {
                    let h = Arc::clone(&harness);
                    let host_inner = host_c.clone();
                    Box::pin(async move {
                        if !env.caller_superadmin || !host_inner.is_current() {
                            return;
                        }
                        if let Some(ms) = env.payload.get("timeout_ms").and_then(Value::as_u64) {
                            h.set_tool_timeout_ms(ms);
                        }
                    })
                }),
            )?;
        }
        self.register_event_handlers(host)?;
        self.register_http_routes(host)
    }
}

impl AgentRuntimePlugin {
    async fn start(&self, host: &ScopedHostApi) {
        // New generations inherit a live permission selection. Applying defaults
        // again here could silently undo a user's downgrade to read-only.
        if self.wire.start(self.harness.clone()) {
            if let Some(parsed) = host
                .settings_get()
                .get("preset")
                .and_then(Value::as_str)
                .and_then(PermissionPreset::parse)
            {
                self.harness.set_permission_preset(parsed);
            }
        }
        if let Ok(Some((meta, bound))) = host.model_current::<BoundModelHandle>() {
            self.harness.rebind_model_with_context_limit(
                meta.provider,
                meta.model,
                Arc::clone(&bound.0),
                meta.llm_intelligence,
                meta.context_limit.map(|n| n as u64),
            );
        }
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
    }
}

// All generations of this factory share the runtime's operation reservations,
// recovery fence and sole broadcast receiver. Per-package policy stays scoped.
pub struct AgentRuntimeFactory(AgentRuntimePlugin);

impl AgentRuntimeFactory {
    pub fn new(
        harness: Arc<HarnessRuntime>,
        initial_permission_preset: String,
        workspace: Arc<dyn WorkspaceAccess>,
    ) -> Self {
        Self(AgentRuntimePlugin::new(
            harness,
            initial_permission_preset,
            workspace,
        ))
    }
}

impl PluginFactory for AgentRuntimeFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    fn manifest(&self) -> PluginManifestV2 {
        self.0.manifest()
    }
    fn legacy_guest_contract(&self, profile: &str, base_version: &str) -> Option<PluginManifestV2> {
        let mut contract = self.guest_contract();
        contract.version = base_version.into();
        contract.runtime.parallel = matches!(base_version, "0.3.0" | "0.3.1");
        match (profile, base_version) {
            ("desktop", "0.2.1" | "0.2.2" | "0.2.3" | "0.2.4" | "0.2.5") => {
                contract
                    .permissions
                    .required
                    .retain(|cap| !execution_router::ROUTING_CAPABILITIES.contains(&cap.as_str()));
            }
            (_, "0.2.6" | "0.3.0" | "0.3.1") => {}
            (_, "0.2.7") => return Some(contract),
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
        Arc::new(self.0.clone())
    }
}
