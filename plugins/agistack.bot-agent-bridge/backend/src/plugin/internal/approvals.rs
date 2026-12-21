//! Owner-scoped approval channel for inline and suspended Agent turns.
use super::*;
use std::collections::BTreeSet;

pub(super) struct Pump<'a> {
    host: &'a ScopedHostApi,
    principal: &'a PrincipalContext,
    sid: &'a str,
    worker: &'a mut Worker,
    reviewed: BTreeSet<[u8; 32]>,
}

impl<'a> Pump<'a> {
    pub fn new(
        host: &'a ScopedHostApi,
        principal: &'a PrincipalContext,
        sid: &'a str,
        worker: &'a mut Worker,
    ) -> Self {
        Self {
            host,
            principal,
            sid,
            worker,
            reviewed: BTreeSet::new(),
        }
    }

    pub fn authorized(&self) -> bool {
        !*self.worker.stop.borrow()
            && require_authority(self.host, self.principal, &AgentBridge).is_ok()
    }

    async fn snapshot(&self) -> RuntimeResult<Value> {
        // Ask only for pending approvals. A full private transcript must not
        // be read every time a still-running turn is checked.
        self.host
            .events_request_to(
                self.principal,
                PROVIDER,
                EVENTS,
                json!({"private":true,"session_id":self.sid,"after_seq":u64::MAX}),
            )
            .await
    }

    pub async fn watch_inline(&mut self) -> Value {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let Ok(snapshot) = self.snapshot().await else {
                return update("unknown", "Agent approval unavailable");
            };
            let pending = &snapshot["pending_approvals"][0];
            if pending.is_null() {
                continue;
            }
            let payload = match self.review(pending).await {
                Ok(payload) => payload,
                Err(error) => return error,
            };
            let ack = self
                .host
                .events_request_to(self.principal, PROVIDER, APPROVE, payload)
                .await;
            if !matches!(ack, Ok(ref v) if v["reason"] == "completed" && v["turn"] == 0) {
                return update("unknown", "Agent did not confirm inline approval");
            }
        }
    }

    pub async fn detached(&mut self) -> Result<Value, Value> {
        let snapshot = self
            .snapshot()
            .await
            .map_err(|_| update("unknown", "Agent approval unavailable"))?;
        let Some([pending]) = snapshot["pending_approvals"].as_array().map(Vec::as_slice) else {
            return Err(agistack_bot_bridge::intervention(None, false));
        };
        if pending["call_id"]
            .as_str()
            .is_none_or(|id| id.trim().is_empty())
        {
            return Err(agistack_bot_bridge::intervention(None, false));
        }
        self.review(pending).await
    }

    async fn review(&mut self, pending: &Value) -> Result<Value, Value> {
        let host = self.host;
        let p = self.principal;
        let worker = &mut self.worker;
        let Ok(class) = policy(
            host,
            p,
            "bridge.approval",
            json!({
                "kind":pending["kind"],"tool":pending["tool_name"]
            }),
        )
        .await
        else {
            return Err(update("unknown", "Agent approval type unavailable"));
        };
        let Some(question) =
            question(&pending["kind"], &pending["tool_name"]).filter(|asked| class == *asked)
        else {
            return Err(update("unknown", "Agent approval type mismatch"));
        };
        let Some(call_id) = pending["call_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
        else {
            return Err(update("unknown", "Agent approval has expired"));
        };
        if !self.reviewed.insert(Sha256::digest(call_id).into()) {
            return Err(update("unknown", "Agent repeated a resolved approval"));
        }
        let id = Uuid::new_v4().to_string();
        let details = format!(
            "{}\n{}\n{}",
            pending["tool_name"].as_str().unwrap_or_default(),
            pending["reason"].as_str().unwrap_or_default(),
            pending["raw_arguments"].as_str().unwrap_or_default()
        );
        if details.len() > MAX_BYTES {
            return Err(update("failed", "Approval details exceed limit"));
        }
        worker
            .progress
            .send_replace(approval(&id, &details, question));
        let Some(Control::Approve {
            id: actual,
            approved,
            text,
        }) = worker.commands.recv().await
        else {
            return Err(update("unknown", "No approval received"));
        };
        if actual != id {
            return Err(update("unknown", "Approval ID mismatch"));
        }
        let decision = approval_action(approved, question, &text);
        let action = policy(
            host,
            p,
            "bridge.decision",
            json!({
                "approved":approved,"question":question,"answered":!text.trim().is_empty()
            }),
        )
        .await;
        if !matches!(action, Ok(ref value) if value==decision) {
            return Err(update("unknown", "Agent decision was not dispatched"));
        }
        if !self.authorized() {
            return Err(update("unknown", "Agent approval unavailable"));
        }
        Ok(
            json!({"private":true,"session_id":self.sid,"call_id":call_id,"decision":decision,"text":text}),
        )
    }
}
