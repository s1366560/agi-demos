//! An authenticated service command uses the same durable reservation and
//! reconciliation as interactive messages, in its own sender namespace.
use super::{error, Command, OperationReceipt, Operations, Status, Store, Uuid};
use agistack_harness::event_contracts::TOPIC_AGENT_CMD_SEND;
use agistack_plugin_sdk::native::{EventEnvelope, RuntimeResult};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) fn trusted(env: &EventEnvelope) -> bool {
    env.topic == TOPIC_AGENT_CMD_SEND
        && env.source_plugin == "agistack.orchestration"
        && !env.caller_superadmin
        && env.caller_role == "member"
        && env.caller_auth_method == "schedule"
        && env.user_id == "scheduler"
        && !env.tenant_id.trim().is_empty()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    session_id: String,
    operation_id: String,
    current_operation_id: Option<String>,
    require_existing: bool,
    session_created_at_ms: Option<u64>,
    message: Option<String>,
    #[serde(default)]
    query_only: bool,
    supervision: Option<agistack_contracts::recovery::AgentSupervisionRequest>,
}

fn parse(payload: &Value) -> RuntimeResult<Input> {
    let invalid = || error("INVALID_OPERATION");
    let input: Input = serde_json::from_value(payload.clone()).map_err(|_| invalid())?;
    let generated = |s: &str, prefix: &str| {
        s.strip_prefix(prefix)
            .is_some_and(|v| Uuid::parse_str(v).is_ok_and(|id| id.to_string() == v))
    };
    if !generated(&input.operation_id, "sched-")
        || (input.require_existing != input.session_created_at_ms.is_some())
        || (!input.require_existing && !generated(&input.session_id, "sched-sched-"))
        || agistack_agent_runtime_contracts::validate_session_id(&input.session_id).is_err()
        || input.query_only == input.message.is_some()
        || (!input.query_only && input.supervision.is_some())
        || input.message.as_ref().is_some_and(|m| m.trim().is_empty())
    {
        return Err(invalid());
    }
    Ok(input)
}

impl Operations {
    pub(super) async fn schedule_message(
        &self,
        env: &EventEnvelope,
        store: Store,
    ) -> RuntimeResult<Value> {
        let input = parse(&env.payload)?;
        if !store.authorized() {
            return Err(error("INVALID_OPERATION"));
        }
        let sid = &input.session_id;
        let id = &input.operation_id;
        if input.query_only {
            // A tenant-wide reminder creates its own session only on dispatch.
            // No lookup, including one after deletion, may recreate a session.
            if store.lookup(id).await?.is_none() {
                let mut receipt = OperationReceipt::new(id, Status::NotFound);
                receipt.session_id = Some(sid.clone());
                return Ok(json!(receipt));
            }
            let receipt = self
                .automation_receipt(
                    &store,
                    sid,
                    (id, input.current_operation_id.as_deref()),
                    input.supervision,
                    None,
                    None,
                )
                .await?;
            if receipt["status"] == "not_found" {
                return Err(error("STALE_OPERATION"));
            }
            return Ok(receipt);
        }
        let cmd = Command::SendMessage {
            session_id: input.session_id,
            operation_id: Some(input.operation_id),
            message: input.message.ok_or_else(|| error("INVALID_OPERATION"))?,
            preset_id: None,
            attachment_ids: vec![],
        };
        Ok(json!(
            self.submit_scoped(store, cmd, None, input.session_created_at_ms, None)
                .await?
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_plugin_sdk::native::PrincipalContext;
    #[test]
    fn service_actor_requires_exact_sender_topic_and_role() {
        let mut p = PrincipalContext::anonymous("acme");
        p.role = "member".into();
        p.auth_method = "schedule".into();
        p.user_id = "scheduler".into();
        let e = EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.orchestration",
            &p,
            json!({}),
        );
        assert!(trusted(&e));
        for mutate in [
            (|e: &mut EventEnvelope| e.source_plugin = "fake".into()) as fn(&mut EventEnvelope),
            |e| e.caller_role = "admin".into(),
            |e| e.caller_auth_method = "event_bus".into(),
            |e| e.caller_superadmin = true,
            |e| e.topic = "agent.command.cancel".into(),
            |e| e.user_id = "someone".into(),
            |e| e.tenant_id.clear(),
        ] {
            let mut env = e.clone();
            mutate(&mut env);
            assert!(!trusted(&env));
        }
    }
    #[test]
    fn service_cannot_create_arbitrary_sessions_or_attach_user_data() {
        let mut input = json!({"session_id":"other","operation_id":format!("sched-{}",Uuid::new_v4()),"require_existing":false,"message":"x"});
        assert!(parse(&input).is_err());
        input["require_existing"] = json!(true);
        input["session_created_at_ms"] = json!(123);
        assert!(parse(&input).is_ok());
        input["attachment_ids"] = json!(["secret"]);
        assert!(parse(&input).is_err());
    }
}
