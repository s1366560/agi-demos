//! The scheduler, not the model, attests to placement in this chat. An
//! accepted schedule is not delivery and delivery is not a user read receipt.
use super::*;
use agistack_runtime::journal::JournalQuery;

#[derive(Serialize, Deserialize)]
struct Receipt {
    routine_id: String,
    task_id: String,
    message_id: String,
    scheduled_for: Option<i64>,
    at: i64,
    text: String,
    delivered: bool,
}

impl Account {
    pub(super) fn remember_schedule(&mut self, j: &Job, routine: &BotRoutine) -> Result<()> {
        let e = self
            .events
            .last()
            .filter(|e| {
                e.kind == BotKind::Result
                    && e.task_id == j.task.task_id
                    && e.in_chat()
                    && e.to == "user"
                    && e.from == routine.conversation_id
                    && e.conversation_id == routine.conversation_id
                    && e.seq == j.seq
            })
            .ok_or("missing chat delivery record")?;
        let delivered = j.task.routine_id.as_ref() == Some(&routine.id);
        let receipt = Receipt {
            routine_id: routine.id.clone(),
            task_id: e.task_id.clone(),
            message_id: e.message_id.clone(),
            scheduled_for: routine.next_run_at,
            at: e.created_at,
            text: clip(&routine.objective, 120),
            delivered,
        };
        self.additions.push(store::Entry {
            category: "chat_reminder",
            seq: e.seq,
            channel: e.conversation_id.clone(),
            item: routine.id.clone(),
            body: serde_json::to_string(&receipt).map_err(|_| "invalid reminder receipt")?,
        });
        Ok(())
    }
}

impl Runtime {
    pub(crate) async fn reminder_history(
        &self,
        key: &Owner,
        j: &Job,
        cutoff: i64,
        before: i64,
    ) -> Result<Vec<Value>> {
        let rows = self
            .store
            .journal_rows(
                key,
                JournalQuery {
                    category: "chat_reminder".into(),
                    channel: j.task.conversation_id.clone(),
                    after: cutoff,
                    through: before.saturating_sub(1),
                    reverse: true,
                    limit: 8,
                    ..Default::default()
                },
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                let r: Receipt =
                    serde_json::from_str(&row.body).map_err(|_| "invalid reminder history")?;
                if row.item != r.routine_id
                    || row.channel != bot(&j.config.id)
                    || row.seq <= cutoff
                    || row.seq >= before
                {
                    return Err("unrelated reminder receipt".into());
                }
                Ok(
                    json!({"source":"reminder_receipt","seq":row.seq,"task_id":r.task_id,
                "routine_id":r.routine_id,"message_id":r.message_id,"at_ms":r.at,
                "scheduled_for_ms":r.scheduled_for,"text":r.text,
                "reminder_status":if r.delivered {"delivered_to_chat"}else{"scheduled"}}),
                )
            })
            .collect()
    }
}
