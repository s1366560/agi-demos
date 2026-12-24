//! EventBus Request/Reply handlers (`agent.*`) for `agistack.agent-runtime`
//! with strict persistent multi-tenant session ownership enforcement.

use std::sync::Arc;

use agistack_contracts::{format_turn_end_reason, ServerWireFrame, SessionSnapshotDto};
use agistack_core::agent::subagent::SubagentMode;
use agistack_harness::event_contracts::{
    TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_AUDIT_RECORD, TOPIC_AGENT_CMD_APPROVAL,
    TOPIC_AGENT_CMD_APPROVALS_LIST, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_CANCEL,
    TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_SNAPSHOT, TOPIC_AGENT_CMD_STEER,
    TOPIC_AGENT_SUBAGENT_CANCEL, TOPIC_AGENT_SUBAGENT_LIST, TOPIC_AGENT_SUBAGENT_SPAWN,
    TOPIC_AGENT_SUBAGENT_WAIT,
};
use agistack_harness::{AuditRecordInput, SubagentSpawnRequest};
use agistack_plugin_sdk::native::{RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};

use super::auth::{
    authorize_existing_session, ensure_or_authorize_session, map_tenant_write_runtime_error,
    normalize_tenant_id,
};
use super::{events, parse_approval_decision, AgentRuntimePlugin};

mod authorize;
mod overrides;
#[cfg(test)]
mod overrides_tests;

// Return the existing child reference before the default five-second guest
// deadline. This budget only limits waiting for a reply, never child runtime.
const CHILD_REPLY: std::time::Duration = std::time::Duration::from_secs(3);

impl AgentRuntimePlugin {
    pub(super) fn register_event_handlers(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.register_targets(host)?;
        self.register_plugin_event(host)?;
        let register = |topic: &str, next| self.operations.register_event(host, topic, next);
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_CMD_AUTHORIZE,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(authorize::authorize(rt, env))
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_CMD_SNAPSHOT,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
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
            let scoped = host.clone();
            register(
                TOPIC_AGENT_CMD_SEND,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    let scoped = scoped.clone();
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let require_existing = env
                            .payload
                            .get("require_existing")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let owner_tenant = if require_existing {
                            authorize_existing_session(
                                &rt,
                                sid,
                                &env.tenant_id,
                                env.caller_superadmin,
                                events::private_caller(&env),
                            )
                            .await
                            .map_err(|e| e.into_runtime_error())?
                        } else {
                            ensure_or_authorize_session(
                                &rt,
                                sid,
                                &env.tenant_id,
                                env.caller_superadmin,
                                events::private_caller(&env),
                            )
                            .await
                            .map_err(|e| e.into_runtime_error())?
                        };
                        let msg = env
                            .payload
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let preset = env.payload.get("preset_id").and_then(Value::as_str);
                        let mut attachments: Vec<String> = env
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
                        let parsed = overrides::parse_send_overrides(&env.payload)?;
                        scoped.require_capability(&owner_tenant, "llm:use")?;
                        if !env
                            .payload
                            .get("bypass_execution_router")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                        {
                            if let Some(mut delegated) = super::execution_router::bail_dispatch(
                                &scoped,
                                &env.to_principal(),
                                super::execution_router::BailDispatchInput {
                                    session_id: sid,
                                    tenant_id: &owner_tenant,
                                    message: msg,
                                    preset_id: preset,
                                    attachment_ids: &attachments,
                                    has_overrides: !parsed.overrides.is_empty(),
                                    has_inline_attachments: !parsed.inline_attachments.is_empty(),
                                },
                            )
                            .await?
                            {
                                if let Some(map) = delegated.as_object_mut() {
                                    map.remove("retry_without_effect");
                                    map.remove("effect_unconfirmed");
                                }
                                return Ok(delegated);
                            }
                        }
                        let authorized = || {
                            scoped.require_capability(&owner_tenant, "llm:use").is_ok()
                                && scoped
                                    .check_principal_permission(
                                        &env.to_principal(),
                                        "agistack.agent-runtime:write",
                                    )
                                    .is_ok()
                        };
                        let fence =
                            super::live_input::run_fence(&rt, &env, sid, &authorized).await?;
                        scoped.require_capability(&owner_tenant, "llm:use")?;
                        overrides::ingest_inline_attachments(
                            &rt,
                            sid,
                            &owner_tenant,
                            events::private_caller(&env),
                            &parsed.inline_attachments,
                            &mut attachments,
                        )
                        .await?;
                        let res = rt
                            .send_operation_for_tenant_with_overrides(
                                sid,
                                &owner_tenant,
                                msg,
                                agistack_harness::SendOperationOptions {
                                    preset_id: preset,
                                    attachment_ids: &attachments,
                                    operation: fence,
                                    overrides: parsed.overrides,
                                },
                            )
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        let mut reply = json!({
                            "session_id": sid,
                            "turn": res.turn,
                            "steps_executed": res.steps_executed,
                            "reason": format_turn_end_reason(res.reason),
                            "final_text": res.final_text,
                        });
                        if reply["reason"] == "awaiting_human" {
                            effects::pause_code(&rt, sid, res.turn, &mut reply).await;
                        }
                        if matches!(
                            env.source_plugin.as_str(),
                            "agistack.workflows" | "agistack.orchestration"
                        ) && (reply["reason"] != "completed"
                            || env.payload["occurrence_id"].is_string())
                        {
                            if let Ok(events) = rt.load_events_range(sid, 0, None).await {
                                record_turn_effects(&mut reply, res.turn, &events);
                            }
                        }
                        Ok(reply)
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let scoped = host.clone();
            register(
                TOPIC_AGENT_CMD_STEER,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    let scoped = scoped.clone();
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let owner_tenant = authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                        let msg = env
                            .payload
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !env
                            .payload
                            .get("bypass_execution_router")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                        {
                            if let Some(delegated) = super::execution_router::bail_control(
                                &scoped,
                                &env.to_principal(),
                                "steer",
                                sid,
                                &owner_tenant,
                                Some(msg),
                            )
                            .await?
                            {
                                return Ok(delegated);
                            }
                        }
                        rt.steer_message_for_tenant(sid, &owner_tenant, msg)
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        Ok(json!({ "ok": true }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let scoped = host.clone();
            register(
                TOPIC_AGENT_CMD_CANCEL,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    let scoped = scoped.clone();
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let owner_tenant = authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                        if !env
                            .payload
                            .get("bypass_execution_router")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                        {
                            if let Some(delegated) = super::execution_router::bail_control(
                                &scoped,
                                &env.to_principal(),
                                "cancel",
                                sid,
                                &owner_tenant,
                                None,
                            )
                            .await?
                            {
                                return Ok(delegated);
                            }
                        }
                        let cancelled = rt.cancel_session_for_tenant(sid, &owner_tenant).await;
                        if events::private_caller(&env).is_some() {
                            rt.approvals().clear_pending(sid);
                        }
                        Ok(json!({ "cancelled": cancelled }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_CMD_APPROVAL,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let owner_tenant = authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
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
                            .resolve_approval_for_tenant(sid, &owner_tenant, call_id, decision)
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        let mut reply = json!({
                            "session_id": sid,
                            "turn": res.turn,
                            "reason": format_turn_end_reason(res.reason),
                            "final_text": res.final_text,
                        });
                        if reply["reason"] == "awaiting_human" {
                            effects::pause_code(&rt, sid, res.turn, &mut reply).await;
                        }
                        Ok(reply)
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_CMD_APPROVALS_LIST,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                        let approvals = rt.list_pending_approvals_durable(sid).await;
                        Ok(json!({ "session_id": sid, "approvals": approvals }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let provider = host.clone();
            register(
                TOPIC_AGENT_SUBAGENT_SPAWN,
                Arc::new(move |env| {
                    let provider = provider.clone();
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let until = tokio::time::Instant::now() + CHILD_REPLY;
                        let parent = env
                            .payload
                            .get("parent_session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let parent_tenant = authorize_existing_session(
                            &rt,
                            parent,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                        let prompt = env
                            .payload
                            .get("prompt")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let preset = env
                            .payload
                            .get("preset_id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let role = env
                            .payload
                            .get("role")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let external_backend = env
                            .payload
                            .get("external_backend")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let mode = match env.payload.get("mode").and_then(Value::as_str) {
                            Some("spawn") => SubagentMode::Spawn,
                            Some("external") => SubagentMode::External,
                            _ if external_backend
                                .as_deref()
                                .is_some_and(|b| !b.trim().is_empty()) =>
                            {
                                SubagentMode::External
                            }
                            _ => SubagentMode::Fork,
                        };
                        let wait = env
                            .payload
                            .get("wait")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        let allowed_tools: Vec<String> = env
                            .payload
                            .get("allowed_tools")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let max_steps = env
                            .payload
                            .get("max_steps")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                        let writable_scopes: Vec<String> = env
                            .payload
                            .get("writable_scopes")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let parent_depth =
                            rt.subagent_depth_for_tenant(parent, Some(&parent_tenant));
                        let parent_cancel = rt
                            .active_cancel_token_for_tenant(parent, &parent_tenant)
                            .await;
                        let req = SubagentSpawnRequest {
                            parent_session_id: parent.to_string(),
                            prompt: prompt.to_string(),
                            preset_id: preset,
                            role,
                            mode,
                            external_backend,
                            wait,
                            allowed_tools,
                            max_steps,
                            writable_scopes,
                            next_depth: parent_depth.saturating_add(1),
                            parent_cancel,
                        };
                        provider.require_capability(&parent_tenant, "llm:use")?;
                        let outcome = rt
                            .spawn_subagent_until(req, &parent_tenant, until)
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        let mut result = serde_json::to_value(&outcome)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        result["operation_id"] = json!(outcome.child_session_id);
                        Ok(result)
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let api = host.clone();
            register(
                TOPIC_AGENT_SUBAGENT_LIST,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    let api = api.clone();
                    Box::pin(async move {
                        let authorize = || {
                            api.check_principal_permission(
                                &env.to_principal(),
                                "agistack.agent-runtime:read",
                            )
                        };
                        authorize()?;
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let owner_tenant = authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                        let subagents = rt
                            .list_subagents_durable_with_pauses(sid, Some(&owner_tenant))
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        authorize()?;
                        Ok(json!({ "subagents": subagents }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_SUBAGENT_WAIT,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let until = tokio::time::Instant::now() + CHILD_REPLY;
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let owner_tenant = authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                        let target = env
                            .payload
                            .get("target")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let active_cancel =
                            rt.active_cancel_token_for_tenant(sid, &owner_tenant).await;
                        let watch = rt.wait_subagent_for_tenant(
                            sid,
                            target,
                            active_cancel.as_ref(),
                            Some(&owner_tenant),
                        );
                        let settled = match tokio::time::timeout_at(until, watch).await {
                            Ok(result) => result.map_err(|e| map_tenant_write_runtime_error(&e))?,
                            Err(_) => return Ok(json!({"status":"pending","target":target})),
                        };
                        Ok(settled.tool_result())
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_SUBAGENT_CANCEL,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let owner_tenant = authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                        let target = env
                            .payload
                            .get("target")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let cancelled = rt
                            .cancel_subagent_for_tenant(sid, target, Some(&owner_tenant))
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        Ok(json!({ "cancelled": cancelled }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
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
            register(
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
                        let tenant = normalize_tenant_id(&env.tenant_id);
                        let visible: std::collections::BTreeSet<_> = rt
                            .list_session_headers()
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?
                            .into_iter()
                            .filter(|h| {
                                h.visibility.is_public()
                                    && (env.caller_superadmin
                                        || normalize_tenant_id(&h.tenant_id) == tenant)
                            })
                            .map(|h| h.session_id)
                            .collect();
                        let list: Vec<_> = rt
                            .audit()
                            .list(kind, None, usize::MAX)
                            .into_iter()
                            .filter(|entry| {
                                entry
                                    .session_id
                                    .as_ref()
                                    .map_or(env.caller_superadmin, |sid| visible.contains(sid))
                            })
                            .take(limit)
                            .collect();
                        serde_json::to_value(&list).map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        self.register_telemetry_and_session_commands(host)?;
        Ok(())
    }
}

#[path = "commands_session.rs"]
mod session_cmds;

#[path = "commands_effects.rs"]
mod effects;
use effects::record_turn_effects;
