//! EventBus Request/Reply handlers (`agent.*`) for `agistack.agent-runtime`
//! with strict persistent multi-tenant session ownership enforcement.

use std::sync::Arc;

use agistack_contracts::{
    format_turn_end_reason, ServerWireFrame, SessionEventDto, SessionSnapshotDto,
};
use agistack_core::agent::subagent::SubagentMode;
use agistack_harness::event_contracts::{
    TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_AUDIT_RECORD, TOPIC_AGENT_CMD_APPROVAL,
    TOPIC_AGENT_CMD_APPROVALS_LIST, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_CANCEL,
    TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_SNAPSHOT, TOPIC_AGENT_CMD_STEER,
    TOPIC_AGENT_SESSION_DISTILL, TOPIC_AGENT_SESSION_EVENTS, TOPIC_AGENT_SUBAGENT_CANCEL,
    TOPIC_AGENT_SUBAGENT_LIST, TOPIC_AGENT_SUBAGENT_SPAWN, TOPIC_AGENT_SUBAGENT_WAIT,
    TOPIC_AGENT_TELEMETRY_SUMMARY,
};
use agistack_harness::{AuditRecordInput, SubagentSpawnRequest};
use agistack_runtime::{RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};

use super::agent_runtime::{events, parse_approval_decision, AgentRuntimePlugin};
use super::agent_runtime_auth::{
    authorize_existing_session, ensure_or_authorize_session, map_tenant_write_runtime_error,
    normalize_tenant_id,
};

impl AgentRuntimePlugin {
    pub(super) fn register_event_handlers(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.register_targets(host)?;
        let register = |topic: &str, next| self.operations.register_event(host, topic, next);
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_CMD_AUTHORIZE,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let create_if_missing = env
                            .payload
                            .get("create_if_missing")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let owner = if create_if_missing {
                            ensure_or_authorize_session(
                                &rt,
                                sid,
                                &env.tenant_id,
                                env.caller_superadmin,
                                events::private_caller(&env),
                            )
                            .await
                            .map_err(|e| e.into_runtime_error())?
                        } else {
                            authorize_existing_session(
                                &rt,
                                sid,
                                &env.tenant_id,
                                env.caller_superadmin,
                                events::private_caller(&env),
                            )
                            .await
                            .map_err(|e| e.into_runtime_error())?
                        };
                        let mut answer = json!({ "session_id":sid,"tenant_id":owner });
                        if env.payload["include_workspace"] == true {
                            let pinned = rt
                                .pinned_workspace_root(sid, &owner)
                                .await
                                .map_err(|e| RuntimeError::Other(e.to_string()))?;
                            answer["workspace_root"] = json!(pinned);
                        }
                        Ok(answer)
                    })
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
                        let authorized = || {
                            scoped
                                .check_principal_permission(
                                    &env.to_principal(),
                                    "agistack.agent-runtime:write",
                                )
                                .is_ok()
                        };
                        let fence = super::agent_runtime::live_input::run_fence(
                            &rt,
                            &env,
                            sid,
                            &authorized,
                        )
                        .await?;
                        let res = rt
                            .send_operation_for_tenant(
                                sid,
                                &owner_tenant,
                                msg,
                                preset,
                                &attachments,
                                fence,
                            )
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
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
            register(
                TOPIC_AGENT_CMD_STEER,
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
                        let msg = env
                            .payload
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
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
            register(
                TOPIC_AGENT_CMD_CANCEL,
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
                        let approvals = rt.list_pending_approvals(sid);
                        Ok(json!({ "session_id": sid, "approvals": approvals }))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_SUBAGENT_SPAWN,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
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
                        let outcome = rt
                            .spawn_subagent_managed(req, Some(&parent_tenant))
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        serde_json::to_value(&outcome)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_SUBAGENT_LIST,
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
                        let subagents = rt.list_subagents_for_tenant(sid, Some(&owner_tenant));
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
                        let settled = rt
                            .wait_subagent_for_tenant(
                                sid,
                                target,
                                active_cancel.as_ref(),
                                Some(&owner_tenant),
                            )
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        serde_json::to_value(&settled)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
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
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_TELEMETRY_SUMMARY,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let summary = if env.caller_superadmin {
                            rt.telemetry_summary().await
                        } else {
                            let caller_tenant = normalize_tenant_id(&env.tenant_id);
                            rt.telemetry_summary_for_tenant(&caller_tenant).await
                        }
                        .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        serde_json::to_value(&summary)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_SESSION_EVENTS,
                Arc::new(move |env| {
                    let rt = Arc::clone(&h);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let private = events::private_caller(&env).is_some();
                        authorize_existing_session(
                            &rt,
                            sid,
                            &env.tenant_id,
                            env.caller_superadmin,
                            events::private_caller(&env),
                        )
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                        let after_seq = env.payload.get("after_seq").and_then(Value::as_u64);
                        let wire_dtos = env
                            .payload
                            .get("wire_dtos")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let events = if let Some(after) = after_seq {
                            match after.checked_add(1) {
                                Some(start) => rt
                                    .load_events_range(sid, start, None)
                                    .await
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?,
                                None => Vec::new(),
                            }
                        } else {
                            rt.load_session(sid)
                                .await
                                .map_err(|e| RuntimeError::Other(e.to_string()))?
                                .events()
                                .to_vec()
                        };
                        if private {
                            return Ok(
                                json!({"session_id":sid, "events":events, "pending_approvals":rt.list_pending_approvals(sid)}),
                            );
                        }
                        if wire_dtos {
                            let dtos: Vec<SessionEventDto> =
                                events.iter().map(SessionEventDto::from).collect();
                            Ok(json!({ "session_id": sid, "events": dtos }))
                        } else {
                            Ok(json!({ "session_id": sid, "events": events }))
                        }
                    })
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            register(
                TOPIC_AGENT_SESSION_DISTILL,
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
                        let outcome = rt
                            .distill_session_memory_for_tenant(sid, &owner_tenant)
                            .await
                            .map_err(|e| map_tenant_write_runtime_error(&e))?;
                        serde_json::to_value(&outcome)
                            .map_err(|e| RuntimeError::Other(e.to_string()))
                    })
                }),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "subagent_event_fencing_tests.rs"]
mod subagent_event_fencing_tests;
