//! Fence a delegated process before spawning it. A detached ACP session can
//! report a final receipt after a restart only if the adapter durably saw it.
use super::*;
use agistack_plugin_sdk::native::journal::{
    JournalBatch, JournalEntry, JournalQuery, ScopedJournal,
};

#[derive(Clone)]
pub struct Receipts {
    journal: ScopedJournal,
    tenant: String,
    user: String,
    key: String,
    run_id: Option<String>,
}

impl Receipts {
    pub fn new(
        journal: ScopedJournal,
        principal: &PrincipalContext,
        key: &str,
        run_id: Option<String>,
    ) -> Self {
        Self {
            journal,
            tenant: principal.tenant_id.clone(),
            user: principal.user_id.clone(),
            key: key.into(),
            run_id,
        }
    }

    async fn latest(&self, through: i64) -> RuntimeResult<Option<Value>> {
        let query = JournalQuery {
            category: "delegation".into(),
            item: self.key.clone(),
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
                serde_json::from_str(&row.body).map_err(|_| error("Invalid delegation receipt"))
            })
            .transpose()
    }

    pub async fn recover(&self) -> RuntimeResult<Value> {
        let latest = self.latest(i64::MAX).await?;
        Ok(match latest {
            Some(v) if v["run_id"].as_str() != self.run_id.as_deref() => {
                // Legacy receipts had no run binding. A pinned caller can
                // still prove ownership by querying the original private log.
                if !v["run_id"].is_null() {
                    return Err(error("Delegation run mismatch"));
                }
                unknown()
            }
            Some(v) if v.get("receipt").is_some() => v["receipt"].clone(),
            Some(v) if v["stage"] == "reserved" => json!({
                "status": "unknown",
                "code": "orphaned",
                "side_effects_possible": false,
                "text": "Delegated worker stopped before starting execution."
            }),
            Some(_) => json!({
                "status": "unknown",
                "code": "orphaned",
                "side_effects_possible": true,
                "text": "No durable confirmation from the external Agent. Verify its outcome before continuing."
            }),
            None => unknown(),
        })
    }

    /// The same immutable launch parameters may recover a result. A missing
    /// terminal receipt after an interrupted launch must never reopen a process.
    pub async fn reserve(&self, digest: &str) -> RuntimeResult<Option<Value>> {
        self.commit(Some(digest), json!({"stage":"reserved","digest":digest}))
            .await
    }

    pub async fn session(&self, session: &str) -> RuntimeResult<()> {
        self.commit(None, json!({"stage":"session","session":session}))
            .await
            .map(|_| ())
    }

    pub async fn finish(&self, value: &Value) -> RuntimeResult<()> {
        self.commit(None, json!({"stage":"finished","receipt":value}))
            .await
            .map(|_| ())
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
            let Some(old) = self.latest(rev).await? else {
                return Ok(());
            };
            if old["run_id"].as_str() != self.run_id.as_deref() || old["stage"] != "finished" {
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
        mut record: Value,
    ) -> RuntimeResult<Option<Value>> {
        for _ in 0..32 {
            let rev = self
                .journal
                .load(&self.tenant, &self.user)
                .await?
                .map_or(0, |row| row.0);
            let prior = self.latest(rev).await?;
            record["run_id"] = json!(self.run_id);
            if let Some(old) = prior {
                if old["run_id"].as_str() != self.run_id.as_deref() {
                    return Err(error("Delegation run mismatch"));
                }
                if launch.is_some_and(|digest| old["digest"] != digest) {
                    return Err(error("ACP operation id conflict"));
                }
                if launch.is_some() || old["stage"] == "finished" || old["stage"] == "acked" {
                    return Ok(Some(old.get("receipt").cloned().unwrap_or_else(unknown)));
                }
                record["digest"] = old["digest"].clone();
                if let Some(session) = old.get("session") {
                    record["session"] = session.clone()
                }
            } else if launch.is_none() {
                return Err(error("Missing ACP reservation"));
            }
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
                return Ok(None);
            }
            tokio::task::yield_now().await;
        }
        Err(error("ACP receipt storage busy"))
    }
}

pub(super) fn unknown() -> Value {
    update(
        "unknown",
        "No durable confirmation from the external Agent. Verify its outcome before continuing.",
    )
}
