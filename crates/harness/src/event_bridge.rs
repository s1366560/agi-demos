//! Event-Bus bridges allowing the Agent runtime to discover tools,
//! assemble prompts/reminders, enforce guard interceptors, and invoke any active
//! plugin's tools strictly through the Host's `HostEventBus` (zero direct coupling).

use agistack_skills_rules_contracts::SKILL_TOOL;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::session::{
    SessionEventPayload, SessionHeader, SessionPersistencePort, SessionVisibility,
    SessionWorkspaceBinding,
};
use agistack_core::agent::tool_pipeline::{
    PreExecutePolicy, PreToolDecision, ToolExecutionView, ToolPolicyDecision, ToolRiskMetadata,
};
use agistack_core::agent::types::MediaAttachment;
use agistack_core::ports::{CoreError, CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::event_bus::RequestSnapshot;
use agistack_runtime::{EventEnvelope, HostEventBus, PrincipalContext};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::event_contracts::{
    tool_invoke_topic, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_PIPELINE,
};
use crate::fs_observation::FsObservationPolicy;
use crate::subagent_tools::SPAWN_SUBAGENT_TOOL;

use agistack_runtime::journal::ScopedJournal;

tokio::task_local! {
    static TOOL_OWNER: (String,ScopedJournal);
    static TURN_VISIBILITY: Option<(String, String, SessionVisibility)>;
}

/// Private session documents are available only while polling a turn whose
/// authenticated session header carries that exact bridge and owner.
pub(crate) async fn with_turn_visibility<F: std::future::Future>(
    header: Option<&SessionHeader>,
    work: F,
) -> F::Output {
    let key = header.filter(|h| !h.visibility.is_public()).map(|h| {
        (
            h.tenant_id.clone(),
            h.session_id.clone(),
            h.visibility.clone(),
        )
    });
    TURN_VISIBILITY.scope(key, work).await
}

pub fn turn_visibility(tenant: &str, sid: &str) -> SessionVisibility {
    TURN_VISIBILITY
        .try_with(|key| {
            key.as_ref()
                .filter(|(t, s, _)| t == tenant && s == sid)
                .map(|(_, _, v)| v.clone())
        })
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Bind only this operation's session. Other sessions, detached work and
/// serialized tool arguments cannot acquire the caller's journal authority.
pub async fn with_tool_owner<T>(
    sid: &str,
    journal: &ScopedJournal,
    work: impl std::future::Future<Output = T>,
) -> T {
    TOOL_OWNER
        .scope((sid.to_owned(), journal.clone()), work)
        .await
}

#[derive(Debug, Clone)]
pub struct DiscoveredEventTool {
    pub plugin_id: String,
    /// A dynamic provider can replace a backing resource without replacing
    /// its event handler. Retain its discovery fingerprint outside model input.
    pub binding: Option<String>,
    pub definition: ToolDefinition,
    pub read_only: bool,
    pub mutating: bool,
    pub elevated: bool,
    pub host_consent_surface: bool,
}

/// Snapshot of tools dynamically advertised by all active plugins via `tools.catalog`.
pub struct EventBusToolHost {
    session_id: String,
    principal: PrincipalContext,
    pub(crate) requests: Arc<RequestSnapshot>,
    tools: BTreeMap<String, DiscoveredEventTool>,
    workspace_root: Option<String>,
    workspace_snapshot: Option<String>,
    workspace_binding: Option<Arc<SessionWorkspaceBinding>>,
    fs_observations: Option<FsObservationPolicy>,
    pending_session_events: Arc<Mutex<Vec<SessionEventPayload>>>,
}

impl EventBusToolHost {
    /// Discover every active plugin's tools by running the `tools.catalog` waterfall.
    pub async fn discover(
        session_id: impl Into<String>,
        bus: HostEventBus,
        principal: PrincipalContext,
    ) -> Self {
        Self::discover_for_step(session_id, bus, principal, true, &[]).await
    }

    /// Discover active plugin tools with explicit `allow_spawn` capability flag propagated
    /// into `TOPIC_TOOLS_CATALOG` and enforced fail-closed against `spawn_subagent`.
    pub async fn discover_with_spawn_allowed(
        session_id: impl Into<String>,
        bus: HostEventBus,
        principal: PrincipalContext,
        allow_spawn: bool,
    ) -> Self {
        Self::discover_for_step(session_id, bus, principal, allow_spawn, &[]).await
    }

    /// Discover active plugin tools for a step, propagating `can_spawn` and the
    /// session's durable `activated_skills` list so plugins can progressively
    /// unlock skill-gated tools.
    pub async fn discover_for_step(
        session_id: impl Into<String>,
        bus: HostEventBus,
        principal: PrincipalContext,
        allow_spawn: bool,
        activated_skills: &[String],
    ) -> Self {
        let session_id = session_id.into();
        let scope = agistack_runtime::ScopePath::for_session(&principal.tenant_id, &session_id);
        let requests = Arc::new(bus.request_snapshot_in(&scope, &principal));
        let env = EventEnvelope::new(
            TOPIC_TOOLS_CATALOG,
            agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
            &principal,
            json!({
                "session_id": session_id,
                "tools": [],
                "can_spawn": allow_spawn,
                "activated_skills": activated_skills,
            }),
        );
        let catalog = async {
            requests
                .binding()?
                .run(bus.run_intercept_resilient_in(
                    &scope,
                    env,
                    Arc::new(|e| Box::pin(async move { Ok(e.payload) })),
                ))
                .await
        }
        .await
        .unwrap_or_else(|_| json!({ "tools": [] }));

        let mut tools = BTreeMap::new();
        if let Some(arr) = catalog.get("tools").and_then(Value::as_array) {
            for item in arr {
                let Some(name) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if name.trim().is_empty()
                    || agistack_subagent_team_contracts::TEAM_TASK_TOOLS.contains(&name)
                {
                    continue;
                }
                if !allow_spawn && name == SPAWN_SUBAGENT_TOOL {
                    continue;
                }
                let plugin_id = item
                    .get("plugin_id")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                if name == crate::composite_tools::RUN_CODE_TOOL
                    && requests
                        .provider_for(&tool_invoke_topic(name), "capability:ptc-wasm")
                        .as_ref()
                        != Some(&plugin_id)
                {
                    continue;
                }
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let input_schema = item
                    .get("input_schema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));

                // Fail-closed risk derivation on omitted or contradictory catalog flags.
                let read_only_opt = item.get("read_only").and_then(Value::as_bool);
                let mutating_opt = item.get("mutating").and_then(Value::as_bool);
                let elevated_opt = item.get("elevated").and_then(Value::as_bool);

                let raw_ro = read_only_opt.unwrap_or(false);
                let raw_mut = mutating_opt.unwrap_or(!raw_ro);
                let raw_elev = elevated_opt.unwrap_or(raw_mut || !raw_ro);
                let contradictory = raw_ro && (raw_mut || raw_elev);
                let (read_only, mutating, elevated) = if contradictory {
                    (false, true, true)
                } else {
                    let elev = raw_elev;
                    let muta = raw_mut || elev;
                    let ro = raw_ro && !muta && !elev;
                    (ro, muta, elev)
                };
                let declared_consent = item
                    .get("host_consent_surface")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let host_consent_surface = !contradictory
                    && declared_consent
                    && requests.provider_holds_capability(
                        &tool_invoke_topic(name),
                        &plugin_id,
                        "desktop:consent",
                    );

                tools.insert(
                    name.to_string(),
                    DiscoveredEventTool {
                        plugin_id,
                        binding: item
                            .get("binding")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        definition: ToolDefinition::new(name, description, input_schema),
                        read_only,
                        mutating,
                        elevated,
                        host_consent_surface,
                    },
                );
            }
        }

        Self {
            session_id,
            principal,
            requests,
            tools,
            workspace_root: None,
            workspace_snapshot: None,
            workspace_binding: None,
            fs_observations: None,
            pending_session_events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn with_workspace_root(mut self, workspace_root: Option<String>) -> Self {
        self.workspace_root = workspace_root.filter(|s| !s.trim().is_empty());
        self
    }

    pub(crate) fn with_workspace_snapshot(mut self, digest: Option<String>) -> Self {
        self.workspace_snapshot = digest;
        self
    }

    pub(crate) fn with_workspace_binding(
        mut self,
        binding: Option<Arc<SessionWorkspaceBinding>>,
    ) -> Self {
        if binding
            .as_deref()
            .is_some_and(SessionWorkspaceBinding::is_no_workspace)
        {
            // Filter the dispatch map itself, including programmatic calls.
            self.tools.retain(|name, _| {
                !matches!(
                    name.as_str(),
                    "read"
                        | "list"
                        | "glob"
                        | "grep"
                        | "write"
                        | "edit"
                        | "patch"
                        | "bash"
                        | "worktree"
                )
            });
        }
        self.workspace_binding = binding;
        self
    }

    pub fn with_fs_observations(mut self, policy: FsObservationPolicy) -> Self {
        self.fs_observations = Some(policy);
        self
    }

    pub fn concurrency_safe_names(&self) -> Vec<String> {
        self.tools
            .values()
            .filter(|t| t.read_only)
            .map(|t| t.definition.name.clone())
            .collect()
    }

    pub fn discovered_definitions(&self) -> Vec<ToolDefinition> {
        self.tools.values().map(|t| t.definition.clone()).collect()
    }

    /// Only subagent entries for this session may originate in a tool reply.
    /// Team mutations must pass through the session's own board and CAS checks.
    pub fn drain_session_events(&self) -> Vec<SessionEventPayload> {
        self.pending_session_events
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }
}

#[async_trait]
impl ToolHost for EventBusToolHost {
    fn list_tools(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        self.tools.get(name).map(|t| t.definition.clone())
    }

    fn dispatch_provider(&self, name: &str) -> String {
        let Some(tool) = self.tools.get(name) else {
            return String::new();
        };
        // The binding can name a tenant resource. Compare its digest without
        // publishing the raw binding to subscribers of the session log.
        match &tool.binding {
            None => tool.plugin_id.clone(),
            Some(binding) => agistack_core::tool_permission::permission_input_digest(
                &Value::String(binding.clone()).to_string(),
            )
            .map(|digest| format!("{}@{digest}", tool.plugin_id))
            .unwrap_or_default(),
        }
    }

    // An untrusted catalog or an MCP readOnlyHint cannot establish this.
    // Only local reads routed to the specified provider qualify.
    fn guarantees_read_only(&self, name: &str) -> bool {
        let capability = match name {
            "read" | "list" | "glob" | "grep" => "capability:workspace-tools",
            SKILL_TOOL => "capability:skills",
            _ => return false,
        };
        self.tools.get(name).is_some_and(|t| {
            t.read_only
                && self
                    .requests
                    .provider_for(&tool_invoke_topic(name), capability)
                    .as_ref()
                    == Some(&t.plugin_id)
        })
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        self.tools
            .get(name)
            .map(|t| ToolRiskMetadata {
                read_only: t.read_only,
                mutating: t.mutating,
                elevated: t.elevated,
                host_consent_surface: t.host_consent_surface,
            })
            .unwrap_or_else(ToolRiskMetadata::fail_closed)
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        self.call_with_content(tool, input_json)
            .await
            .map(|r| r.output_json)
    }

    async fn call_with_content(&self, tool: &str, input_json: &str) -> CoreResult<ToolResult> {
        self.call_with_context("", tool, input_json).await
    }

    async fn call_with_context(
        &self,
        call_id: &str,
        tool: &str,
        input_json: &str,
    ) -> CoreResult<ToolResult> {
        self.call_with_cancel(call_id, tool, input_json, None).await
    }

    async fn call_with_cancel(
        &self,
        call_id: &str,
        tool: &str,
        input_json: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ToolResult> {
        let token = CancellationToken::new();
        let _cancel_guard = cancel.map(|c| {
            let t = token.clone();
            c.on_cancel_guard(move || t.cancel())
        });
        if token.is_cancelled() {
            return Err(CoreError::Cancelled(format!(
                "TOOL_CANCELLED: '{tool}' cancelled before EventBus dispatch"
            )));
        }
        if !self.tools.contains_key(tool) {
            return Err(CoreError::Tool(format!(
                "tool '{tool}' is not registered by any active plugin"
            )));
        }
        let arguments: Value = if input_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(input_json)
                .map_err(|e| CoreError::Tool(format!("invalid JSON arguments for '{tool}': {e}")))?
        };
        let mut payload = json!({
            "session_id": self.session_id,
            "tool": tool,
            "arguments": arguments,
        });
        if let Some(binding) = &self.tools[tool].binding {
            payload["binding"] = Value::String(binding.clone());
        }
        if !call_id.trim().is_empty() {
            payload["call_id"] = Value::String(call_id.to_string());
        }
        if let Some(ws) = &self.workspace_root {
            payload["workspace_root"] = Value::String(ws.clone());
        }
        if let Some(digest) = &self.workspace_snapshot {
            payload["workspace_snapshot"] = Value::String(digest.clone());
        }
        if let Some(fs_obs) = &self.fs_observations {
            if let Some(intent) = fs_obs
                .derive_write_intent(
                    &self.session_id,
                    self.workspace_root.as_deref(),
                    tool,
                    &payload["arguments"],
                )
                .await
            {
                payload["fs_guard"] = serde_json::to_value(intent)
                    .map_err(|e| CoreError::Tool(format!("serialize fs_guard: {e}")))?;
            }
        }

        let topic = tool_invoke_topic(tool);
        let env = EventEnvelope::new(
            topic,
            agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
            &self.principal,
            payload,
        );
        let owner = TOOL_OWNER
            .try_with(|(sid, j)| (sid == &self.session_id).then(|| j.clone()))
            .ok()
            .flatten();
        let resp = tokio::select! {
            biased;
            _ = token.cancelled() => {
                return Err(CoreError::Cancelled(format!(
                    "TOOL_CANCELLED: '{tool}' cancelled while awaiting EventBus response"
                )));
            }
            res = workspace::with_binding(&self.session_id, self.workspace_binding.as_ref(),
                self.requests.request_to_with_journal(&self.tools[tool].plugin_id, env, owner.as_ref())) => res.map_err(|e| match e {
                    agistack_runtime::RuntimeError::ToolRejected(_) => CoreError::ToolRejected(e.to_string()),
                    _ => CoreError::Tool(e.to_string()),
                })?
        };

        if let Some(arr) = resp.get("session_events").and_then(Value::as_array) {
            let mut allowed = Vec::new();
            for item in arr {
                if let Ok(ev) = serde_json::from_value::<SessionEventPayload>(item.clone()) {
                    let permitted = match &ev {
                        SessionEventPayload::SubagentCatalogAdded { entry } => {
                            entry.parent_session_id == self.session_id
                        }
                        _ => false,
                    };
                    if permitted {
                        allowed.push(ev);
                    }
                }
            }
            if !allowed.is_empty() {
                if let Ok(mut guard) = self.pending_session_events.lock() {
                    guard.extend(allowed);
                }
            }
        }

        let output_json = if let Some(output) = resp.get("output").and_then(Value::as_str) {
            output.to_string()
        } else if let Some(s) = resp.as_str() {
            s.to_string()
        } else {
            serde_json::to_string_pretty(&resp)
                .map_err(|e| CoreError::Tool(format!("serialize tool output: {e}")))?
        };

        let media: Vec<MediaAttachment> = match resp.get("media") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                .map_err(|e| CoreError::Tool(format!("invalid tool media payload: {e}")))?,
            _ => Vec::new(),
        };

        Ok(ToolResult {
            output_json,
            media,
            control_outcome: None,
            control_generation: None,
            permission_required: None,
        })
    }
}

/// Build a non-privileged, tenant-scoped [`PrincipalContext`] for internal
/// session tool, prompt, and pipeline EventBus dispatches so audit logs and
/// downstream plugins scope strictly to the owning session's tenant.
pub fn session_tool_principal(tenant_id: &str, session_id: &str) -> PrincipalContext {
    let trimmed = tenant_id.trim();
    let tid = if trimmed.is_empty() {
        "default"
    } else {
        trimmed
    };
    PrincipalContext {
        tenant_id: tid.to_string(),
        user_id: format!("session:{session_id}"),
        email: String::new(),
        role: "member".to_string(),
        permissions: BTreeSet::new(),
        auth_method: "session_tool".to_string(),
    }
}

/// Pre-execute tool policy delegating guard checks onto the `tools.pipeline` waterfall
/// so any plugin (e.g. `agistack.plan-todo` or a 3rd-party guard plugin) can allow or
/// deny tool execution dynamically without hardcoding policies in the Agent Runtime.
pub struct EventBusToolPolicy {
    bus: HostEventBus,
    principal: Option<PrincipalContext>,
    persistence: Option<Arc<dyn SessionPersistencePort>>,
}

impl EventBusToolPolicy {
    pub fn new(bus: HostEventBus) -> Self {
        Self {
            bus,
            principal: None,
            persistence: None,
        }
    }

    /// Bind a fixed tenant-scoped [`PrincipalContext`] for `tools.pipeline` intercepts.
    pub fn with_principal(bus: HostEventBus, principal: PrincipalContext) -> Self {
        Self {
            bus,
            principal: Some(principal),
            persistence: None,
        }
    }

    /// Dynamically resolve the owning session's tenant from `persistence` before
    /// dispatching `tools.pipeline` intercepts, failing closed on storage errors
    /// or missing/deleted session headers.
    pub fn with_persistence(
        bus: HostEventBus,
        persistence: Arc<dyn SessionPersistencePort>,
    ) -> Self {
        Self {
            bus,
            principal: None,
            persistence: Some(persistence),
        }
    }

    async fn resolve_principal(&self, session_id: &str) -> Result<PrincipalContext, String> {
        if let Some(principal) = &self.principal {
            return Ok(principal.clone());
        }
        if let Some(persistence) = &self.persistence {
            let header = persistence
                .read_header(session_id)
                .await
                .map_err(|e| format!("failed to resolve session tenant: {e}"))?
                .ok_or_else(|| {
                    format!(
                        "session '{session_id}' header missing; cannot resolve tenant for tools.pipeline"
                    )
                })?;
            return Ok(session_tool_principal(&header.tenant_id, session_id));
        }
        Ok(session_tool_principal("default", session_id))
    }
}

#[async_trait]
impl PreExecutePolicy for EventBusToolPolicy {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
        let principal = match self.resolve_principal(&exec.session_id).await {
            Ok(p) => p,
            Err(reason) => {
                tracing::error!(
                    session_id = %exec.session_id,
                    tool = %exec.name,
                    error = %reason,
                    "tools.pipeline tenant resolution failed; denying fail-closed"
                );
                return PreToolDecision::Deny {
                    code: "POLICY_TENANT_ERROR".into(),
                    reason,
                };
            }
        };
        let args: Value = (*exec.arguments).clone();
        let scope =
            agistack_runtime::ScopePath::for_session(&principal.tenant_id, &exec.session_id);
        let res = match self
            .bus
            .run_intercept_in(
                &scope,
                EventEnvelope::new(
                    TOPIC_TOOLS_PIPELINE,
                    agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                    &principal,
                    json!({
                        "session_id": exec.session_id,
                        "call_id": exec.call_id,
                        "tool": exec.name,
                        "arguments": args,
                        "read_only": exec.risk.read_only,
                        "mutating": exec.risk.mutating,
                        "elevated": exec.risk.elevated,
                        "host_consent_surface": exec.risk.host_consent_surface,
                        "denied_reason": null,
                    }),
                ),
                Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(
                    tool = %exec.name,
                    error = %err,
                    "tools.pipeline policy intercept failed; denying fail-closed"
                );
                return PreToolDecision::Deny {
                    code: "POLICY_BUS_ERROR".into(),
                    reason: format!("tool policy evaluation failed: {err}"),
                };
            }
        };

        ToolPolicyDecision::from_response(&res)
    }
}

/// Query static prompt sections from all active plugins intercepting `prompt.assemble`.
pub async fn collect_event_bus_prompt_sections(
    bus: &HostEventBus,
    session_id: &str,
    principal: &PrincipalContext,
    phase: &str,
    turn: u32,
    step: u32,
) -> Vec<String> {
    collect_scoped_prompt_sections(bus, session_id, principal, phase, turn, step, (None, None))
        .await
}

pub async fn collect_scoped_prompt_sections(
    bus: &HostEventBus,
    session_id: &str,
    principal: &PrincipalContext,
    phase: &str,
    turn: u32,
    step: u32,
    (root, digest): (Option<&str>, Option<&str>),
) -> Vec<String> {
    collect_bound_prompt_sections(
        bus,
        session_id,
        principal,
        phase,
        turn,
        step,
        (root, digest, None),
    )
    .await
}

pub(crate) async fn collect_bound_prompt_sections(
    bus: &HostEventBus,
    session_id: &str,
    principal: &PrincipalContext,
    phase: &str,
    turn: u32,
    step: u32,
    (root, digest, binding): (
        Option<&str>,
        Option<&str>,
        Option<&Arc<SessionWorkspaceBinding>>,
    ),
) -> Vec<String> {
    let mut payload = json!({
        "session_id": session_id,
        "phase": phase,
        "turn": turn,
        "step": step,
        "sections": [],
    });
    if let Some(path) = root {
        payload["workspace_root"] = json!(path);
    }
    if let Some(digest) = digest {
        payload["workspace_snapshot"] = json!(digest);
    }
    let scope = agistack_runtime::ScopePath::for_session(&principal.tenant_id, session_id);
    let sections = bus.run_intercept_resilient_in(
        &scope,
        EventEnvelope::new(
            TOPIC_PROMPT_ASSEMBLE,
            agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
            principal,
            payload,
        ),
        Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
    );
    let res = workspace::with_binding(session_id, binding, sections)
        .await
        .unwrap_or_else(|_| json!({ "sections": [] }));

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    if let Some(arr) = res.get("sections").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if seen.insert(s.to_string()) {
                    out.push(s.to_string());
                }
            }
        }
    }
    out
}

mod workspace;
pub(crate) use workspace::with_binding;
pub use workspace::{resolve_call_roots, resolve_tool_roots};
mod registration;
pub use registration::{
    mount_tool_host_on_bus, register_scoped_tool_host, register_tool_host_on_event_bus,
};

#[cfg(test)]
#[path = "event_bridge_tests.rs"]
mod tests;

#[cfg(test)]
mod consent_tests;
