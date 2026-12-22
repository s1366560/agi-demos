//! The durable reservation precedes routing. Only a router's explicit
//! decline authorizes a local dispatch. Never infer a remote result from
//! this host's session history, even when an acknowledgement is missing.
use super::{
    valid_operation_id, Command, FailureDomain, FailureInfo, OperationReceipt, Record,
    RuntimeResult, Status, Store,
};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_EXECUTION_CONTROL, TOPIC_AGENT_EXECUTION_DISPATCH,
};
use serde_json::{json, Value};

/// An answer may be returned directly to the calling workflow. It never enters
/// the operation journal, public receipt, or another request's state.
#[derive(Default)]
pub(super) struct FinalText {
    dispatch: Option<(String, String, String)>,
}

impl FinalText {
    pub(super) async fn resolve(self, store: &Store, record: &Record) -> RuntimeResult<String> {
        let stale = || super::error("STALE_OPERATION");
        let receipt = &record.receipt;
        let task = receipt.task_id.as_deref().ok_or_else(stale)?;
        if !record.remote || receipt.status != Status::Completed || !store.authorized() {
            return Err(stale());
        }
        if let Some((attempt, id, text)) = self.dispatch {
            return (attempt == record.attempt && id == task)
                .then_some(text)
                .ok_or_else(stale);
        }
        let answer = read_remote(store, record, true).await.ok_or_else(stale)?;
        if answer["reason"] != "completed" {
            return Err(stale());
        }
        answer["final_text"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(stale)
    }
}

pub(super) async fn dispatch(
    store: &Store,
    cmd: &Command,
    record: &mut Record,
    output: Option<&mut FinalText>,
) -> Option<Status> {
    let Command::SendMessage {
        session_id,
        message,
        preset_id,
        attachment_ids,
        ..
    } = cmd
    else {
        return None;
    };
    if super::super::execution_router::local_only(&store.host) {
        return None;
    }
    let receipt = &mut record.receipt;
    let id = &receipt.operation_id;
    let response = store
        .host
        .events_bail(
            &store.principal,
            TOPIC_AGENT_EXECUTION_DISPATCH,
            json!({
                "session_id": session_id,
                "operation_id": id,
                "tenant_id": record.session_owner,
                "message": message,
                "preset_id": preset_id,
                "attachment_ids": attachment_ids,
            }),
        )
        .await;
    let response = match response {
        Ok(None) => return None,
        Ok(Some(value))
            if value["operation_id"].as_str() == Some(id.as_str())
                && value["session_id"].as_str() == Some(session_id.as_str()) =>
        {
            value
        }
        _ => serde_json::Value::Null,
    };
    record.remote = true;
    receipt.message_id = None;
    receipt.task_id = response["task"]["task_id"]
        .as_str()
        .filter(|task| valid_operation_id(task))
        .map(str::to_owned);
    let status = outcome(receipt, response["reason"].as_str());
    if status == Status::Completed {
        if let (Some(output), Some(task), Some(text)) =
            (output, &receipt.task_id, response["final_text"].as_str())
        {
            output.dispatch = Some((record.attempt.clone(), task.clone(), text.to_owned()));
        }
    }
    Some(status)
}

fn outcome(receipt: &mut OperationReceipt, reason: Option<&str>) -> Status {
    receipt.failure = None;
    let id = &receipt.operation_id;
    let failure =
        |code: &str| Some(FailureInfo::new(FailureDomain::Coordination, code).operation(id));
    match reason {
        Some("completed") => Status::Completed,
        Some("accepted") if receipt.task_id.is_some() => Status::Accepted,
        Some(reason @ ("supervisor_unavailable" | "loop_paused" | "awaiting_human"))
            if receipt.task_id.is_some() =>
        {
            receipt.failure = failure(&format!("REMOTE_{}", reason.to_ascii_uppercase()));
            Status::AwaitingUser
        }
        Some("aborted") => Status::Cancelled,
        Some("error") => {
            receipt.failure = failure("REMOTE_EXECUTION_FAILED");
            Status::Failed
        }
        _ => {
            receipt.failure = failure("REMOTE_OUTCOME_UNCONFIRMED");
            Status::Unknown
        }
    }
}

async fn read_remote(store: &Store, record: &Record, include_text: bool) -> Option<Value> {
    let receipt = &record.receipt;
    if !store.authorized() || super::super::execution_router::local_only(&store.host) {
        return None;
    }
    let mut command = json!({
        "action":"query_operation",
        "tenant_id":record.session_owner,
        "session_id":receipt.session_id.as_deref()?,
        "operation_id":receipt.operation_id,
        "task_id":receipt.task_id.as_deref()?,
    });
    if include_text {
        command["include_final_text"] = json!(true);
    }
    let response = store
        .host
        .events_bail(&store.principal, TOPIC_AGENT_EXECUTION_CONTROL, command)
        .await
        .ok()??;
    (response["session_id"].as_str() == receipt.session_id.as_deref()
        && response["operation_id"] == receipt.operation_id
        && response["task"]["task_id"].as_str() == receipt.task_id.as_deref()
        && store.authorized())
    .then_some(response)
}

pub(super) async fn query(store: &Store, mut record: Record) -> RuntimeResult<OperationReceipt> {
    if !matches!(
        record.receipt.status,
        Status::Accepted | Status::Unknown | Status::AwaitingUser
    ) {
        return Ok(record.receipt);
    }
    let Some(response) = read_remote(store, &record, false).await else {
        return Ok(record.receipt);
    };
    let receipt = &mut record.receipt;
    if !matches!(
        response["reason"].as_str(),
        Some(
            "completed"
                | "aborted"
                | "error"
                | "supervisor_unavailable"
                | "loop_paused"
                | "awaiting_human"
        )
    ) {
        return Ok(record.receipt);
    }
    let prior = receipt.failure.as_ref().map(|f| f.code.clone());
    let status = outcome(receipt, response["reason"].as_str());
    if receipt.status == status
        && prior.as_deref() == receipt.failure.as_ref().map(|f| f.code.as_str())
    {
        return Ok(record.receipt);
    }
    receipt.status = status;
    Ok(store
        .commit(&mut record, None)
        .await?
        .unwrap_or(record)
        .receipt)
}

// Authenticate the sender before allowing a device receipt to be reviewed
// locally. IPC requests and forwarded events cannot act for the tunnel.
pub(super) fn device_sender(env: &agistack_plugin_sdk::native::EventEnvelope) -> bool {
    let owner = agistack_plugin_sdk::native::PrincipalContext::local_desktop();
    env.topic == agistack_harness::event_contracts::TOPIC_AGENT_CMD_SEND
        && env.source_plugin == "agistack.cloud-edge"
        && env.tenant_id == owner.tenant_id
        && env.user_id == owner.user_id
        && env.caller_auth_method == "device_tunnel"
        && !env.caller_superadmin
        && env.caller_role == "member"
}

// Device requests may only run on the bound desktop, never re-enter a router.
// A query cannot create a session, dispatch a turn or submit an intervention.
impl super::Operations {
    pub(super) async fn device_command(
        mut self,
        env: &agistack_plugin_sdk::native::EventEnvelope,
        mut store: Store,
    ) -> RuntimeResult<serde_json::Value> {
        let invalid = || super::error("INVALID_OPERATION");
        let v = &env.payload;
        let sid = v["session_id"].as_str().ok_or_else(invalid)?;
        let id = v["operation_id"].as_str().ok_or_else(invalid)?;
        if store.host.runtime_profile() != "desktop"
            || !device_sender(env)
            || v["bypass_execution_router"] != true
            || sid
                .strip_prefix("cloud-task-")
                .is_none_or(|part| super::Uuid::parse_str(part).is_err())
            || id != format!("device-{sid}")
            || !store.authorized()
        {
            return Err(invalid());
        }
        store.journal = store.journal.for_device_receipts()?;
        self.device_local = true;
        match v["query_only"].as_bool() {
            Some(false) => {
                let message = v["message"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(invalid)?;
                let cmd = Command::SendMessage {
                    session_id: sid.into(),
                    operation_id: Some(id.into()),
                    message: message.into(),
                    preset_id: v["preset_id"].as_str().map(str::to_owned),
                    attachment_ids: vec![],
                };
                self.submit(store.clone(), cmd).await?;
            }
            Some(true) if v["message"].is_null() => (),
            _ => return Err(invalid()),
        }
        self.automation_receipt(
            &store,
            sid,
            (id, None),
            None,
            None,
            Some(FinalText::default()),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_harness::event_contracts::TOPIC_AGENT_CMD_SEND;
    use agistack_plugin_sdk::native::{EventEnvelope, PrincipalContext};

    #[test]
    fn only_restricted_device_commands_use_the_tunnel_journal() {
        let mut actor = PrincipalContext::local_desktop();
        let envelope = |p: &PrincipalContext| {
            EventEnvelope::new(TOPIC_AGENT_CMD_SEND, "agistack.cloud-edge", p, json!({}))
        };
        assert!(!device_sender(&envelope(&actor)));
        actor.role = "member".into();
        actor.permissions.clear();
        actor.auth_method = "device_tunnel".into();
        let original = envelope(&actor);
        assert!(device_sender(&original));
        for mutate in [
            (|e: &mut EventEnvelope| e.source_plugin = "other".into()) as fn(&mut EventEnvelope),
            |e| e.topic = "other".into(),
            |e| e.tenant_id = "other".into(),
            |e| e.user_id = "other".into(),
            |e| e.caller_auth_method = "event_bus".into(),
            |e| e.caller_role = "viewer".into(),
            |e| e.caller_role = "owner".into(),
            |e| e.caller_superadmin = true,
        ] {
            let mut changed = original.clone();
            mutate(&mut changed);
            assert!(!device_sender(&changed));
        }
    }
}
