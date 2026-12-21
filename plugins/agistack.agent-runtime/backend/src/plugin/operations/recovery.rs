//! The host verifies installation witnesses. Only the owner-scoped journal
//! maps them to requests. A witness by itself cannot authorize a generation.
use super::*;
use agistack_harness::runtime::{AgentAdmission, ResumeCheckpoint};
use agistack_plugin_sdk::native::{journal::JournalBatch, ScopedHostApi};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    project: String,
    operation: String,
    session: String,
    attempt: String,
    role: String,
    local: bool,
    turn: u32,
    step: u32,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    upgrades: BTreeMap<String, Pending>,
    #[serde(flatten)]
    other: BTreeMap<String, serde_json::Value>,
}

fn storage() -> RuntimeError {
    error("OPERATION_STORAGE")
}

impl Index {
    fn parse(body: &str) -> RuntimeResult<Self> {
        serde_json::from_str(body).map_err(|_| storage())
    }
    fn due(&self) -> Option<i64> {
        (!self.upgrades.is_empty()).then_some(1)
    }
    fn encode(&self) -> RuntimeResult<String> {
        serde_json::to_string(self).map_err(|_| storage())
    }
}

pub(super) fn due(body: &str) -> RuntimeResult<Option<i64>> {
    Ok(Index::parse(body)?.due())
}

pub(super) fn retire(
    body: &str,
    record: &Record,
    project: &str,
) -> RuntimeResult<(String, Option<i64>)> {
    let mut index = Index::parse(body)?;
    index.upgrades.retain(|_, p| {
        p.attempt != record.attempt
            && !(p.project == project
                && record.cancel_turn == Some(p.turn)
                && record.receipt.session_id.as_ref() == Some(&p.session))
    });
    Ok((index.encode()?, index.due()))
}

pub(super) fn track(
    admission: Option<AgentAdmission>,
    store: &Store,
    record: &Record,
) -> Option<AgentAdmission> {
    // A user membership lookup cannot revalidate a restricted API key.
    if record.sender.is_some()
        || !matches!(
            store.principal.auth_method.as_str(),
            "jwt" | "event_bus" | "local_ipc" | "system"
        )
    {
        return admission;
    }
    let store = store.clone();
    let record = record.clone();
    admission.map(|a| {
        a.on_pause(move |id, turn, step| {
            let store = store.clone();
            let pending = Pending {
                project: store.project.clone(),
                operation: record.receipt.operation_id.clone(),
                session: record.receipt.session_id.clone().unwrap_or_default(),
                attempt: record.attempt.clone(),
                role: store.principal.role.clone(),
                local: matches!(store.principal.auth_method.as_str(), "local_ipc" | "system"),
                turn,
                step,
            };
            async move { index_pause(&store, id, pending).await.is_ok() }
        })
    })
}

async fn index_pause(store: &Store, id: String, pending: Pending) -> RuntimeResult<()> {
    let p = &store.principal;
    for _ in 0..32 {
        let (revision, body) = store
            .journal
            .load(&p.tenant_id, &p.user_id)
            .await?
            .ok_or_else(storage)?;
        let mut index = Index::parse(&body)?;
        index
            .upgrades
            .retain(|_, old| old.project != pending.project || old.session != pending.session);
        index.upgrades.insert(id.clone(), pending.clone());
        let batch = JournalBatch {
            expected_revision: revision,
            due: index.due(),
            body: index.encode()?,
            ..Default::default()
        };
        if store
            .journal
            .compare_and_append(&p.tenant_id, &p.user_id, batch)
            .await?
        {
            return Ok(());
        }
    }
    Err(storage())
}

impl Operations {
    pub(super) fn listen_replacements(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let ops = self.clone();
        let api = host.clone();
        host.on_recovered_replacements(move |ids| {
            let ops = ops.clone();
            let api = api.clone();
            async move {
                let Ok(j) = api.journal("agistack.agent-runtime:write") else {
                    return;
                };
                let ids: BTreeSet<_> = ids.into_iter().collect();
                let mut cursor = None;
                // A restarted turn may wait for approval. Bound the number
                // of live turns across owners and pages, not per journal.
                // The harness still serializes admission by session.
                const MAX_RECOVERIES: usize = 8;
                let mut active = tokio::task::JoinSet::new();
                loop {
                    let Ok((rows, next)) = j.due(1, cursor).await else {
                        break;
                    };
                    for (key, journal) in rows {
                        let Ok(principal) = journal.bound_principal() else {
                            continue;
                        };
                        let Ok(Some((_, body))) = journal.load(&key.tenant, &key.user).await else {
                            continue;
                        };
                        let Ok(index) = Index::parse(&body) else {
                            continue;
                        };
                        for (id, p) in index.upgrades {
                            if p.project != ops.rt.session_project_id()
                                || !ids.contains(&id)
                                || p.role != principal.role
                                || p.local != (principal.auth_method == "local_ipc")
                            {
                                continue;
                            }
                            let store = Store {
                                host: api.clone(),
                                principal: principal.clone(),
                                project: p.project.clone(),
                                journal: journal.clone(),
                            };
                            if active.len() >= MAX_RECOVERIES {
                                let _ = active.join_next().await;
                            }
                            let ops = ops.clone();
                            active.spawn(async move {
                                if let Ok(binding) = store.host.bind_execution(&store.principal) {
                                    let _ = binding.run(ops.restart(&store, &id, p)).await;
                                }
                            });
                        }
                    }
                    if next.is_none() {
                        break;
                    }
                    cursor = next;
                }
                // The host retires installation witnesses on return. Drain
                // admitted work even when a later journal page cannot load.
                while active.join_next().await.is_some() {}
            }
        })
    }

    async fn restart(&self, store: &Store, id: &str, p: Pending) -> RuntimeResult<()> {
        store
            .journal
            .verify_recovery_route("/operations/{id}/review")
            .await?;
        let sid = &p.session;
        let (owner, created) = self.session(store, sid, false).await?;
        let mut record = store
            .lookup(&p.operation)
            .await?
            .filter(|r| {
                r.sender.is_none()
                    && r.receipt.status == Status::Accepted
                    && r.attempt == p.attempt
                    && r.receipt.session_id.as_ref() == Some(sid)
                    && r.session_owner == owner
                    && r.session_created == created
                    && r.cancel_turn.is_none()
            })
            .ok_or_else(storage)?;
        let message = record.receipt.message_id.as_deref().ok_or_else(storage)?;
        let admission = self
            .rt
            .reserve_plugin_input()
            .map_err(|_| storage())?
            .ok_or_else(storage)?;
        if !self
            .live
            .lock()
            .map_err(|_| storage())?
            .insert(p.attempt.clone())
        {
            return Err(storage());
        }
        let _attempt = Attempt(self, p.attempt.clone());
        let tail = self
            .rt
            .load_session(sid)
            .await
            .map_err(|_| storage())?
            .next_seq();
        // A stop can retire this witness between the scan and admission.
        let principal = &store.principal;
        let (_, body) = store
            .journal
            .load(&principal.tenant_id, &principal.user_id)
            .await?
            .ok_or_else(storage)?;
        if Index::parse(&body)?.upgrades.get(id) != Some(&p) {
            return Err(storage());
        }
        let cp = ResumeCheckpoint {
            intervention: None,
            upgrade: Some(id),
            parent_message: message,
            tail,
            turn: p.turn,
            step: p.step,
            revision: record.receipt.revision.ok_or_else(storage)?,
        };
        let fence = InputFence {
            operation_attempt: Some(&record.attempt),
            admission: track(Some(admission), store, &record),
            message_id: message,
            session_created_at_ms: created,
            sender: None,
            authorized: &|| {
                store.authorized() && store.host.require_capability(&owner, "llm:use").is_ok()
            },
        };
        agistack_harness::event_bridge::with_tool_owner(
            sid,
            &store.journal,
            self.rt
                .resume_operation_for_tenant(sid, &owner, record.preset.as_deref(), fence, cp),
        )
        .await
        .map_err(|_| storage())?;
        record.receipt = self.reconcile(store, record.clone()).await?;
        if !matches!(record.receipt.status, Status::Accepted | Status::Running) {
            store.commit(&mut record, None).await?;
        }
        Ok(())
    }
}
