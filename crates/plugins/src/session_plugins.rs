//! Session-scoped dual-plane dynamic plugin lifecycle (Section 3.6.2).
//!
//! - Every temporary revision `(session_id, plugin_id, rev)` is strictly immutable.
//! - Backend runs in a session-scoped `WasmPluginToolHost` mounted on
//!   `ScopePath::for_session(tenant_id, session_id)` with its own `EffectStack`.
//! - Frontend mounts only after explicit user approval (rendered in `conversation.composer`).
//! - `SlotEntryBoundary` render error summaries are queued into the next Agent turn
//!   via `prompt.assemble` interception; revising produces a new immutable `rev`.
//! - Closing or deleting the session disposes both backend `EffectStack`/`WasmPluginToolHost`
//!   and notifies the frontend to unmount all session UI slots.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use agistack_runtime::{
    EffectStack, EventEnvelope, HostKernel, PluginRuntimeKind, PluginRuntimeSpec, PluginToolSpec,
    PrincipalContext, ScopePath, Volatile, WasmJsExecutorPort,
};
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::client_slots::ClientSlotErrorSummary;
use crate::wasm_host::WasmPluginToolHost;

#[cfg(test)]
mod lifecycle_tests;

pub const TOPIC_HOST_SESSION_PLUGIN_PROPOSED: &str = "host.session_plugin.proposed";
pub const TOPIC_HOST_SESSION_PLUGIN_MOUNTED: &str = "host.session_plugin.mounted";
pub const TOPIC_HOST_SESSION_PLUGIN_DENIED: &str = "host.session_plugin.denied";
pub const TOPIC_HOST_SESSION_PLUGIN_DISPOSED: &str = "host.session_plugin.disposed";
pub const TOPIC_HOST_PLUGINS_SESSION_PLUGIN: &str = "host.plugins.session_plugin";
const TOPIC_PROMPT_ASSEMBLE: &str = "prompt.assemble";
const TOPIC_TOOLS_CATALOG: &str = "tools.catalog";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct SessionUiSlotSpec {
    pub slot: String,
    pub entry_id: String,
    pub html: String,
    #[serde(default)]
    pub match_key: Option<String>,
    #[serde(default = "default_order")]
    pub order: i32,
}

fn default_order() -> i32 {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposeSessionPluginInput {
    pub plugin_id: String,
    pub rev: String,
    pub session_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub backend_js: Option<String>,
    #[serde(default)]
    pub tools: Vec<PluginToolSpec>,
    #[serde(default)]
    pub ui_slot: Option<SessionUiSlotSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum SessionPluginStatus {
    PendingApproval,
    Mounted,
    Denied,
    Superseded,
    Disposed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct SessionPluginView {
    pub plugin_id: String,
    pub rev: String,
    pub session_id: String,
    pub tenant_id: String,
    pub title: String,
    pub description: String,
    pub status: SessionPluginStatus,
    pub tools: Vec<String>,
    pub ui_slot: Option<SessionUiSlotSpec>,
    pub denial_reason: Option<String>,
    #[cfg_attr(
        test,
        ts(type = "import('./ClientSlotErrorSummaryDto').ClientSlotErrorSummaryDto | null")
    )]
    pub last_render_error: Option<ClientSlotErrorSummary>,
}

struct RevisionEntry {
    tenant_id: String,
    spec: Arc<ProposeSessionPluginInput>,
    status: SessionPluginStatus,
    denial_reason: Option<String>,
    last_render_error: Option<ClientSlotErrorSummary>,
    effects: Option<EffectStack>,
    wasm_host: Option<Arc<WasmPluginToolHost>>,
}

impl RevisionEntry {
    fn to_view(&self) -> SessionPluginView {
        SessionPluginView {
            plugin_id: self.spec.plugin_id.clone(),
            rev: self.spec.rev.clone(),
            session_id: self.spec.session_id.clone(),
            tenant_id: self.tenant_id.clone(),
            title: self.spec.title.clone(),
            description: self.spec.description.clone(),
            status: self.status.clone(),
            tools: self.spec.tools.iter().map(|t| t.name.clone()).collect(),
            ui_slot: self.spec.ui_slot.clone(),
            denial_reason: self.denial_reason.clone(),
            last_render_error: self.last_render_error.clone(),
        }
    }
}

#[derive(Default)]
struct SessionState {
    revisions: Vec<RevisionEntry>,
    pending_render_errors: Vec<ClientSlotErrorSummary>,
    lifecycle_effects: Option<Arc<EffectStack>>,
}

/// Manages session-scoped dual-plane dynamic plugins with strict revision
/// immutability, user approval gating, render-error feedback, and teardown.
pub struct SessionDynamicPluginManager {
    sessions: RwLock<BTreeMap<(String, String), SessionState>>,
}

impl SessionDynamicPluginManager {
    pub fn new(_profile_dir: &Path) -> Self {
        Self {
            sessions: RwLock::new(BTreeMap::new()),
        }
    }

    pub async fn propose(
        self: &Arc<Self>,
        kernel: &HostKernel,
        tenant_id: &str,
        input: ProposeSessionPluginInput,
    ) -> Result<SessionPluginView, String> {
        validate_ident("plugin_id", &input.plugin_id)?;
        validate_ident("rev", &input.rev)?;
        let scope = ScopePath::for_session(tenant_id, &input.session_id);
        if !matches!(scope, ScopePath::Session { .. }) {
            return Err("session plugin requires a tenant and session".into());
        }
        scope.validate()?;
        if input.backend_js.is_none() && input.ui_slot.is_none() {
            return Err("session plugin must declare backend_js, ui_slot, or both".to_string());
        }
        if input
            .ui_slot
            .as_ref()
            .is_some_and(|s| agistack_runtime::manifest::is_sidebar_slot(&s.slot))
        {
            return Err("sidebar slots require an installed plugin with UI grants".into());
        }

        let key = (tenant_id.to_string(), input.session_id.clone());
        let view = {
            let mut guard = self
                .sessions
                .write()
                .map_err(|_| "session plugin lock poisoned".to_string())?;
            let state = guard.entry(key.clone()).or_default();
            if state
                .revisions
                .iter()
                .any(|r| r.spec.plugin_id == input.plugin_id && r.spec.rev == input.rev)
            {
                return Err(format!(
                    "revision '{}@{}' already exists in session '{}' (revisions are immutable; submit a new rev)",
                    input.plugin_id, input.rev, input.session_id
                ));
            }
            let entry = RevisionEntry {
                tenant_id: tenant_id.to_string(),
                spec: Arc::new(input),
                status: SessionPluginStatus::PendingApproval,
                denial_reason: None,
                last_render_error: None,
                effects: None,
                wasm_host: None,
            };
            let view = entry.to_view();
            state.revisions.push(entry);
            state.lifecycle_effects.get_or_insert_with(|| {
                let effects = Arc::new(EffectStack::new());
                let generation = Arc::downgrade(&effects);
                let manager = Arc::downgrade(self);
                let host = kernel.clone();
                kernel.events().subscribe(
                    "host",
                    "agent.session.deleted",
                    tenant_id,
                    Arc::new(move |env| {
                        let manager = manager.clone();
                        let generation = generation.clone();
                        let kernel = host.clone();
                        let (tenant, session) = key.clone();
                        Box::pin(async move {
                            if !is_agent_runtime_source(&kernel, &env.source_plugin)
                                || env.tenant_id != tenant
                                || env.payload.get("tenant_id").and_then(Value::as_str)
                                    != Some(&tenant)
                                || env.payload.get("session_id").and_then(Value::as_str)
                                    != Some(&session)
                            {
                                return;
                            }
                            if let (Some(manager), Some(current)) =
                                (manager.upgrade(), generation.upgrade())
                            {
                                manager
                                    .dispose_current(&kernel, &tenant, &session, Some(&current))
                                    .await;
                            }
                        })
                    }),
                    &effects,
                );
                effects
            });
            view
        };

        publish_host_event(
            kernel,
            tenant_id,
            TOPIC_HOST_SESSION_PLUGIN_PROPOSED,
            serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
        )
        .await;
        Ok(view)
    }

    pub async fn approve(
        &self,
        kernel: &HostKernel,
        ptc: &Arc<dyn WasmJsExecutorPort>,
        tenant_id: &str,
        session_id: &str,
        plugin_id: &str,
        rev: &str,
    ) -> Result<SessionPluginView, String> {
        let key = (tenant_id.to_string(), session_id.to_string());
        let spec = {
            let guard = self
                .sessions
                .read()
                .map_err(|_| "session plugin lock poisoned".to_string())?;
            let state = guard
                .get(&key)
                .ok_or_else(|| format!("no dynamic plugins in session '{session_id}'"))?;
            let entry = state
                .revisions
                .iter()
                .find(|r| r.spec.plugin_id == plugin_id && r.spec.rev == rev)
                .ok_or_else(|| format!("revision '{plugin_id}@{rev}' not found"))?;
            if entry.status != SessionPluginStatus::PendingApproval {
                return Err(format!(
                    "revision '{plugin_id}@{rev}' is not pending approval (status: {:?})",
                    entry.status
                ));
            }
            entry.spec.clone()
        };

        let scope = ScopePath::for_session(tenant_id, session_id);
        let wasm_host = if spec.backend_js.is_some() {
            let revision = Arc::clone(&spec);
            let executor = Arc::clone(ptc);
            // Parse on a blocking worker without executing plugin code or holding session locks.
            Some(
                tokio::task::spawn_blocking(move || {
                    let js = revision
                        .backend_js
                        .as_deref()
                        .expect("backend checked above");
                    executor.validate_js_syntax(js).map_err(|e| e.to_string())?;
                    let runtime = PluginRuntimeSpec {
                        execution: None,
                        activation: None,
                        parallel: false,
                        kind: PluginRuntimeKind::WasmJs,
                        entry: None,
                        bytecode_entry: None,
                        tools: revision.tools.clone(),
                        limits: Default::default(),
                        allowed_host_tools: Vec::new(),
                        mcp_servers: Vec::new(),
                    };
                    WasmPluginToolHost::from_source(
                        revision.plugin_id.clone(),
                        js.to_owned(),
                        &runtime,
                        executor,
                        Arc::new(Volatile::new(json!({}))),
                    )
                    .map(Arc::new)
                })
                .await
                .map_err(|e| format!("session plugin validation failed: {e}"))??,
            )
        } else {
            None
        };

        let (view, retired, cleanup) = {
            let mut sessions = self
                .sessions
                .write()
                .map_err(|_| "session plugin lock poisoned")?;
            let state = sessions
                .get_mut(&key)
                .ok_or_else(|| format!("session '{session_id}' disappeared during approval"))?;
            // A concurrent denial, approval or disposal (including re-creation with the same
            // names) invalidates this decision. Only the original immutable proposal may commit.
            let target = state
                .revisions
                .iter()
                .position(|r| {
                    Arc::ptr_eq(&r.spec, &spec) && r.status == SessionPluginStatus::PendingApproval
                })
                .ok_or_else(|| {
                    format!("revision '{plugin_id}@{rev}' is no longer pending approval")
                })?;
            let previous = state.revisions.iter_mut().find(|r| {
                r.spec.plugin_id == plugin_id && r.status == SessionPluginStatus::Mounted
            });
            let prior = previous.as_ref().and_then(|r| r.effects.as_ref());
            let next = wasm_host.as_ref().filter(|_| !spec.tools.is_empty());
            let effects = next.map(|_| EffectStack::new());
            let cleanup = if prior.is_some() || next.is_some() {
                let batch = kernel
                    .defer_lifecycle(std::iter::empty())
                    .map_err(|e| e.to_string())?;
                // Registration is synchronous. A conflict discards the entire draft, including
                // the catalog and any handlers installed before the conflicting tool.
                batch
                    .view()
                    .run(async {
                        if let Some(old) = prior {
                            batch.retire_registrations(old).map_err(|e| e.to_string())?;
                        }
                        if let (Some(host), Some(effects)) = (next, &effects) {
                            mount_session_wasm_tools(kernel, &scope, effects, plugin_id, host)?;
                        }
                        Ok::<_, String>(())
                    })
                    .now_or_never()
                    .ok_or("session registration unexpectedly yielded")??;
                Some(batch.commit())
            } else {
                None
            };
            let retired = previous.and_then(|old| {
                old.status = SessionPluginStatus::Superseded;
                old.effects = None;
                old.wasm_host.take()
            });
            let entry = &mut state.revisions[target];
            entry.status = SessionPluginStatus::Mounted;
            entry.effects = effects;
            entry.wasm_host = wasm_host;
            (entry.to_view(), retired, cleanup)
        };
        if let Some(cleanup) = cleanup {
            cleanup.await;
        }
        if let Some(host) = retired {
            host.dispose().await;
        }

        publish_host_event(
            kernel,
            tenant_id,
            TOPIC_HOST_SESSION_PLUGIN_MOUNTED,
            serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
        )
        .await;
        Ok(view)
    }

    pub async fn deny(
        &self,
        kernel: &HostKernel,
        tenant_id: &str,
        session_id: &str,
        plugin_id: &str,
        rev: &str,
        reason: Option<String>,
    ) -> Result<SessionPluginView, String> {
        let key = (tenant_id.to_string(), session_id.to_string());
        let view = {
            let mut guard = self
                .sessions
                .write()
                .map_err(|_| "session plugin lock poisoned".to_string())?;
            let state = guard
                .get_mut(&key)
                .ok_or_else(|| format!("no dynamic plugins in session '{session_id}'"))?;
            let target = state
                .revisions
                .iter_mut()
                .find(|r| r.spec.plugin_id == plugin_id && r.spec.rev == rev)
                .ok_or_else(|| format!("revision '{plugin_id}@{rev}' not found"))?;
            if target.status != SessionPluginStatus::PendingApproval {
                return Err(format!(
                    "revision '{plugin_id}@{rev}' is not pending approval (status: {:?})",
                    target.status
                ));
            }
            target.status = SessionPluginStatus::Denied;
            target.denial_reason = reason.or_else(|| Some("user denied mount".to_string()));
            target.to_view()
        };

        publish_host_event(
            kernel,
            tenant_id,
            TOPIC_HOST_SESSION_PLUGIN_DENIED,
            serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
        )
        .await;
        Ok(view)
    }

    pub fn record_render_error(
        &self,
        tenant_id: &str,
        session_id: &str,
        error: ClientSlotErrorSummary,
    ) -> Result<(), String> {
        let key = (tenant_id.to_string(), session_id.to_string());
        let mut guard = self
            .sessions
            .write()
            .map_err(|_| "session plugin lock poisoned".to_string())?;
        let state = guard
            .get_mut(&key)
            .ok_or_else(|| "no dynamic plugins in this session".to_string())?;
        let entry = state
            .revisions
            .iter_mut()
            .find(|r| {
                r.status == SessionPluginStatus::Mounted
                    && error.session_id.as_deref() == Some(session_id)
                    && r.spec.plugin_id == error.plugin_id
                    && error.rev.as_deref() == Some(r.spec.rev.as_str())
                    && r.spec
                        .ui_slot
                        .as_ref()
                        .is_some_and(|ui| ui.slot == error.slot && ui.entry_id == error.entry_id)
            })
            .ok_or_else(|| "render error does not match a mounted session UI slot".to_string())?;
        entry.last_render_error = Some(error.clone());
        state.pending_render_errors.push(error);
        Ok(())
    }

    /// Drains unread render errors for `(tenant_id, session_id)` and formats them
    /// for injection into the next Agent turn via `prompt.assemble`.
    pub fn drain_prompt_feedback(&self, tenant_id: &str, session_id: &str) -> Option<String> {
        let key = (tenant_id.to_string(), session_id.to_string());
        let mut guard = self.sessions.write().ok()?;
        let state = guard.get_mut(&key)?;
        if state.pending_render_errors.is_empty() {
            return None;
        }
        let errors = std::mem::take(&mut state.pending_render_errors);
        let mut lines = vec![
            "Session dynamic plugin UI render errors (submit a new immutable rev to recover):"
                .to_string(),
        ];
        for err in errors {
            lines.push(format!(
                "- plugin={} rev={} slot={} entry={} error={}: {}",
                err.plugin_id,
                err.rev.as_deref().unwrap_or("unknown"),
                err.slot,
                err.entry_id,
                err.error_name,
                err.message
            ));
        }
        Some(lines.join("\n"))
    }

    pub fn list(&self, tenant_id: &str, session_id: &str) -> Vec<SessionPluginView> {
        let key = (tenant_id.to_string(), session_id.to_string());
        self.sessions
            .read()
            .ok()
            .and_then(|g| {
                g.get(&key)
                    .map(|s| s.revisions.iter().map(RevisionEntry::to_view).collect())
            })
            .unwrap_or_default()
    }

    pub async fn dispose_session(
        &self,
        kernel: &HostKernel,
        tenant_id: &str,
        session_id: &str,
    ) -> usize {
        self.dispose_current(kernel, tenant_id, session_id, None)
            .await
    }

    async fn dispose_current(
        &self,
        kernel: &HostKernel,
        tenant_id: &str,
        session_id: &str,
        generation: Option<&Arc<EffectStack>>,
    ) -> usize {
        let key = (tenant_id.to_string(), session_id.to_string());
        let state = {
            let Ok(mut sessions) = self.sessions.write() else {
                return 0;
            };
            if let Some(expected) = generation {
                if !sessions
                    .get(&key)
                    .and_then(|s| s.lifecycle_effects.as_ref())
                    .is_some_and(|active| Arc::ptr_eq(active, expected))
                {
                    return 0;
                }
            }
            let Some(state) = sessions.remove(&key) else {
                return 0;
            };
            // These stacks contain only synchronous event registrations. Revoke them before
            // another proposal can reuse the session name and tool topics.
            if let Some(effects) = &state.lifecycle_effects {
                effects.dispose_sync();
            }
            for entry in &state.revisions {
                if let Some(effects) = &entry.effects {
                    effects.dispose_sync();
                }
            }
            state
        };
        let count = state.revisions.len();
        for entry in state.revisions {
            if let Some(host) = entry.wasm_host {
                host.dispose().await;
            }
        }

        publish_host_event(
            kernel,
            tenant_id,
            TOPIC_HOST_SESSION_PLUGIN_DISPOSED,
            json!({
                "session_id": session_id,
                "tenant_id": tenant_id,
                "disposed_count": count,
            }),
        )
        .await;
        count
    }

    /// Registers a `prompt.assemble` interceptor so unread render error summaries
    /// are automatically delivered into the next Agent turn's context.
    pub fn register_prompt_feedback_interceptor(
        self: &Arc<Self>,
        kernel: &HostKernel,
        effects: &EffectStack,
    ) {
        let mgr = Arc::clone(self);
        let kernel_for_cb = kernel.clone();
        kernel.events().intercept(
            TOPIC_PROMPT_ASSEMBLE,
            50,
            Arc::new(move |env, next| {
                let mgr_inner = Arc::clone(&mgr);
                let kernel_inner = kernel_for_cb.clone();
                Box::pin(async move {
                    let Some(session_id) = feedback_session(&kernel_inner, &env) else {
                        return next(env).await;
                    };
                    let session_id = session_id.to_owned();
                    let tenant_id = env.tenant_id.clone();
                    let legacy = env.payload.get("phase").is_none();
                    // A failed downstream assembler must not consume pending feedback.
                    let mut result = next(env).await?;
                    let Some(payload) = result.as_object_mut() else {
                        return Ok(result);
                    };
                    let Some(note) = mgr_inner.drain_prompt_feedback(&tenant_id, &session_id)
                    else {
                        return Ok(result);
                    };
                    // Phased harness requests collect strings. Unphased callers use
                    // the original structured section contract.
                    let section = if legacy {
                        json!({"id": "session_dynamic_plugin_render_errors", "content": note})
                    } else {
                        Value::String(note)
                    };
                    if let Some(sections) =
                        payload.get_mut("sections").and_then(Value::as_array_mut)
                    {
                        sections.push(section);
                    } else {
                        payload.insert("sections".to_string(), Value::Array(vec![section]));
                    }
                    Ok(result)
                })
            }),
            effects,
        );
    }
}

fn is_agent_runtime_source(kernel: &HostKernel, source_plugin: &str) -> bool {
    let providers = kernel.providers_for_capability("capability:agent-runtime");
    if !providers.is_empty() {
        return providers.iter().any(|p| p == source_plugin);
    }
    kernel
        .events()
        .handler_owner(kernel.scope(), "agent.command.authorize")
        .as_deref()
        == Some(source_plugin)
        || source_plugin.ends_with(".agent-runtime")
}

fn feedback_session<'a>(kernel: &HostKernel, env: &'a EventEnvelope) -> Option<&'a str> {
    if !is_agent_runtime_source(kernel, &env.source_plugin)
        || env
            .payload
            .get("phase")
            .is_some_and(|p| p != "runtime_reminder")
    {
        return None;
    }
    let owner = env.user_id.strip_prefix("session:");
    let sid = env
        .payload
        .get("session_id")
        .and_then(Value::as_str)
        .or(owner)?;
    (env.caller_superadmin || (env.caller_auth_method == "session_tool" && owner == Some(sid)))
        .then_some(sid)
}

fn mount_session_wasm_tools(
    kernel: &HostKernel,
    scope: &ScopePath,
    effects: &EffectStack,
    plugin_id: &str,
    host: &Arc<WasmPluginToolHost>,
) -> Result<(), String> {
    let defs: Vec<Value> = host
        .tool_definitions_list()
        .into_iter()
        .map(|def| {
            json!({
                "plugin_id": plugin_id,
                "name": def.name,
                "description": def.description,
                "input_schema": def.input_schema,
                "read_only": def.read_only,
                "mutating": def.mutating,
                "elevated": def.elevated,
            })
        })
        .collect();

    if defs.is_empty() {
        return Ok(());
    }

    kernel.events().intercept_in(
        scope,
        TOPIC_TOOLS_CATALOG,
        60,
        Arc::new(move |mut env, next| {
            let defs_inner = defs.clone();
            Box::pin(async move {
                if let Some(arr) = env.payload.get_mut("tools").and_then(Value::as_array_mut) {
                    arr.extend(defs_inner);
                }
                next(env).await
            })
        }),
        effects,
    );

    for tool in host.tool_definitions_list() {
        let topic = format!("tools.invoke.{}", tool.name);
        let tname = tool.name.clone();
        let host_clone = Arc::clone(host);
        kernel
            .events()
            .handle_in(
                scope,
                plugin_id,
                topic,
                Arc::new(move |env| {
                    let h = Arc::clone(&host_clone);
                    let tn = tname.clone();
                    Box::pin(async move {
                        let raw = env
                            .payload
                            .get("arguments")
                            .or_else(|| env.payload.get("args"))
                            .map(Value::to_string)
                            .unwrap_or_else(|| "{}".into());
                        let out = h
                            .call_tool_with_principal(&tn, &raw, env.to_principal())
                            .await?;
                        Ok(json!({ "output": out }))
                    })
                }),
                effects,
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn publish_host_event(kernel: &HostKernel, tenant_id: &str, topic: &str, payload: Value) {
    let mut principal = PrincipalContext::system();
    principal.tenant_id = tenant_id.to_string();
    let _ = kernel
        .events()
        .publish(EventEnvelope::new(topic, "host", &principal, payload))
        .await;
}

fn validate_ident(field: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!("invalid {field} '{value}'"));
    }
    Ok(())
}
