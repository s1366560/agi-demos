//! agistack-host publishes typed pending approvals before an inline prompt
//! finishes. Only the prompt result is evidence of a completed turn.
use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Approvals {
    calls: BTreeMap<String, [u8; 32]>,
    outstanding: BTreeSet<u32>,
    pub(super) paused: bool,
}

pub(super) fn paused(frame: &Value, prompt: Option<u32>) -> bool {
    prompt.is_some_and(|id| frame["id"] == id)
        && frame.get("method").is_none()
        && frame.get("error").is_none()
        && matches!(
            frame["result"]["stopReason"].as_str(),
            Some("awaitinghuman" | "awaiting_human")
        )
}

impl Approvals {
    pub(super) fn detached(&self) -> bool {
        self.outstanding.len() == 1
    }

    pub(super) fn duplicate(&self, note: &Value) -> bool {
        note["callId"]
            .as_str()
            .and_then(|key| self.calls.get(key))
            .is_some_and(|digest| *digest == <[u8; 32]>::from(Sha256::digest(note.to_string())))
    }

    pub(super) fn inline_ack(&mut self, frame: &Value) -> bool {
        // HarnessRuntime::resolve_approval_inner acknowledges a live waiter
        // with turn zero and no output, separately from session/prompt.
        frame.get("method").is_none()
            && frame.get("error").is_none()
            && frame["result"]["turn"] == 0
            && frame["result"]["stopReason"] == "completed"
            && frame["result"]["text"].is_null()
            && frame["id"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .is_some_and(|n| self.outstanding.remove(&n))
    }
}

impl Client {
    pub(super) async fn resolve_agi(
        &mut self,
        worker: &mut Worker,
        note: &Value,
    ) -> io::Result<()> {
        let call = note["callId"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(invalid)?;
        let question =
            agistack_bot_bridge::question(&note["kind"], &note["toolName"]).ok_or_else(invalid)?;
        if self.approvals.duplicate(note) {
            return Ok(());
        }
        if self.prompt_id.is_none()
            || self.approvals.calls.len() >= 253
            || self
                .approvals
                .calls
                .insert(call.into(), Sha256::digest(note.to_string()).into())
                .is_some()
        {
            return Err(invalid());
        }
        let id = 3 + self.approvals.calls.len() as u32;
        let details = format!(
            "{}\n{}",
            note["toolName"].as_str().ok_or_else(invalid)?,
            note["reason"].as_str().unwrap_or_default()
        );
        let (approved, text, digest) = decision(self, worker, &details, question).await?;
        let action = self
            .policy(
                "acp.resolve",
                json!({
                    "approved": approved, "question": question, "answered": !text.trim().is_empty()
                }),
            )
            .await?;
        if action != approval_action(approved, question, &text) {
            return Err(invalid());
        }
        self.dispatch(
            json!({"id":id,"method":"session/resolve_approval","params":{
                "sessionId":self.session,"callId":call,"text":text,"decision":action
            }}),
            Some(&digest),
        )
        .await?;
        self.approvals.outstanding.insert(id);
        if self.approvals.paused {
            self.resume_agi()?;
        }
        Ok(())
    }

    // Older suspended turns return awaiting_human on the original prompt.
    // Their resolution request itself carries the rest of the turn.
    pub(super) fn resume_agi(&mut self) -> io::Result<u32> {
        if self.approvals.outstanding.len() != 1 {
            return Err(invalid());
        }
        let id = self.approvals.outstanding.pop_first().ok_or_else(invalid)?;
        self.prompt_id = Some(id);
        self.approvals.paused = false;
        self.answer.clear();
        Ok(id)
    }
}
