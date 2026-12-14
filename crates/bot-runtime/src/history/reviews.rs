//! Historical reviews are reference data only. Reconstruct them from the
//! coordinator's actual plan and direct, completed, private Bot exchanges.
//! Never hydrate a peer job or transfer a receipt into the live review plan.
use super::*;
use std::collections::BTreeSet;

fn accepted(parent: &Job, id: &str, plan: &review::Review) -> bool {
    let revision = parent.context.revision;
    if !plan.required || plan.revision > revision {
        return false;
    }
    if plan.revision == revision {
        return true;
    }
    // A supplement changes the requirements. Include older evidence only
    // when the coordinator expressly accepted it for this exact revision.
    parent
        .audit
        .iter()
        .rev()
        .find(|v| {
            v["action"] == "review_applicability"
                && v["task_id"] == id
                && v["from"] == plan.revision
                && v["to"] == revision
        })
        .is_some_and(|v| v["applies"] == true && v["accepted"] == true)
}

fn matches_answer(view: &Window<'_>, parent: &Job, id: &str, seq: i64, row: &Value) -> bool {
    let task = &parent.task;
    !parent.reviews.is_empty()
        && private(parent)
        && parent.phase == Phase::Idle
        && task.state == BotState::Completed
        && task.task_id == id
        && task.root_task_id == id
        && parent.config.id == view.job.config.id
        && task.bot_id == parent.config.id
        && task.conversation_id == view.job.task.conversation_id
        && row["request_id"] == task.request_id
        && row["from"] == task.target
        && parent.last_message_id.as_deref() == row["message_id"].as_str()
        && parent.history_before > view.cutoff
        && parent.history_before < seq
        && parent.seq > seq
        && parent.seq < view.before
        && task.revision == Some(parent.seq)
}

fn matches_task(event: &BotEnvelope, task: &BotTask) -> bool {
    event.task_id == task.task_id
        && event.parent_task_id == task.parent_task_id
        && event.root_task_id == task.root_task_id
        && event.request_id == task.request_id
        && event.conversation_id == task.conversation_id
        && event.delegation_id.as_ref() == Some(&task.task_id)
        && event.audience == Some(BotAudience::Agent)
}

impl Runtime {
    pub(super) async fn attach_reviews(
        &self,
        view: &Window<'_>,
        a: &Account,
        history: &mut [Value],
    ) -> Result<()> {
        let current = a.targets(view.job);
        if view.job.task.bot_id != view.job.config.id
            || view.job.task.root_task_id != view.job.task.task_id
            || !current.iter().any(|t| t.starts_with("bot:"))
        {
            return Ok(());
        }
        // Explicit reads come last. Attach each receipt once, preferring
        // the selected original over a preview of the same root answer.
        let mut seen = BTreeSet::new();
        for row in history.iter_mut().rev() {
            if row["kind"] != "task.result" && row["source"] != "summary" {
                continue;
            }
            let (Some(id), Some(seq)) = (row["task_id"].as_str(), row["seq"].as_i64()) else {
                continue;
            };
            if id.is_empty()
                || id == view.job.task.task_id
                || seq <= view.cutoff
                || seq >= view.before
                || !seen.insert(id.to_owned())
            {
                continue;
            }
            let archived;
            let parent = if let Some(job) = a.jobs.get(id) {
                job
            } else {
                let Some(closed) = self
                    .store
                    .journal_rows(view.key, view.query("closed", id, view.before, 1))
                    .await?
                    .pop()
                else {
                    continue;
                };
                let Ok(job) = serde_json::from_str::<Job>(&closed.body) else {
                    continue;
                };
                if job.seq != closed.seq {
                    continue;
                }
                archived = job;
                &archived
            };
            if !matches_answer(view, parent, id, seq, row) {
                continue;
            }
            let original = a.targets(parent);
            let full = row["source"] == "related" || row["source"] == "selected_history";
            let mut reviews = vec![];
            for (child, plan) in &parent.reviews {
                let Some(peer) = plan.target.strip_prefix("bot:") else {
                    continue;
                };
                if child.is_empty()
                    || child == id
                    || peer == parent.config.id
                    || a.active(peer).is_err()
                    || !accepted(parent, child, plan)
                    || !original.contains(&plan.target)
                    || !current.contains(&plan.target)
                    || a.jobs.get(child).is_some_and(|j| {
                        j.task.state != BotState::Completed || j.phase != Phase::Idle
                    })
                {
                    continue;
                }
                let Some(task) = self
                    .prior_review_receipt(view, parent, child, peer, seq, a.memory_cutoff(peer))
                    .await?
                else {
                    continue;
                };
                let truncated = !full && task.result.chars().nth(768).is_some();
                let excerpt = if full {
                    task.result
                } else {
                    preview(&task.result)
                };
                reviews.push(json!({
                    "task_id":child,"target":plan.target,"parent_task_id":id,"root_task_id":id,
                    "request_id":parent.task.request_id,"input_revision":plan.revision,
                    "reviewed_revision":parent.context.revision,"state":task.state,
                    "receipt_revision":task.revision,"evidence":excerpt,"truncated":truncated
                }));
            }
            if !reviews.is_empty() {
                row["truncated"] = json!(
                    row["truncated"] == true || reviews.iter().any(|r| r["truncated"] == true)
                );
                row["review_count"] = json!(reviews.len());
                row["reviews"] = Value::Array(reviews);
            }
        }
        Ok(())
    }

    async fn prior_review_receipt(
        &self,
        view: &Window<'_>,
        parent: &Job,
        child: &str,
        peer: &str,
        seq: i64,
        cutoff: i64,
    ) -> Result<Option<BotTask>> {
        // The task projection is written atomically with the actual reply.
        // Do not accept a host paraphrase, a progress report or a foreign ID.
        let Some(row) = self
            .store
            .journal_rows(view.key, view.query("summary", child, seq, 1))
            .await?
            .pop()
        else {
            return Ok(None);
        };
        let Ok(task) = serde_json::from_str::<BotTask>(&row.body) else {
            return Ok(None);
        };
        if task.task_id != child
            || task.bot_id != peer
            || task.target != bot(peer)
            || task.parent_task_id.as_ref() != Some(&parent.task.task_id)
            || task.root_task_id != parent.task.root_task_id
            || task.request_id != parent.task.request_id
            || task.conversation_id != parent.task.conversation_id
            || task.state != BotState::Completed
            || task.revision != Some(row.seq)
            || task.routine_id.is_some()
            || task.control == Some(true)
            || task.result.trim().is_empty()
            || row.seq <= parent.history_before.max(cutoff)
        {
            return Ok(None);
        }
        for first in [true, false] {
            let mut query = view.query("event", child, row.seq, 1);
            query.after = parent.history_before;
            query.reverse = !first;
            let Some(row) = self.store.journal_rows(view.key, query).await?.pop() else {
                return Ok(None);
            };
            let Ok(event) = serde_json::from_str::<BotEnvelope>(&row.body) else {
                return Ok(None);
            };
            if event.seq != row.seq || event.seq <= cutoff || !matches_task(&event, &task) {
                return Ok(None);
            }
            if first {
                if !matches!(event.kind, BotKind::Delegate | BotKind::Message)
                    || event.from != parent.task.target
                    || event.to != task.target
                {
                    return Ok(None);
                }
            } else if event.kind != BotKind::Result
                || event.from != task.target
                || event.to != parent.task.target
                || event.payload.text != task.result
            {
                return Ok(None);
            }
        }
        Ok(Some(task))
    }
}
