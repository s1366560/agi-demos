//! Preference-only requests carry a real pending selection. A conversational
//! "yes" is not the authenticated versioned memory control.
use super::*;

impl Account {
    pub(crate) fn propose_preference(&mut self, j: &mut Job, d: &Value) -> Result<()> {
        if j.steps != 1
            || j.phase != Phase::Decide
            || j.context.template_generation != Some(2)
            || !private_job(j)
            || j.task.retry_of.is_some()
            || j.task.memory_receipt.is_some()
            || !j.reviews.is_empty()
            || !j.input.is_empty()
            || !d["artifact"].is_null()
            || d["verified"] != true
            || d["verification"]
                .as_str()
                .is_none_or(|v| v.trim().is_empty())
        {
            return Err(
                "A private preference needs a checked selection in a new private request".into(),
            );
        }
        self.propose_memory(j, d);
        let ack = j
            .task
            .memory_receipt
            .as_ref()
            .ok_or("missing preference selection")?;
        let zh = d["locale"] != "en";
        j.task.control = Some(true);
        match ack.status {
            BotMemoryStatus::Pending => {
                j.context.pending_preference_zh = Some(zh);
                j.set(BotState::WaitingInput, Phase::Idle);
                self.emit(
                    j,
                    BotKind::Input,
                    if zh {
                        "请核对下方偏好，确认后才会保存。"
                    } else {
                        "Review the preference below to save it."
                    },
                );
            }
            BotMemoryStatus::Saved => self.finish(
                j,
                BotState::Completed,
                if zh {
                    "这项私人偏好已保存。"
                } else {
                    "This preference is already saved."
                },
            ),
            _ => self.finish(
                j,
                BotState::Failed,
                if zh {
                    "偏好未保存。请检查选择的原文和记忆容量。"
                } else {
                    "Not saved. Check the selected text and memory capacity."
                },
            ),
        }
        Ok(())
    }

    pub(super) fn settle_preferences(&mut self, bot_id: &str, outcome: &BotMemoryReceipt) {
        let ids: Vec<_> = self
            .jobs
            .iter()
            .filter(|(_, j)| {
                j.task.bot_id == bot_id
                    && j.task.state == BotState::WaitingInput
                    && j.context.pending_preference_zh.is_some()
                    && j.task.memory_receipt.as_ref().is_some_and(|r| {
                        r.id == outcome.id
                            && r.status == BotMemoryStatus::Pending
                            && r.version.checked_add(1) == Some(outcome.version)
                    })
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in ids {
            let Some(mut j) = self.jobs.remove(&key) else {
                continue;
            };
            let zh = j.context.pending_preference_zh.take().unwrap_or(true);
            j.task.memory_receipt = Some(outcome.clone());
            j.audit
                .push(json!({"action":"preference_control","status":outcome.status,"at":now()}));
            if outcome.status == BotMemoryStatus::Saved {
                self.finish(
                    &mut j,
                    BotState::Completed,
                    if zh {
                        "已保存这项私人偏好。"
                    } else {
                        "Private preference saved."
                    },
                );
            } else {
                self.finish(
                    &mut j,
                    BotState::Cancelled,
                    if zh {
                        "已忽略，未保存。"
                    } else {
                        "Dismissed without saving."
                    },
                );
            }
            self.save(j);
        }
    }
}
