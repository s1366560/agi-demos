//! Client writes are journaled exactly once before they enter the harness.
//! Acknowledgement loss or a dead process is never permission to re-dispatch.
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use agistack_contracts::{
    recovery::{FailureDomain, FailureInfo, OperationReceipt, OperationStatus as Status},
    wire::valid_operation_id,
    ClientWireCommand as Command,
};
use agistack_core::agent::session::{
    SessionEventEnvelope, SessionEventPayload as Event, TurnEndReason,
};
use agistack_harness::{runtime::InputFence, HarnessRuntime};
use agistack_plugin_sdk::native::{RuntimeError, RuntimeResult, SessionSender};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::auth::{authorize_existing_session, ensure_or_authorize_session};
use super::{parse_approval_decision, policy};
use serde_json::json;
mod attempts;
mod automation;
mod endpoints;
mod pending;
mod recovery;
mod remote;
mod resume;
mod review;
mod schedule;
mod session;
mod store;
mod supervision;
mod tool_origin;
use store::{Record, Store};

/// The journal is per user, but a session can have concurrent writers with
/// the same client message ID and event floor. A foreign binding also rules
/// out falling back to the UserMessage that follows it.
#[derive(Default)]
struct OperationBinding {
    present: bool,
    modern: bool,
    ambiguous: bool,
    owned_turn: Option<u32>,
}

impl OperationBinding {
    fn read<'a>(
        record: &Record,
        events: impl IntoIterator<Item = &'a SessionEventEnvelope>,
    ) -> Self {
        let mut binding = Self::default();
        let Some(message) = record.receipt.message_id.as_deref() else {
            return binding;
        };
        for event in events {
            if event.seq < record.floor {
                continue;
            }
            let Event::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } = &event.payload
            else {
                continue;
            };
            if plugin_id != "agistack.agent-runtime"
                || event_type != "operation.bound.v1"
                || payload["message"] != message
            {
                continue;
            }
            binding.bind(record, message, payload);
        }
        binding
    }

    // Only accept a continuation linked to the previous turn of this same
    // attempt. A modern binding supersedes any earlier legacy inference.
    fn bind(&mut self, record: &Record, message: &str, payload: &serde_json::Value) -> bool {
        self.present = true;
        if let Some(attempt) = payload.get("operation_attempt") {
            if !self.modern {
                self.modern = true;
                self.owned_turn = None;
                self.ambiguous = false;
            }
            if attempt != &record.attempt {
                return false;
            }
        } else if self.modern {
            return false;
        }
        if let Some(previous) = self.owned_turn {
            self.ambiguous |=
                payload["parent"]["message"] != message || payload["parent"]["turn"] != previous;
        }
        let turn = payload["turn"].as_u64().and_then(|n| u32::try_from(n).ok());
        self.ambiguous |= turn.is_none();
        self.owned_turn = turn.filter(|_| !self.ambiguous);
        self.owned_turn.is_some()
    }
}

#[derive(Clone)]
pub(crate) struct Operations {
    device_local: bool,
    rt: Arc<HarnessRuntime>,
    live: Arc<Mutex<BTreeSet<String>>>,
}

struct Attempt<'a>(&'a Operations, String);
impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if let Ok(mut live) = self.0.live.lock() {
            live.remove(&self.1);
        }
    }
}

fn error(code: &str) -> RuntimeError {
    RuntimeError::Other(code.into())
}

async fn status(store: &Store, reason: TurnEndReason, cancel: bool) -> RuntimeResult<Status> {
    policy::recover(
        &store.host,
        &store.principal,
        json!({
            "end":agistack_contracts::format_turn_end_reason(reason),"cancel":cancel
        }),
    )
    .await
}

impl Operations {
    pub(super) fn new(rt: Arc<HarnessRuntime>) -> Self {
        Self {
            rt,
            device_local: false,
            live: Default::default(),
        }
    }

    async fn session(
        &self,
        store: &Store,
        sid: &str,
        create: bool,
    ) -> RuntimeResult<(String, u64)> {
        let p = &store.principal;
        if create {
            ensure_or_authorize_session(
                &self.rt,
                sid,
                &p.tenant_id,
                p.is_platform_superadmin(),
                None,
            )
            .await
        } else {
            authorize_existing_session(
                &self.rt,
                sid,
                &p.tenant_id,
                p.is_platform_superadmin(),
                None,
            )
            .await
        }
        .map_err(|e| e.into_runtime_error())?;
        let header = self
            .rt
            .read_session_header(sid)
            .await
            .map_err(|_| error("OPERATION_STORAGE"))?
            .filter(|h| {
                h.visibility.is_public()
                    && (p.is_platform_superadmin() || h.tenant_id == p.tenant_id)
            })
            .ok_or_else(|| error("STALE_OPERATION"))?;
        Ok((header.tenant_id, header.created_at_ms))
    }

    async fn submit(&self, store: Store, cmd: Command) -> RuntimeResult<OperationReceipt> {
        Box::pin(self.submit_scoped(store, cmd, None, None, None)).await
    }
    async fn submit_scoped(
        &self,
        store: Store,
        cmd: Command,
        sender: Option<(SessionSender, u64)>,
        required_session: Option<u64>,
        output: Option<&mut remote::FinalText>,
    ) -> RuntimeResult<OperationReceipt> {
        let id = cmd
            .operation_id()
            .filter(|id| valid_operation_id(id))
            .ok_or_else(|| error("INVALID_OPERATION"))?;
        let sid = cmd.session_id();
        let send = matches!(&cmd, Command::SendMessage { .. });
        let input = serde_json::to_string(&cmd).map_err(|_| error("INVALID_OPERATION"))?;
        let digest = format!("{:x}", Sha256::digest(input.as_bytes()));
        let admission = if send || matches!(&cmd, Command::Steer { .. }) {
            match self.rt.reserve_plugin_input() {
                Ok(ticket) => ticket,
                Err(_) => {
                    let old = store
                        .lookup(id)
                        .await?
                        .ok_or_else(|| error("PLUGIN_UPDATING"))?;
                    if old.digest != digest
                        || old.sender != sender.as_ref().map(|(origin, _)| origin.key())
                        || required_session.is_some_and(|created| created != old.session_created)
                        || sender
                            .as_ref()
                            .is_some_and(|(_, created)| *created != old.session_created)
                    {
                        return Err(error("OPERATION_CONFLICT"));
                    }
                    return self
                        .query_scoped(&store, sid, id, sender.as_ref().map(|(origin, _)| origin))
                        .await;
                }
            }
        } else {
            None
        };
        if send {
            store
                .host
                .require_capability(&store.principal.tenant_id, "llm:use")?;
        }
        let (owner, created) = self
            .session(
                &store,
                sid,
                send && required_session.is_none() && sender.is_none(),
            )
            .await?;
        if required_session.is_some_and(|expected| expected != created)
            || sender
                .as_ref()
                .is_some_and(|(_, expected)| *expected != created)
        {
            return Err(error("STALE_OPERATION"));
        }
        let mut receipt = OperationReceipt::new(id, Status::Accepted);
        receipt.session_id = Some(sid.into());
        if send || matches!(&cmd, Command::Steer { .. }) {
            receipt.message_id = Some(format!("op-{id}"));
        }
        let snapshot = self
            .rt
            .snapshot(sid)
            .await
            .map_err(|_| error("OPERATION_STORAGE"))?;
        let mut record = Record {
            remote: false,
            sender: sender.as_ref().map(|(origin, _)| origin.key()),
            receipt,
            parent: None,
            preset: match &cmd {
                Command::SendMessage { preset_id, .. } => preset_id.clone(),
                _ => None,
            },
            digest,
            session_owner: owner,
            session_created: created,
            attempt: Uuid::new_v4().to_string(),
            floor: snapshot.event_count as u64,
            cancel_turn: if let Command::Cancel { expected_turn, .. } = &cmd {
                *expected_turn
            } else {
                None
            },
        };
        let sender = sender.as_ref().map(|(origin, _)| origin);
        if let Some(origin) = sender {
            origin.verify(sid).await?;
        }
        self.live
            .lock()
            .map_err(|_| error("OPERATION_STORAGE"))?
            .insert(record.attempt.clone());
        let _attempt = Attempt(self, record.attempt.clone());
        if let Some(old) = store.commit(&mut record, Some(&input)).await? {
            return self.reconcile(&store, old).await;
        }
        // Reserve the original wire command. A later version must reconcile
        // an accepted operation without transforming or executing it again.
        let prepared = policy::prepare(&store.host, &store.principal, &cmd).await;
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(RuntimeError::Other(s)) if s == "INVALID_OPERATION" => {
                record.receipt.status = Status::Rejected;
                record.receipt.failure = Some(
                    FailureInfo::new(FailureDomain::Client, "INVALID_OPERATION").operation(id),
                );
                store.commit(&mut record, None).await?;
                return Ok(record.receipt);
            }
            Err(e) => return Err(e),
        };
        let mut outcome = if store.authorized() {
            let turn = agistack_harness::event_bridge::with_tool_owner(
                sid,
                &store.journal,
                // Keep the full turn out of the nested sender and task-local frames.
                Box::pin(self.run(&store, &prepared, &mut record, sender, admission, output)),
            );
            match sender {
                Some(origin) => origin.run_operation(id, turn).await,
                None => turn.await,
            }
        } else {
            Status::Rejected
        };
        if !record.remote
            && record.receipt.failure.is_none()
            && matches!(
                outcome,
                Status::Unknown
                    | Status::Failed
                    | Status::Cancelling
                    | Status::Cancelled
                    | Status::AwaitingUser
            )
        {
            let durable = self.reconcile(&store, record.clone()).await?;
            if durable
                .failure
                .as_ref()
                .is_some_and(|f| f.code == "TOOL_OUTCOME_UNKNOWN")
                || !matches!(
                    durable.status,
                    Status::Running | Status::Accepted | Status::Unknown
                )
            {
                outcome = durable.status;
            }
            record.receipt.failure = durable.failure;
        }
        record.receipt.status = outcome;
        if record.receipt.failure.is_none() {
            let code = match outcome {
                Status::Rejected => Some("STALE_OPERATION"),
                Status::Failed => Some("AGENT_EXECUTION_FAILED"),
                Status::Unknown => Some("OPERATION_UNCONFIRMED"),
                _ => None,
            };
            if let Some(code) = code {
                record.receipt.failure =
                    Some(FailureInfo::new(FailureDomain::Coordination, code).operation(id));
            }
        }
        store.commit(&mut record, None).await?;
        if outcome == Status::Unknown
            && record
                .receipt
                .failure
                .as_ref()
                .is_some_and(|f| f.code == "TOOL_OUTCOME_UNKNOWN")
        {
            return self.reconcile(&store, record).await;
        }
        Ok(record.receipt)
    }

    async fn run(
        &self,
        store: &Store,
        cmd: &Command,
        record: &mut Record,
        sender: Option<&SessionSender>,
        admission: Option<agistack_harness::runtime::AgentAdmission>,
        output: Option<&mut remote::FinalText>,
    ) -> Status {
        let sid = cmd.session_id();
        let session_owner = record.session_owner.clone();
        let owner = &session_owner;
        let authorized = || {
            store.authorized()
                && (!matches!(cmd, Command::SendMessage { .. })
                    || store.host.require_capability(owner, "llm:use").is_ok())
        };
        if !authorized() {
            return Status::Rejected;
        }
        // Session-signed senders and scheduler identities are local-only.
        if !self.device_local && sender.is_none() && store.principal.auth_method != "schedule" {
            if let Some(outcome) = Box::pin(remote::dispatch(store, cmd, record, output)).await {
                return outcome;
            }
            if !authorized() {
                return Status::Rejected;
            }
        }
        let fence = InputFence {
            operation_attempt: Some(&record.attempt),
            admission: recovery::track(admission, store, record),
            message_id: record.receipt.message_id.as_deref().unwrap_or_default(),
            session_created_at_ms: record.session_created,
            sender,
            authorized: &authorized,
        };
        match cmd {
            Command::SendMessage {
                message,
                preset_id,
                attachment_ids,
                ..
            } => match self
                .rt
                .send_operation_for_tenant(
                    sid,
                    owner,
                    message,
                    preset_id.as_deref(),
                    attachment_ids,
                    Some(fence),
                )
                .await
            {
                Ok(result) => status(store, result.reason, false)
                    .await
                    .unwrap_or(Status::Unknown),
                Err(err) if super::auth::model_unavailable(&err) => {
                    record.receipt.message_id = None;
                    record.receipt.failure = Some(
                        FailureInfo::model_unavailable().operation(&record.receipt.operation_id),
                    );
                    Status::Failed
                }
                Err(_) => Status::Unknown,
            },
            Command::Steer {
                message,
                expected_turn,
                ..
            } => {
                if let Some(turn) = expected_turn {
                    if self
                        .rt
                        .active_turn_token_for_tenant(sid, owner, *turn)
                        .await
                        .is_none()
                    {
                        return Status::Rejected;
                    }
                }
                match self
                    .rt
                    .steer_operation_for_tenant(sid, owner, message, fence)
                    .await
                {
                    Ok(()) => Status::Completed,
                    Err(_) => Status::Unknown,
                }
            }
            Command::Cancel {
                expected_turn: Some(turn),
                ..
            } => {
                let Some(token) = self
                    .rt
                    .active_turn_token_for_tenant(sid, owner, *turn)
                    .await
                else {
                    return Status::Rejected;
                };
                if !store.authorized() {
                    return Status::Rejected;
                }
                token.cancel();
                Status::Cancelling
            }
            Command::ResolveApproval {
                call_id,
                decision,
                text,
                expected_turn: Some(turn),
                expected_approval_ms: Some(ms),
                ..
            } => {
                let Some(decision) = parse_approval_decision(decision, text.as_deref()) else {
                    return Status::Rejected;
                };
                let Some(token) = self
                    .rt
                    .active_turn_token_for_tenant(sid, owner, *turn)
                    .await
                else {
                    return Status::Rejected;
                };
                if token.is_cancelled() || !store.authorized() {
                    return Status::Rejected;
                }
                match self.rt.approvals().resolve_waiter_at(
                    sid,
                    Some(owner),
                    call_id,
                    decision,
                    Some(*ms),
                ) {
                    Ok(true) => Status::Completed,
                    Ok(false) => Status::Rejected,
                    Err(_) => Status::Unknown,
                }
            }
            _ => Status::Rejected,
        }
    }

    async fn query(&self, store: &Store, sid: &str, id: &str) -> RuntimeResult<OperationReceipt> {
        self.query_scoped(store, sid, id, None).await
    }

    async fn query_scoped(
        &self,
        store: &Store,
        sid: &str,
        id: &str,
        sender: Option<&SessionSender>,
    ) -> RuntimeResult<OperationReceipt> {
        if !valid_operation_id(id) {
            return Err(error("INVALID_OPERATION"));
        }
        let (owner, created) = self.session(store, sid, false).await?;
        let Some(record) = store.lookup(id).await?.filter(|r| {
            r.receipt.session_id.as_deref() == Some(sid)
                && r.session_owner == owner
                && r.session_created == created
        }) else {
            let mut receipt = OperationReceipt::new(id, Status::NotFound);
            receipt.session_id = Some(sid.into());
            return Ok(receipt);
        };
        if let Some(sender) = sender {
            sender.verify(sid).await?;
            if record.sender.as_ref() != Some(&sender.key()) {
                return Err(error("OPERATION_CONFLICT"));
            }
        }
        let remote = record.remote;
        let direct = record.sender.is_none() && !remote;
        let reservation =
            (direct && record.receipt.status == Status::Accepted).then(|| record.attempt.clone());
        let mut result = self.reconcile(store, record).await?;
        if remote {
            result.session_created_at_ms = Some(created);
        }
        if let Some(attempt) = reservation
            .filter(|_| result.status == Status::Completed || supervision::is_pause(&result))
        {
            // TurnEnd may be visible before the writer commits the revision
            // used to read the final answer or act on a supervision pause.
            // Check liveness before re-reading the journal: a writer that
            // just finished may already have replaced the reserved revision.
            let live = self
                .live
                .lock()
                .map_err(|_| error("OPERATION_STORAGE"))?
                .contains(&attempt);
            let current = store
                .lookup(id)
                .await?
                .filter(|row| row.attempt == attempt)
                .ok_or_else(|| error("OPERATION_STORAGE"))?;
            if current.receipt.revision != result.revision {
                result = self.reconcile(store, current).await?;
            } else if live {
                // The client polls Accepted. After a restart there is no
                // writer, so the event-derived result remains recoverable.
                result = current.receipt;
            }
        }
        if direct && supervision::is_pause(&result) {
            self.supervision_actions(store, &mut result).await?;
        }
        if direct && resume::resumable(&result) {
            let child = resume::successor(&result)?;
            let next = store.lookup(&child).await?;
            let reserved = next
                .as_ref()
                .is_some_and(|n| n.parent.as_deref() == Some(id));
            if reserved {
                result.successor_id = Some(child);
            }
            let unstarted = next.is_none()
                || (reserved && next.is_some_and(|n| n.receipt.status == Status::Accepted));
            if unstarted && self.checkpoint(store, &result).await.is_ok() {
                if let Some(f) = result.failure.as_mut() {
                    if !f
                        .actions
                        .contains(&agistack_contracts::recovery::RecoveryAction::Resume)
                    {
                        f.actions
                            .push(agistack_contracts::recovery::RecoveryAction::Resume);
                    }
                }
            }
        }
        if !store.authorized() {
            return Err(error("OPERATION_STORAGE"));
        }
        Ok(result)
    }

    /// A cancelled client request and a confirmed cancelled turn are different.
    /// Recover from the exact message/turn pair only, never the latest assistant.
    async fn reconcile(&self, store: &Store, record: Record) -> RuntimeResult<OperationReceipt> {
        if record.remote {
            return remote::query(store, record).await;
        }
        let sid = record
            .receipt
            .session_id
            .as_deref()
            .ok_or_else(|| error("OPERATION_STORAGE"))?;
        let candidate = attempts::candidate(&record);
        if !matches!(
            record.receipt.status,
            Status::Accepted | Status::Unknown | Status::Cancelling | Status::AwaitingUser
        ) {
            if candidate {
                let results = self.attempts(store, sid, &[&record]).await?.remove(0);
                if results.unknown {
                    return self.current_reviews(store, &record, results).await;
                }
            }
            return Ok(record.receipt);
        }
        let live = self
            .live
            .lock()
            .is_ok_and(|live| live.contains(&record.attempt));
        let rows = self
            .rt
            .load_events_range(sid, record.floor, None)
            .await
            .map_err(|_| error("OPERATION_STORAGE"))?;
        let binding = OperationBinding::read(&record, &rows);
        if candidate {
            let results = attempts::from_events(&record, &rows);
            if results.unknown {
                return self.current_reviews(store, &record, results).await;
            }
        }
        let mut r = record.receipt;
        let mut current = None;
        let mut target = binding.owned_turn;
        let mut cause = None;
        let mut pause = None;
        let mut upgrade_pending = false;
        for event in rows {
            match event.payload {
                Event::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } if plugin_id == "agistack.agent-runtime"
                    && event_type == "upgrade.checkpoint.v1"
                    && target.is_some_and(|t| payload["turn"] == t) =>
                {
                    upgrade_pending = matches!(
                        payload["state"].as_str(),
                        Some("paused" | "verification_required")
                    );
                }
                Event::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } if plugin_id == "agistack.agent-runtime"
                    && event_type == "supervisor.review.v1"
                    && target.is_some_and(|turn| payload["turn"] == turn) =>
                {
                    let code = match payload["decision"].as_str() {
                        Some("paused") => "LOOP_PAUSED",
                        Some("unavailable") => "SUPERVISOR_UNAVAILABLE",
                        _ => continue,
                    };
                    // Reconcile only the machine reason. The audit rationale
                    // stays inside the originating session.
                    let mut info = FailureInfo::new(FailureDomain::Coordination, code)
                        .operation(&r.operation_id);
                    info.diagnostic_id = record.attempt.clone();
                    pause = Some(info);
                }
                Event::TurnStart { turn } => current = Some(turn),
                Event::UserMessage { message_id, .. }
                    if !binding.present && Some(&message_id) == r.message_id.as_ref() =>
                {
                    target = current
                }
                Event::ToolResult {
                    turn,
                    error: Some(e),
                    ..
                } if (target == Some(turn) || record.cancel_turn == Some(turn))
                    && e.outcome_unknown() =>
                {
                    r.status = Status::Unknown;
                    if r.failure
                        .as_ref()
                        .is_none_or(|f| f.code != "TOOL_OUTCOME_UNKNOWN")
                    {
                        let mut failure =
                            FailureInfo::new(FailureDomain::Tool, "TOOL_OUTCOME_UNKNOWN")
                                .operation(&r.operation_id);
                        failure.diagnostic_id = record.attempt;
                        r.failure = Some(failure);
                    }
                    return Ok(r);
                }
                Event::AssistantAttempt {
                    turn,
                    failure_code: Some(code),
                    diagnostic_id,
                    ..
                } if target == Some(turn) => {
                    let mut info =
                        FailureInfo::new(FailureDomain::Model, &code).operation(&r.operation_id);
                    if let Some(diagnostic) = diagnostic_id.filter(|v| valid_operation_id(v)) {
                        info.diagnostic_id = diagnostic;
                    }
                    cause = Some(info);
                }
                Event::TurnEnd { turn, reason } if record.cancel_turn == Some(turn) => {
                    r.status = status(store, reason, true).await?;
                    return Ok(r);
                }
                Event::TurnEnd { turn, reason } if target == Some(turn) => {
                    r.status = status(store, reason, false).await?;
                    r.failure = match r.status {
                        Status::Failed => cause,
                        Status::AwaitingUser => pause,
                        _ => None,
                    };
                    return Ok(r);
                }
                _ => {}
            }
        }
        let cancelling = if let Some(turn) = record.cancel_turn {
            let sid = r
                .session_id
                .as_deref()
                .ok_or_else(|| error("OPERATION_STORAGE"))?;
            self.rt
                .active_turn_token_for_tenant(sid, &record.session_owner, turn)
                .await
                .is_some_and(|t| t.is_cancelled())
        } else {
            false
        };
        r.status = policy::recover(
            &store.host,
            &store.principal,
            json!({
                "cancel":record.cancel_turn.is_some(),"cancelling":cancelling,
                "live":live,"matched":target.is_some()
            }),
        )
        .await?;
        if r.status == Status::Unknown && r.failure.is_none() {
            let mut failure = if upgrade_pending {
                FailureInfo::new(FailureDomain::Plugin, "PLUGIN_REVALIDATION_REQUIRED")
            } else {
                FailureInfo::new(FailureDomain::Coordination, "OPERATION_UNCONFIRMED")
            }
            .operation(&r.operation_id);
            failure.diagnostic_id = record.attempt;
            r.failure = Some(failure);
        }
        Ok(r)
    }
}
