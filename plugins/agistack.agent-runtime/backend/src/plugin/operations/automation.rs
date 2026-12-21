//! Resolve an automation by its original journal entry. Follow only committed,
//! owner-checked descendants, never the latest activity in the session.
use super::*;
use agistack_contracts::recovery::{AgentResumeRequest, AgentSupervisionRequest, RecoveryAction};
use agistack_core::agent::session::ContentBlock;
use agistack_plugin_sdk::native::EventEnvelope;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    session_id: String,
    operation_id: String,
    current_operation_id: Option<String>,
    expected_session_identity: String,
    require_existing: bool,
    message: Option<String>,
    preset_id: Option<String>,
    query_only: bool,
    supervision: Option<AgentSupervisionRequest>,
    resume: Option<AgentResumeRequest>,
}

fn invalid() -> RuntimeError {
    error("INVALID_OPERATION")
}

impl Operations {
    pub(super) async fn automation_message(
        &self,
        env: &EventEnvelope,
        store: Store,
    ) -> RuntimeResult<Value> {
        let input: Input = serde_json::from_value(env.payload.clone()).map_err(|_| invalid())?;
        let workflow = env.source_plugin == "agistack.workflows";
        let prefix = if workflow { "wfstep-" } else { "sched-" };
        let sid = &input.session_id;
        let id = &input.operation_id;
        if !store.authorized()
            || !input.require_existing
            || !valid_operation_id(id)
            || id
                .strip_prefix(prefix)
                .is_none_or(|s| Uuid::parse_str(s).is_err())
            || input.query_only == input.message.is_some()
            || (!input.query_only && (input.supervision.is_some() || input.resume.is_some()))
            || (input.resume.is_some() && (!workflow || input.supervision.is_some()))
            || (input.preset_id.is_some() && (!workflow || input.query_only))
        {
            return Err(invalid());
        }
        let (owner, created) = self.session(&store, sid, false).await?;
        if owner != env.tenant_id
            || input.expected_session_identity != format!("{}:{created}", store.project)
        {
            return Err(error("STALE_OPERATION"));
        }
        let mut output = workflow.then(remote::FinalText::default);
        if let Some(message) = input.message {
            if message.trim().is_empty() {
                return Err(invalid());
            }
            let cmd = Command::SendMessage {
                session_id: sid.clone(),
                operation_id: Some(id.clone()),
                message,
                preset_id: input.preset_id,
                attachment_ids: vec![],
            };
            Box::pin(self.submit_scoped(store.clone(), cmd, None, Some(created), output.as_mut()))
                .await?;
        }
        self.automation_receipt(
            &store,
            sid,
            (id, input.current_operation_id.as_deref()),
            input.supervision,
            input.resume,
            output,
        )
        .await
    }

    pub(super) async fn automation_receipt(
        &self,
        store: &Store,
        sid: &str,
        (root, expected): (&str, Option<&str>),
        supervision: Option<AgentSupervisionRequest>,
        resume: Option<AgentResumeRequest>,
        output: Option<remote::FinalText>,
    ) -> RuntimeResult<Value> {
        let mut r = self.latest_receipt(store, sid, root).await?;
        // Revisions may coincide on different descendants of the same run.
        if (supervision.is_some() || resume.is_some()) && expected.unwrap_or(root) != r.operation_id
        {
            return Err(error("STALE_OPERATION"));
        }
        if let Some(request) = supervision {
            if request.session_id != sid || Some(request.expected_revision) != r.revision {
                return Err(error("STALE_OPERATION"));
            }
            if r.reserved_supervision_action.is_some() {
                Box::pin(self.retry_supervision(store, &r.operation_id, request)).await?;
            } else {
                Box::pin(self.supervise(store, &r.operation_id, request)).await?;
            }
            r = self.latest_receipt(store, sid, root).await?;
        }
        if let Some(request) = resume {
            if request.session_id != sid
                || Some(request.expected_revision) != r.revision
                || !r
                    .failure
                    .as_ref()
                    .is_some_and(|f| f.actions.contains(&RecoveryAction::Resume))
            {
                return Err(error("STALE_OPERATION"));
            }
            Box::pin(self.resume(store, &r.operation_id, request)).await?;
            r = self.latest_receipt(store, sid, root).await?;
        }
        let mut reply = json!(r);
        reply["operation_id"] = json!(root);
        reply["current_operation_id"] = json!(r.operation_id);
        if let Some(output) = output.filter(|_| r.status == Status::Completed) {
            let record = store.lookup(&r.operation_id).await?.ok_or_else(invalid)?;
            let text = self
                .verified_final_text(store, sid, &record, output)
                .await?;
            reply["final_text"] = json!(text);
        }
        if !store.authorized() {
            return Err(invalid());
        }
        Ok(reply)
    }

    pub(super) async fn verified_final_text(
        &self,
        store: &Store,
        sid: &str,
        record: &Record,
        output: remote::FinalText,
    ) -> RuntimeResult<String> {
        if !record.remote {
            return self.local_final_text(store, sid, record).await;
        }
        self.verify_result_owner(store, sid, record).await?;
        let text = output.resolve(store, record).await?;
        self.verify_result_owner(store, sid, record).await?;
        Ok(text)
    }

    async fn verify_result_owner(
        &self,
        store: &Store,
        sid: &str,
        record: &Record,
    ) -> RuntimeResult<()> {
        let (owner, created) = self.session(store, sid, false).await?;
        if !store.authorized()
            || record.sender.is_some()
            || record.receipt.session_id.as_deref() != Some(sid)
            || record.session_owner != owner
            || record.session_created != created
        {
            return Err(error("STALE_OPERATION"));
        }
        Ok(())
    }

    pub(super) async fn local_final_text(
        &self,
        store: &Store,
        sid: &str,
        record: &Record,
    ) -> RuntimeResult<String> {
        // The event floor can include a different writer with the same
        // message ID. Only expose text from this exact completed turn.
        if record.remote {
            return Err(error("STALE_OPERATION"));
        }
        self.verify_result_owner(store, sid, record).await?;
        let events = self
            .rt
            .load_events_range(sid, record.floor, None)
            .await
            .map_err(|_| error("OPERATION_STORAGE"))?;
        let turn = OperationBinding::read(record, &events)
            .owned_turn
            .ok_or_else(|| error("STALE_OPERATION"))?;
        let mut text = None;
        let mut completed = false;
        for e in events {
            match e.payload {
                Event::AssistantMessage {
                    turn: t,
                    content,
                    interrupted: false,
                    ..
                } if t == turn => {
                    text = Some(
                        content
                            .into_iter()
                            .filter_map(|block| match block {
                                ContentBlock::Text { text } => Some(text),
                                _ => None,
                            })
                            .collect::<String>(),
                    );
                }
                Event::TurnEnd { turn: t, reason } if t == turn => {
                    completed = reason == TurnEndReason::Completed;
                    break;
                }
                _ => {}
            }
        }
        self.verify_result_owner(store, sid, record).await?;
        text.filter(|_| completed)
            .ok_or_else(|| error("STALE_OPERATION"))
    }

    async fn latest_receipt(
        &self,
        store: &Store,
        sid: &str,
        root: &str,
    ) -> RuntimeResult<OperationReceipt> {
        let mut receipt = self.query(store, sid, root).await?;
        let mut seen = BTreeSet::new();
        while let Some(next) = receipt.successor_id.as_deref() {
            // A reserved successor may not have started yet. Only its parent
            // holds the authorized decision and revision needed for recovery.
            if receipt.reserved_supervision_action.is_some()
                || receipt
                    .failure
                    .as_ref()
                    .is_some_and(|f| f.actions.contains(&RecoveryAction::Resume))
            {
                break;
            }
            if !seen.insert(next.to_owned())
                || !store.lookup(next).await?.is_some_and(|child| {
                    child.parent.as_deref() == Some(receipt.operation_id.as_str())
                        && child.sender.is_none()
                })
            {
                return Err(error("STALE_OPERATION"));
            }
            receipt = self.query(store, sid, next).await?;
            if receipt.status == Status::NotFound {
                return Err(error("STALE_OPERATION"));
            }
        }
        Ok(receipt)
    }
}
