//! Fence a delegated process before spawning it. A detached ACP session can
//! report a final receipt after a restart only if the adapter durably saw it.
use super::*;
use agistack_plugin_sdk::native::journal::{
    JournalBatch, JournalEntry, JournalQuery, ScopedJournal,
};

pub(crate) fn decision_digest(id: &str, approved: bool, text: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(json!([id, approved, text]).to_string())
    )
}

/// A successful pipe write proves dispatch only. Missing process output
/// remains unknown even if all local writes completed before a crash.
fn recovered(row: &Value) -> Value {
    let mut result = row.get("receipt").cloned().unwrap_or_else(|| {
        let reserved = row["stage"] == "reserved";
        json!({
            "status": "unknown",
            "code": "orphaned",
            "side_effects_possible": !reserved,
            "text": if reserved { "Delegated worker stopped before starting execution." }
                else { "No durable confirmation from the external Agent. Verify its outcome before continuing." },
        })
    });
    if result["status"] == "unknown" && row["dispatch"].is_object() {
        result["dispatch"] = row["dispatch"].clone();
    }
    result
}

#[derive(Clone)]
pub struct Receipts {
    journal: ScopedJournal,
    tenant: String,
    user: String,
    key: String,
    launch: String,
    run_id: Option<String>,
}

impl Receipts {
    pub fn new(journal: ScopedJournal, principal: &PrincipalContext, key: &str) -> Self {
        Self::for_run(journal, principal, key, None)
    }

    pub fn for_run(
        journal: ScopedJournal,
        principal: &PrincipalContext,
        key: &str,
        run_id: Option<String>,
    ) -> Self {
        Self {
            run_id,
            journal,
            tenant: principal.tenant_id.clone(),
            user: principal.user_id.clone(),
            key: key.into(),
            launch: Uuid::new_v4().to_string(),
        }
    }

    async fn latest(&self, through: i64, decision: &str) -> RuntimeResult<Option<Value>> {
        let query = JournalQuery {
            category: "delegation".into(),
            item: self.key.clone(),
            channel: decision.into(),
            through,
            reverse: true,
            limit: 1,
            ..Default::default()
        };
        self.journal
            .page(&self.tenant, &self.user, query)
            .await?
            .pop()
            .map(|row| {
                let value: Value = serde_json::from_str(&row.body)
                    .map_err(|_| error("Invalid delegation receipt"))?;
                if !value["run_id"].is_null() && value["run_id"] != json!(self.run_id) {
                    return Err(error("Delegation run mismatch"));
                }
                Ok(value)
            })
            .transpose()
    }

    // An older receipt without a run ID can neither authorize a new
    // launch nor confirm a pinned one. Only its private session may do so.
    async fn observed(&self, decision: &str) -> RuntimeResult<Option<Value>> {
        Ok(self
            .latest(i64::MAX, decision)
            .await?
            .filter(|row| row["run_id"] == json!(self.run_id)))
    }

    pub async fn recover(&self) -> RuntimeResult<Value> {
        Ok(self
            .observed("")
            .await?
            .as_ref()
            .map_or_else(unknown, recovered))
    }

    pub async fn recover_request(&self, req: &Request) -> RuntimeResult<Value> {
        if req.run_id != self.run_id {
            return Err(error("Delegation run mismatch"));
        }
        let Some(row) = self.observed("").await? else {
            return Ok(unknown());
        };
        if req.action == "approve" {
            let id = req
                .approval_id
                .as_deref()
                .ok_or_else(|| error("missing approval ID"))?;
            let approved = req
                .approved
                .ok_or_else(|| error("missing approval decision"))?;
            // Legacy ACP launches and workers lost before claiming an
            // approval have no decision to acknowledge or safely retry.
            if row["decision_digest"].is_null() {
                // Match reservation recovery for interrupted launches. A
                // terminal receipt without a decision can only confirm the
                // prompt, never the approval requested here.
                if row.get("receipt").is_none() {
                    return Ok(recovered(&row));
                }
                let mut result = unknown();
                if row["dispatch"].is_object() {
                    result["dispatch"] = row["dispatch"].clone();
                }
                return Ok(result);
            }
            let digest = decision_digest(id, approved, req.answer.as_deref().unwrap_or_default());
            if row["decision_digest"] != digest {
                // A single prompt may ask several questions. Resolve each
                // retry against its own frame, never another decision.
                let earlier = self
                    .observed(&digest)
                    .await?
                    .ok_or_else(|| error("stale or conflicting ACP approval"))?;
                let mut result = recovered(&row);
                if result["status"] == "unknown" {
                    result["dispatch"] = earlier["dispatch"].clone();
                }
                return Ok(result);
            }
        }
        Ok(recovered(&row))
    }

    /// A new worker can observe but never adopt an existing reservation.
    pub async fn reserve(&self, digest: &str) -> RuntimeResult<Option<Value>> {
        self.commit(Some(digest), |_| Ok(())).await
    }

    pub async fn session(&self, session: &str) -> RuntimeResult<()> {
        self.commit(None, |row| {
            if row["stage"] != "reserved" || session.is_empty() {
                return Err(error("ACP session already selected"));
            }
            row["stage"] = json!("session");
            row["session_digest"] = json!(format!("{:x}", Sha256::digest(session)));
            Ok(())
        })
        .await
        .map(drop)
    }

    /// Persist intent before touching the pipe. No recovery path may resend
    /// a frame marked "sending", since a process can die during the write.
    pub async fn begin_dispatch(&self, decision: Option<&str>) -> RuntimeResult<()> {
        self.commit(None, |row| {
            if row["stage"] != "session" {
                return Err(error("ACP session unavailable"));
            }
            match decision {
                None if row["dispatch"]["prompt"].is_null() => {
                    row["dispatch"] = json!({"prompt":"sending"});
                }
                Some(digest)
                    if row["dispatch"]["prompt"] == "sent"
                        && row["dispatch"]["decision"] != "sending"
                        && row["decision_digest"] != digest =>
                {
                    row["decision_digest"] = json!(digest);
                    row["dispatch"]["decision"] = json!("sending");
                }
                _ => return Err(error("ACP frame already dispatched or out of order")),
            }
            Ok(())
        })
        .await
        .map(drop)
    }

    pub async fn dispatched(&self, decision: Option<&str>) -> RuntimeResult<()> {
        self.commit(None, |row| {
            let field = match decision {
                Some(digest) if row["decision_digest"] == digest => "decision",
                None => "prompt",
                _ => return Err(error("ACP decision changed")),
            };
            if row["dispatch"][field] != "sending" {
                return Err(error("ACP frame not pending"));
            }
            row["dispatch"][field] = json!("sent");
            Ok(())
        })
        .await
        .map(drop)
    }

    pub async fn finish(&self, value: &Value) -> RuntimeResult<()> {
        self.commit(None, |row| {
            row["stage"] = json!("finished");
            row["receipt"] = value.clone();
            Ok(())
        })
        .await
        .map(drop)
    }

    pub async fn orphan(&self, reason: &str, side_effects_possible: bool) -> RuntimeResult<()> {
        let value = json!({
            "status": "unknown",
            "code": "orphaned",
            "side_effects_possible": side_effects_possible,
            "text": reason,
        });
        self.finish(&value).await
    }

    pub async fn ack(&self) -> RuntimeResult<()> {
        for _ in 0..32 {
            let rev = self
                .journal
                .load(&self.tenant, &self.user)
                .await?
                .map_or(0, |row| row.0);
            let Some(old) = self.latest(rev, "").await? else {
                return Ok(());
            };
            if old["run_id"] != json!(self.run_id) {
                return Err(error("Delegation run mismatch"));
            }
            if old["stage"] != "finished" {
                return Ok(());
            }
            let mut record = old.clone();
            record["stage"] = json!("acked");
            let entry = JournalEntry {
                category: "delegation".into(),
                seq: rev + 1,
                channel: String::new(),
                item: self.key.clone(),
                body: record.to_string(),
            };
            let batch = JournalBatch {
                expected_revision: rev,
                body: "{}".into(),
                append: vec![entry],
                ..Default::default()
            };
            if self
                .journal
                .compare_and_append(&self.tenant, &self.user, batch)
                .await?
            {
                return Ok(());
            }
            tokio::task::yield_now().await;
        }
        Err(error("ACP receipt storage busy"))
    }

    async fn commit(
        &self,
        launch: Option<&str>,
        change: impl Fn(&mut Value) -> RuntimeResult<()>,
    ) -> RuntimeResult<Option<Value>> {
        for _ in 0..32 {
            let rev = self
                .journal
                .load(&self.tenant, &self.user)
                .await?
                .map_or(0, |row| row.0);
            let mut record = match (self.latest(rev, "").await?, launch) {
                (Some(old), _) if old["run_id"] != json!(self.run_id) => {
                    return Err(error("Delegation run mismatch"))
                }
                (Some(old), Some(digest)) if old["digest"] == digest => {
                    return Ok(Some(recovered(&old)))
                }
                (Some(_), Some(_)) => return Err(error("ACP operation id conflict")),
                (None, Some(digest)) => {
                    json!({"stage":"reserved","digest":digest,"launch":self.launch,"run_id":self.run_id})
                }
                (Some(old), None)
                    if old["launch"] == self.launch
                        && !matches!(old["stage"].as_str(), Some("finished" | "acked")) =>
                {
                    old
                }
                _ => return Err(error("Missing or closed ACP reservation")),
            };
            let last_decision = record["decision_digest"].clone();
            change(&mut record)?;
            let decision = record["decision_digest"].as_str().unwrap_or_default();
            if record["decision_digest"] != last_decision
                && (decision.is_empty() || self.latest(rev, decision).await?.is_some())
            {
                return Err(error("ACP decision was already dispatched"));
            }
            let entry = JournalEntry {
                category: "delegation".into(),
                seq: rev
                    .checked_add(1)
                    .ok_or_else(|| error("ACP journal exhausted"))?,
                channel: decision.into(),
                item: self.key.clone(),
                body: record.to_string(),
            };
            let batch = JournalBatch {
                expected_revision: rev,
                body: "{}".into(),
                append: vec![entry],
                ..Default::default()
            };
            if self
                .journal
                .compare_and_append(&self.tenant, &self.user, batch)
                .await?
            {
                return Ok(None);
            }
            tokio::task::yield_now().await;
        }
        Err(error("ACP receipt storage busy"))
    }

    pub fn approval_digest(&self, id: &str, approved: bool, text: &str) -> String {
        decision_digest(id, approved, text)
    }
}

pub(super) fn unknown() -> Value {
    update(
        "unknown",
        "No durable confirmation from the external Agent. Verify its outcome before continuing.",
    )
}
