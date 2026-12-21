//! Telemetry, session event log, and memory distillation EventBus handlers for `agistack.agent-runtime`.

use std::sync::Arc;

use agistack_contracts::SessionEventDto;
use agistack_harness::event_contracts::{
    TOPIC_AGENT_SESSION_DISTILL, TOPIC_AGENT_SESSION_EVENTS, TOPIC_AGENT_TELEMETRY_SUMMARY,
};
use agistack_plugin_sdk::native::{RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};

use super::super::auth::{
    authorize_existing_session, map_tenant_write_runtime_error, normalize_tenant_id,
};
use super::super::{events, AgentRuntimePlugin};

impl AgentRuntimePlugin {
    pub(super) fn register_telemetry_and_session_commands(
        &self,
        host: &ScopedHostApi,
    ) -> RuntimeResult<()> {
        let register = |topic: &str, next| self.operations.register_event(host, topic, next);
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
                            let pending = rt.list_pending_approvals_durable(sid).await;
                            return Ok(
                                json!({"session_id":sid, "events":events, "pending_approvals":pending}),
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
            let provider = host.clone();
            register(
                TOPIC_AGENT_SESSION_DISTILL,
                Arc::new(move |env| {
                    let provider = provider.clone();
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
                        provider.require_capability(&owner_tenant, "llm:use")?;
                        let plan = env
                            .payload
                            .get("distill_plan")
                            .filter(|_| env.source_plugin == "agistack.memory-graph")
                            .cloned()
                            .map(serde_json::from_value)
                            .transpose()
                            .map_err(|_| RuntimeError::Other("invalid distillation policy".into()))?
                            .unwrap_or_default();
                        let outcome = rt
                            .distill_session_memory_with_plan(sid, &owner_tenant, plan)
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
