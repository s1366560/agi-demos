//! Event-Bus bridges allowing `agistack.agent-runtime` to discover tools,
//! assemble prompts/reminders, enforce guard interceptors, and invoke any active
//! plugin's tools strictly through the Host's `HostEventBus` (zero direct coupling).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::session::{SessionEventPayload, SessionPersistencePort};
use agistack_core::agent::tool_pipeline::{
    PreExecutePolicy, PreToolDecision, ToolExecutionView, ToolRiskMetadata,
};
use agistack_core::agent::types::MediaAttachment;
use agistack_core::ports::{CoreError, CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::{EffectStack, EventEnvelope, HostEventBus, PrincipalContext};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::event_contracts::{
    tool_invoke_topic, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_PIPELINE,
};
use crate::fs_observation::FsObservationPolicy;
use crate::subagent_tools::SPAWN_SUBAGENT_TOOL;

#[derive(Debug, Clone)]
pub struct DiscoveredEventTool {
    pub plugin_id: String,
    pub definition: ToolDefinition,
    pub read_only: bool,
    pub mutating: bool,
    pub elevated: bool,
}

/// Bind a turn to its ordered workspace grants without disclosing mount paths
/// on the event bus. A digest is a consistency check, never an authorization.
pub fn workspace_snapshot_digest(roots: &[std::path::PathBuf]) -> CoreResult<String> {
    let input = serde_json::to_string(roots)
        .map_err(|e| CoreError::Tool(format!("invalid workspace snapshot: {e}")))?;
    agistack_core::tool_permission::permission_input_digest(&input)
}

/// Snapshot of tools dynamically advertised by all active plugins via `tools.catalog`.
pub struct EventBusToolHost {
    session_id: String,
    bus: HostEventBus,
    principal: PrincipalContext,
    tools: BTreeMap<String, DiscoveredEventTool>,
    workspace_root: Option<String>,
    workspace_snapshot: Option<String>,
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
        Self::discover_with_spawn_allowed(session_id, bus, principal, true).await
    }

    /// Discover active plugin tools with explicit `allow_spawn` capability flag propagated
    /// into `TOPIC_TOOLS_CATALOG` and enforced fail-closed against `spawn_subagent`.
    pub async fn discover_with_spawn_allowed(
        session_id: impl Into<String>,
        bus: HostEventBus,
        principal: PrincipalContext,
        allow_spawn: bool,
    ) -> Self {
        let session_id = session_id.into();
        let catalog = bus
            .run_intercept(
                EventEnvelope::new(
                    TOPIC_TOOLS_CATALOG,
                    "agistack.agent-runtime",
                    &principal,
                    json!({
                        "session_id": session_id,
                        "tools": [],
                        "can_spawn": allow_spawn,
                    }),
                ),
                Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
            )
            .await
            .unwrap_or_else(|_| json!({ "tools": [] }));

        let mut tools = BTreeMap::new();
        if let Some(arr) = catalog.get("tools").and_then(Value::as_array) {
            for item in arr {
                let Some(name) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if name.trim().is_empty() {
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

                tools.insert(
                    name.to_string(),
                    DiscoveredEventTool {
                        plugin_id,
                        definition: ToolDefinition::new(name, description, input_schema),
                        read_only,
                        mutating,
                        elevated,
                    },
                );
            }
        }

        Self {
            session_id,
            bus,
            principal,
            tools,
            workspace_root: None,
            workspace_snapshot: None,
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

    /// Drain allowlisted non-surface session events (`TeamTaskUpdated`,
    /// `SubagentCatalogAdded`) returned alongside EventBus tool responses.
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

    // An untrusted catalog or an MCP readOnlyHint cannot establish this.
    // Only local reads routed to the specified provider qualify.
    fn guarantees_read_only(&self, name: &str) -> bool {
        let owner = match name {
            "read" | "list" | "glob" | "grep" => "agistack.tools-workspace",
            crate::skills::LOAD_SKILL_TOOL | crate::skills::READ_SKILL_RESOURCE_TOOL => {
                "agistack.skills-rules"
            }
            _ => return false,
        };
        self.tools
            .get(name)
            .is_some_and(|t| t.plugin_id == owner && t.read_only)
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        self.tools
            .get(name)
            .map(|t| ToolRiskMetadata {
                read_only: t.read_only,
                mutating: t.mutating,
                elevated: t.elevated,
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
        let env = EventEnvelope::new(topic, "agistack.agent-runtime", &self.principal, payload);
        let resp = tokio::select! {
            biased;
            _ = token.cancelled() => {
                return Err(CoreError::Cancelled(format!(
                    "TOOL_CANCELLED: '{tool}' cancelled while awaiting EventBus response"
                )));
            }
            res = async {
                if self.guarantees_read_only(tool) {
                    self.bus.request_to(&self.tools[tool].plugin_id, env).await
                } else { self.bus.request(env).await }
            } => {
                res.map_err(|e| CoreError::Tool(e.to_string()))?
            }
        };

        if let Some(arr) = resp.get("session_events").and_then(Value::as_array) {
            let mut allowed = Vec::new();
            for item in arr {
                if let Ok(ev) = serde_json::from_value::<SessionEventPayload>(item.clone()) {
                    let permitted = match &ev {
                        SessionEventPayload::TeamTaskUpdated { .. } => true,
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
        let res = match self
            .bus
            .run_intercept(
                EventEnvelope::new(
                    TOPIC_TOOLS_PIPELINE,
                    "agistack.agent-runtime",
                    &principal,
                    json!({
                        "session_id": exec.session_id,
                        "call_id": exec.call_id,
                        "tool": exec.name,
                        "arguments": args,
                        "read_only": exec.risk.read_only,
                        "mutating": exec.risk.mutating,
                        "elevated": exec.risk.elevated,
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

        if let Some(reason) = res
            .get("denied_reason")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let code = res
                .get("denied_code")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("PLUGIN_POLICY_DENIED");
            return PreToolDecision::Deny {
                code: code.to_string(),
                reason: reason.to_string(),
            };
        }
        PreToolDecision::Allow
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
    let res = bus
        .run_intercept(
            EventEnvelope::new(
                TOPIC_PROMPT_ASSEMBLE,
                "agistack.agent-runtime",
                principal,
                payload,
            ),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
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

/// Helper for any plugin exposing a `ToolHost` onto `HostEventBus` via `ScopedHostApi`.
pub fn register_tool_host_on_event_bus(
    host: &agistack_runtime::ScopedHostApi,
    tool_host: Arc<dyn ToolHost>,
    read_only_tools: &[&str],
    mutating_tools: &[&str],
    elevated_tools: &[&str],
) -> agistack_runtime::RuntimeResult<()> {
    register_scoped_tool_host(
        host,
        tool_host.clone(),
        read_only_tools,
        mutating_tools,
        elevated_tools,
        move |_| Ok(tool_host.clone()),
    )
}

/// Bind dispatch to a caller-specific tool host while retaining shared definitions.
pub fn register_scoped_tool_host(
    host: &agistack_runtime::ScopedHostApi,
    tool_host: Arc<dyn ToolHost>,
    read_only_tools: &[&str],
    mutating_tools: &[&str],
    elevated_tools: &[&str],
    select: impl Fn(&EventEnvelope) -> agistack_runtime::RuntimeResult<Arc<dyn ToolHost>>
        + Send
        + Sync
        + 'static,
) -> agistack_runtime::RuntimeResult<()> {
    let select = Arc::new(select);
    let plugin_id = host.plugin_id().to_string();
    let defs = tool_host.tool_definitions().unwrap_or_default();
    if defs.is_empty() {
        return Ok(());
    }

    let catalog_items: Vec<Value> = defs
        .iter()
        .map(|d| {
            let in_ro = read_only_tools.contains(&d.name.as_str());
            let in_mut = mutating_tools.contains(&d.name.as_str());
            let in_elev = elevated_tools.contains(&d.name.as_str());
            let (ro, muta, elev) = if !in_ro && !in_mut && !in_elev {
                let risk = tool_host.tool_risk(&d.name);
                (risk.read_only, risk.mutating, risk.elevated)
            } else if in_ro && (in_mut || in_elev) {
                (false, true, true)
            } else {
                (in_ro, in_mut || in_elev, in_elev)
            };
            json!({
                "plugin_id": plugin_id,
                "name": d.name,
                "description": d.description,
                "input_schema": d.input_schema,
                "read_only": ro,
                "mutating": muta,
                "elevated": elev,
            })
        })
        .collect();

    host.events_intercept(
        TOPIC_TOOLS_CATALOG,
        20,
        Arc::new(move |mut env, next| {
            let extra = catalog_items.clone();
            Box::pin(async move {
                let mut tools = env
                    .payload
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                tools.extend(extra);
                env.payload["tools"] = Value::Array(tools);
                next(env).await
            })
        }),
    )?;

    for def in defs {
        let name = def.name.clone();
        let select = Arc::clone(&select);
        host.events_handle(
            tool_invoke_topic(&name),
            Arc::new(move |env| {
                let select = Arc::clone(&select);
                let tname = name.clone();
                Box::pin(async move {
                    let th_inner = select(&env)?;
                    let args = env
                        .payload
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| env.payload.clone());
                    let raw = serde_json::to_string(&args)
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let call_id = env
                        .payload
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let result = th_inner
                        .call_with_context(call_id, &tname, &raw)
                        .await
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let mut resp = json!({ "output": result.output_json });
                    if !result.media.is_empty() {
                        resp["media"] = serde_json::to_value(&result.media)
                            .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    }
                    Ok(resp)
                })
            }),
        )?;
    }
    Ok(())
}

/// Mount any `ToolHost` directly onto a [`HostEventBus`] using each tool's declared
/// [`ToolHost::tool_risk`] metadata, registering disposal into `effects`.
pub fn mount_tool_host_on_bus(
    bus: &HostEventBus,
    plugin_id: impl Into<String>,
    tool_host: Arc<dyn ToolHost>,
    effects: &EffectStack,
) {
    let plugin_id = plugin_id.into();
    let defs = tool_host.tool_definitions().unwrap_or_default();
    if defs.is_empty() {
        return;
    }
    let catalog_items: Vec<Value> = defs
        .iter()
        .map(|d| {
            let risk = tool_host.tool_risk(&d.name);
            json!({
                "plugin_id": plugin_id,
                "name": d.name,
                "description": d.description,
                "input_schema": d.input_schema,
                "read_only": risk.read_only,
                "mutating": risk.mutating,
                "elevated": risk.elevated,
            })
        })
        .collect();

    bus.intercept(
        TOPIC_TOOLS_CATALOG,
        20,
        Arc::new(move |mut env, next| {
            let extra = catalog_items.clone();
            Box::pin(async move {
                let mut tools = env
                    .payload
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                tools.extend(extra);
                env.payload["tools"] = Value::Array(tools);
                next(env).await
            })
        }),
        effects,
    );

    for def in defs {
        let name = def.name.clone();
        let th = Arc::clone(&tool_host);
        let _ = bus.handle(
            &plugin_id,
            tool_invoke_topic(&name),
            Arc::new(move |env| {
                let th_inner = Arc::clone(&th);
                let tname = name.clone();
                Box::pin(async move {
                    let args = env
                        .payload
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| env.payload.clone());
                    let raw = serde_json::to_string(&args)
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let call_id = env
                        .payload
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let result = th_inner
                        .call_with_context(call_id, &tname, &raw)
                        .await
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let mut resp = json!({ "output": result.output_json });
                    if !result.media.is_empty() {
                        resp["media"] = serde_json::to_value(&result.media)
                            .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    }
                    Ok(resp)
                })
            }),
            effects,
        );
    }
}

#[cfg(test)]
#[path = "event_bridge_tests.rs"]
mod tests;
