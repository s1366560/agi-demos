//! Keep the legacy state at the top level. A single conditional write saves
//! the decision, its operation ID and the outgoing command together.
use super::*;

#[derive(Deserialize)]
pub(super) struct Document {
    pub revision: String,
    pub value: Value,
    pub now_ms: i64,
    pub operation_id: String,
    // This origin is authenticated by the Host, never read from tool arguments.
    pub resume_operation_id: Option<String>,
    pub session_created_at_ms: i64,
    pub owner: String,
    pub can_write: bool,
    #[serde(default)]
    pub can_export_legacy: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct PlanState {
    #[serde(flatten)]
    pub data: PersistedPlanState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox: Option<Outbox>,
    // Keep the last decision across a fast agent revision or lost HTTP reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Outbox>,
}

pub(super) fn validate_plan(data: &PersistedPlanState, sid: &str) -> Outcome<()> {
    if data.session_id != sid
        || data
            .plan
            .as_ref()
            .is_some_and(|p| p.session_id != sid || p.version == 0)
    {
        return Err(UNAVAILABLE);
    }
    Ok(())
}

impl Document {
    pub fn plans(&self, sid: &str) -> Outcome<PlanState> {
        if self.value.is_null() {
            return Ok(PlanState {
                data: PersistedPlanState {
                    session_id: sid.into(),
                    mode: ExecutionMode::Execute,
                    plan: None,
                    updated_at_ms: self.now_ms,
                },
                outbox: None,
                previous: None,
            });
        }
        let mut state: PlanState =
            serde_json::from_value(self.value.clone()).map_err(|_| UNAVAILABLE)?;
        validate_plan(&state.data, sid)?;
        // The legacy service also gave a pending approval precedence over
        // the saved mode, including records written before that invariant.
        if state
            .data
            .plan
            .as_ref()
            .is_some_and(|p| p.status == PlanStatus::PendingApproval)
        {
            state.data.mode = ExecutionMode::Plan;
        }
        if let Some(outbox) = &state.outbox {
            outbox.validate(state.data.plan.as_ref().ok_or(UNAVAILABLE)?, self)?;
        }
        if let Some(previous) = &state.previous {
            previous.validate_previous(state.data.plan.as_ref().ok_or(UNAVAILABLE)?, self)?;
        }
        Ok(state)
    }

    pub fn todos(&self) -> Outcome<Vec<TodoItem>> {
        if self.value.is_null() {
            return Ok(Vec::new());
        }
        serde_json::from_value(self.value.clone()).map_err(|_| UNAVAILABLE)
    }
}

impl<P: Port> Session<'_, P> {
    async fn document(&self, mut request: Value) -> Outcome<Document> {
        request["session_id"] = json!(self.sid);
        let reply = self
            .host
            .request("host", "host.session.document", request)
            .await
            .map_err(|_| UNAVAILABLE)?;
        match reply["status"].as_u64() {
            Some(200) => {}
            Some(403) => return Err(FORBIDDEN),
            Some(404) => return Err(Failure(404, "session not found")),
            Some(409) => return Err(CONFLICT),
            _ => return Err(UNAVAILABLE),
        }
        let doc: Document = serde_json::from_value(reply).map_err(|_| UNAVAILABLE)?;
        if doc.owner.trim().is_empty()
            || doc.revision.is_empty()
            || doc.operation_id.trim().is_empty()
        {
            return Err(UNAVAILABLE);
        }
        Ok(doc)
    }
    pub(super) async fn read(&self, document: &str) -> Outcome<Document> {
        self.document(json!({"op":"read","document":document}))
            .await
    }

    pub(super) async fn plan(&self) -> Outcome<(Document, PlanState)> {
        let doc = self.read("plans").await?;
        let state = doc.plans(self.sid)?;
        Ok((doc, state))
    }

    pub(super) async fn cas(
        &self,
        doc: &Document,
        document: &str,
        value: Value,
        retain: Option<bool>,
    ) -> Outcome<Document> {
        if !doc.can_write {
            return Err(FORBIDDEN);
        }
        let mut request =
            json!({"op":"cas","document":document,"revision":doc.revision,"value":value});
        if let Some(hold) = retain {
            request["retain"] = json!(hold);
        }
        let next = self.document(request).await?;
        // Grants may have changed between authorizing and committing this
        // write. The decision is durable but a continuation needs authority.
        if !next.can_write {
            return Err(FORBIDDEN);
        }
        if next.owner != doc.owner || next.session_created_at_ms != doc.session_created_at_ms {
            return Err(CONFLICT);
        }
        Ok(next)
    }

    pub(super) async fn save_plan(
        &self,
        doc: &Document,
        state: &mut PlanState,
        retain: Option<bool>,
    ) -> Outcome<Document> {
        state.data.updated_at_ms = doc.now_ms;
        self.cas(doc, "plans", json!(state), retain).await
    }

    pub(super) async fn set_mode(&self, mode: ExecutionMode) -> Outcome<Value> {
        let (doc, mut state) = self.plan().await?;
        if mode == ExecutionMode::Execute
            && state
                .data
                .plan
                .as_ref()
                .is_some_and(|p| p.status == PlanStatus::PendingApproval)
        {
            return Err(Failure(409, "resolve the pending plan first"));
        }
        state.data.mode = mode;
        self.save_plan(&doc, &mut state, None).await?;
        let payload = json!({"session_id":self.sid,"mode":mode});
        self.notify(&doc.owner, TOPIC_PLAN_UPDATED, payload.clone())
            .await;
        Ok(payload)
    }
}
