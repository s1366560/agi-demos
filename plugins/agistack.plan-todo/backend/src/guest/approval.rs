//! A decision has one immutable operation ID. Retrying first looks up that
//! operation. Only an unconfirmed, pending command and an authoritative
//! not_found reply can cause a send. A GET never dispatches anything.
use super::*;
use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_plan_todo_contracts::{
    ApprovePlanResponse, PlanDispatchStatus as Status, PlanReceiptDto, PlanTurnDto,
};

#[derive(Serialize, Deserialize)]
pub(super) struct Outbox {
    version: u32,
    operation_id: String,
    session_created_at_ms: i64,
    actor: Actor,
    approve: bool,
    feedback: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    message: String,
    status: Status,
    agent_status: Option<String>,
}

fn resume_message(plan: &PlanDocument, request: &ApprovePlanRequest) -> String {
    if request.approve {
        format!(
            "Plan approved. Proceed with executing the plan '{}'.",
            plan.title
        )
    } else {
        format!(
            "Plan was rejected with feedback: {}. Revise the plan and resubmit.",
            request.feedback.as_deref().unwrap_or("please revise")
        )
    }
}

fn decision(approve: bool) -> PlanStatus {
    if approve {
        PlanStatus::Approved
    } else {
        PlanStatus::Rejected
    }
}

impl Outbox {
    pub(super) fn validate(&self, plan: &PlanDocument, doc: &Document) -> Outcome<()> {
        if self.session_created_at_ms != doc.session_created_at_ms {
            return Err(CONFLICT);
        }
        if self.version != plan.version
            || plan.status != decision(self.approve)
            || self.operation_id.trim().is_empty()
            || self.message.is_empty()
            || self.actor.tenant_id.trim().is_empty()
            || self.actor.user_id.trim().is_empty()
        {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }

    pub(super) fn validate_previous(&self, plan: &PlanDocument, doc: &Document) -> Outcome<()> {
        if self.session_created_at_ms != doc.session_created_at_ms
            || self.version == 0
            || self.version >= plan.version
            || self.operation_id.is_empty()
            || self.status == Status::Pending
            || !self.message.is_empty()
        {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }

    fn uncertain(&self) -> bool {
        matches!(self.status, Status::Pending | Status::Unknown)
    }

    fn terminal(&self) -> bool {
        matches!(
            self.agent_status.as_deref(),
            Some("completed" | "cancelled" | "failed" | "rejected")
        )
    }

    fn check_retry(&self, actor: &Actor, request: &ApprovePlanRequest) -> Outcome<()> {
        if actor != &self.actor {
            return Err(FORBIDDEN);
        }
        if self.version != request.version
            || self.approve != request.approve
            || self.feedback != request.feedback
        {
            return Err(CONFLICT);
        }
        Ok(())
    }

    fn receipt(&self, actor: &Actor, can_write: bool) -> PlanReceiptDto {
        let original = actor == &self.actor;
        PlanReceiptDto {
            operation_id: self.operation_id.clone(),
            status: self.status,
            agent_status: self.agent_status.clone(),
            approve: self.approve,
            feedback: if original {
                self.feedback.clone()
            } else {
                None
            },
            retryable: original && can_write && !self.terminal(),
        }
    }

    async fn contact(&self, host: &impl Port, sid: &str, query: bool) -> Option<String> {
        let mut body = json!({
            "operation_id":self.operation_id,
            "session_id":sid,
            "session_created_at_ms":self.session_created_at_ms,
        });
        if query {
            body["query_only"] = json!(true);
        } else {
            body["require_existing"] = json!(true);
            body["message"] = json!(self.message);
        }
        let answer = host
            .request(AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_SEND, body)
            .await
            .ok()?;
        if answer["session_id"] != sid || answer["operation_id"] != self.operation_id {
            return None;
        }
        answer["status"].as_str().map(str::to_owned)
    }

    async fn reconcile(&mut self, host: &impl Port, sid: &str) -> bool {
        if self.terminal() {
            return false;
        }
        let Some(current) = self.contact(host, sid, true).await else {
            // Even the existence of the operation is unknown. No dispatch.
            return false;
        };
        let sending = current == "not_found";
        let observed = if sending {
            if self.status != Status::Pending || self.message.is_empty() {
                return false;
            }
            self.contact(host, sid, false).await
        } else {
            Some(current)
        };
        // A real inbox receipt can prove delivery even when the outcome of
        // the turn is unknown. Do not invent an Agent status on transport loss.
        let (status, agent_status) = match observed.as_deref() {
            Some(
                "accepted" | "running" | "completed" | "pending" | "cancelling" | "awaiting_user",
            ) => (Status::Dispatched, observed),
            Some("cancelled" | "failed" | "rejected") => (Status::Failed, observed),
            Some("unknown") => (Status::Unknown, observed),
            _ if sending => (Status::Unknown, None),
            _ => return false,
        };
        if self.status == status && self.agent_status == agent_status {
            return false;
        }
        self.status = status;
        self.agent_status = agent_status;
        true
    }
}

impl PlanState {
    pub(super) fn archive_decision(&mut self, doc: &Document) -> Outcome<()> {
        let Some(mut record) = self.outbox.take() else {
            return Ok(());
        };
        if record.uncertain() {
            // The operation can submit a new plan before its sender even sees
            // the first acknowledgement. Only its own turn proves delivery.
            if doc.resume_operation_id.as_ref() != Some(&record.operation_id) {
                return Err(CONFLICT);
            }
            record.status = Status::Dispatched;
            record.agent_status = Some("running".into());
        }
        record.message.clear();
        self.previous = Some(record);
        Ok(())
    }

    fn decision_for(&self, version: u32) -> Outcome<&Outbox> {
        self.outbox
            .iter()
            .chain(&self.previous)
            .find(|entry| entry.version == version)
            .ok_or(CONFLICT)
    }

    fn decision_mut(&mut self, version: u32) -> Outcome<&mut Outbox> {
        self.outbox
            .iter_mut()
            .chain(&mut self.previous)
            .find(|entry| entry.version == version)
            .ok_or(CONFLICT)
    }
}

impl<P: Port> Session<'_, P> {
    pub(super) fn view(&self, doc: &Document, state: &PlanState) -> Option<PlanDocumentDto> {
        let plan = state.data.plan.as_ref()?;
        Some(PlanDocumentDto {
            session_id: plan.session_id.clone(),
            version: plan.version,
            title: plan.title.clone(),
            content_markdown: plan.content_markdown.clone(),
            status: plan.status.as_str().into(),
            updated_at_ms: plan.updated_at_ms,
            receipt: state
                .outbox
                .as_ref()
                .map(|o| o.receipt(&self.actor, doc.can_write)),
        })
    }

    fn response(
        &self,
        doc: &Document,
        state: &PlanState,
        version: u32,
    ) -> Outcome<ApprovePlanResponse> {
        let plan = self.view(doc, state).ok_or(CONFLICT)?;
        let receipt = state
            .decision_for(version)?
            .receipt(&self.actor, doc.can_write);
        let turn = receipt
            .agent_status
            .clone()
            .map(|reason| PlanTurnDto { reason });
        Ok(ApprovePlanResponse {
            plan,
            receipt,
            turn,
        })
    }

    async fn concurrent_result(
        &self,
        initial: &Document,
        request: &ApprovePlanRequest,
        observed: Option<&Outbox>,
    ) -> Outcome<ApprovePlanResponse> {
        let (mut now, mut state) = self.plan().await?;
        if !now.can_write {
            return Err(FORBIDDEN);
        }
        if now.owner != initial.owner || now.session_created_at_ms != initial.session_created_at_ms
        {
            return Err(CONFLICT);
        }
        let current = state
            .data
            .plan
            .as_ref()
            .is_some_and(|plan| plan.version == request.version);
        let saved = state.decision_mut(request.version)?;
        saved.check_retry(&self.actor, request)?;
        if let Some(ack) = observed {
            if saved.operation_id != ack.operation_id {
                return Err(CONFLICT);
            }
            // A nested submit or a concurrent mode change may have advanced
            // the revision. Merge only a stronger receipt. Never resend.
            let confirmed = saved.agent_status.is_none() && ack.agent_status.is_some();
            let stronger = ack.terminal()
                || confirmed
                || saved.status == Status::Pending
                || (saved.uncertain() && !ack.uncertain());
            if !saved.terminal() && stronger {
                let release = (current && confirmed).then_some(false);
                saved.status = ack.status;
                saved.agent_status = ack.agent_status.clone();
                now = self.save_plan(&now, &mut state, release).await?;
            }
        }
        self.response(&now, &state, request.version)
    }

    pub(super) async fn approve(
        &self,
        request: ApprovePlanRequest,
    ) -> Outcome<ApprovePlanResponse> {
        let (mut doc, mut state) = self.plan().await?;
        if !doc.can_write {
            return Err(FORBIDDEN);
        }
        let plan = state
            .data
            .plan
            .as_mut()
            .ok_or(Failure(400, "no submitted plan"))?;
        let current = request.version == plan.version;
        if !current || state.outbox.is_some() {
            state
                .decision_for(request.version)?
                .check_retry(&self.actor, &request)?;
        } else {
            // Legacy decisions have no idempotency proof. Never replay them.
            if plan.status != PlanStatus::PendingApproval {
                return Err(CONFLICT);
            }
            state.outbox = Some(Outbox {
                version: plan.version,
                operation_id: doc.operation_id.clone(),
                session_created_at_ms: doc.session_created_at_ms,
                actor: self.actor.clone(),
                approve: request.approve,
                feedback: request.feedback.clone(),
                message: resume_message(plan, &request),
                status: Status::Pending,
                agent_status: None,
            });
            plan.status = decision(request.approve);
            plan.updated_at_ms = doc.now_ms;
            if request.approve {
                state.data.mode = ExecutionMode::Execute;
            }
            doc = match self.save_plan(&doc, &mut state, Some(true)).await {
                Ok(committed) => committed,
                Err(Failure(409, _)) => return self.concurrent_result(&doc, &request, None).await,
                Err(error) => return Err(error),
            };
            self.notify(
                &doc.owner,
                TOPIC_PLAN_APPROVED,
                json!({
                    "session_id":self.sid,"approved":request.approve,"plan":state.data.plan
                }),
            )
            .await;
        }
        let outbox = state.decision_mut(request.version)?;
        let retained = current && outbox.agent_status.is_none();
        if outbox.reconcile(self.host, self.sid).await {
            let release = (retained && outbox.agent_status.is_some()).then_some(false);
            doc = match self.save_plan(&doc, &mut state, release).await {
                Ok(committed) => committed,
                Err(Failure(409, _)) => {
                    let observed = state.decision_for(request.version)?;
                    return self.concurrent_result(&doc, &request, Some(observed)).await;
                }
                Err(error) => return Err(error),
            };
            self.notify(
                &doc.owner,
                TOPIC_PLAN_UPDATED,
                json!({"session_id":self.sid,"mode":state.data.mode}),
            )
            .await;
        }
        self.response(&doc, &state, request.version)
    }
}
