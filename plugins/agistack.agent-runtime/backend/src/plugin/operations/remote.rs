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
use serde_json::json;

pub(super) async fn dispatch(store: &Store, cmd: &Command, record: &mut Record) -> Option<Status> {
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
    Some(outcome(receipt, response["reason"].as_str()))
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

pub(super) async fn query(store: &Store, mut record: Record) -> RuntimeResult<OperationReceipt> {
    let receipt = &mut record.receipt;
    if !matches!(
        receipt.status,
        Status::Accepted | Status::Unknown | Status::AwaitingUser
    ) || receipt.task_id.is_none()
        || !store.authorized()
        || super::super::execution_router::local_only(&store.host)
    {
        return Ok(record.receipt);
    }
    let answer = store
        .host
        .events_bail(
            &store.principal,
            TOPIC_AGENT_EXECUTION_CONTROL,
            json!({
                "action":"query_operation",
                "tenant_id":record.session_owner,
                "session_id":receipt.session_id,
                "operation_id":receipt.operation_id,
                "task_id":receipt.task_id,
            }),
        )
        .await;
    let Ok(Some(response)) = answer else {
        return Ok(record.receipt);
    };
    if response["session_id"].as_str() != receipt.session_id.as_deref()
        || response["operation_id"] != receipt.operation_id
        || response["task"]["task_id"].as_str() != receipt.task_id.as_deref()
        || !matches!(
            response["reason"].as_str(),
            Some(
                "completed"
                    | "aborted"
                    | "error"
                    | "supervisor_unavailable"
                    | "loop_paused"
                    | "awaiting_human"
            )
        )
    {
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

// Device requests may only run on the bound desktop, never re-enter a router.
// A query cannot create a session, dispatch a turn or submit an intervention.
impl super::Operations {
    pub(super) async fn device_command(
        mut self,
        env: &agistack_plugin_sdk::native::EventEnvelope,
        store: Store,
    ) -> RuntimeResult<serde_json::Value> {
        let invalid = || super::error("INVALID_OPERATION");
        let v = &env.payload;
        let sid = v["session_id"].as_str().ok_or_else(invalid)?;
        let id = v["operation_id"].as_str().ok_or_else(invalid)?;
        let owner = agistack_plugin_sdk::native::PrincipalContext::local_desktop();
        if env.tenant_id != owner.tenant_id
            || env.user_id != owner.user_id
            || env.caller_auth_method != owner.auth_method
            || v["bypass_execution_router"] != true
            || sid
                .strip_prefix("cloud-task-")
                .is_none_or(|part| super::Uuid::parse_str(part).is_err())
            || id != format!("device-{sid}")
            || !store.authorized()
        {
            return Err(invalid());
        }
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
        self.automation_receipt(&store, sid, (id, None), None, None, true)
            .await
    }
}
