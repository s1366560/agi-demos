//! Deterministic server-derived Inbox projection and `model_blocked` tracking.
use super::*;

pub(super) fn model_block_code(err: &str) -> Option<&'static str> {
    match err.trim() {
        "MODEL_UNAVAILABLE" | "Model unavailable" => Some("MODEL_UNAVAILABLE"),
        "AUTH_ERROR" => Some("AUTH_ERROR"),
        "INSUFFICIENT_QUOTA" => Some("INSUFFICIENT_QUOTA"),
        "MODEL_BINDING_CHANGED" => Some("MODEL_BINDING_CHANGED"),
        _ => None,
    }
}

fn kind_slug(kind: BotInboxKind) -> &'static str {
    match kind {
        BotInboxKind::Approval => "approval",
        BotInboxKind::Question => "question",
        BotInboxKind::WorkspaceChoice => "workspace_choice",
        BotInboxKind::PolicyBlock => "policy_block",
        BotInboxKind::GoalWaiting => "goal_waiting",
        BotInboxKind::Failed => "failed",
        BotInboxKind::MissingModel => "missing_model",
        BotInboxKind::RoomPaused => "room_paused",
        BotInboxKind::MemoryProposal => "memory_proposal",
        BotInboxKind::Unknown => "unknown",
    }
}

impl Account {
    pub(super) fn track_model_block(
        &mut self,
        bot_id: &str,
        phase: &Phase,
        reply: &Result<(Value, Vec<Value>)>,
    ) {
        if !matches!(
            phase,
            Phase::Decide | Phase::Review | Phase::Introduce | Phase::Observe
        ) {
            return;
        }
        let Some(bot_def) = self.bots.get_mut(bot_id) else {
            return;
        };
        match reply {
            Ok(_) => {
                if bot_def.model_blocked.is_some() {
                    bot_def.model_blocked = None;
                }
            }
            Err(err) => {
                if let Some(code) = model_block_code(err) {
                    bot_def.model_blocked = Some(code.to_owned());
                }
            }
        }
    }

    pub(super) fn sync_model_blocked_on_save(
        &self,
        b: &mut BotDefinition,
        old: Option<&BotDefinition>,
    ) {
        match old {
            Some(prev)
                if prev.provider == b.provider
                    && prev.model == b.model
                    && prev.reasoning == b.reasoning =>
            {
                b.model_blocked = prev.model_blocked.clone();
            }
            _ => {
                b.model_blocked = None;
            }
        }
    }

    fn actor_label(&self, bot_id: &str) -> String {
        self.bots
            .get(bot_id)
            .map(|b| b.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| bot_id.to_owned())
    }

    pub(crate) fn project_inbox(&self) -> BotInbox {
        let mut items = Vec::new();

        for job in self.jobs.values() {
            let t = &job.task;
            if self.bots.get(&t.bot_id).is_none_or(|b| b.archived) {
                continue;
            }
            let room_id = t.conversation_id.strip_prefix("room:").map(str::to_owned);
            if let Some(ref rid) = room_id {
                if self.rooms.get(rid).is_none_or(|r| r.archived) {
                    continue;
                }
            }
            let actor = self.actor_label(&t.bot_id);
            let ts = t.updated_at.max(t.created_at);

            match t.state {
                BotState::WaitingApproval => {
                    let ref_id = t.approval_id.clone().unwrap_or_else(|| t.task_id.clone());
                    let summary = if !t.approval_text.trim().is_empty() {
                        clip(&t.approval_text, 200)
                    } else {
                        clip(&t.objective, 200)
                    };
                    items.push(BotInboxItem {
                        id: format!("{}:{ref_id}", kind_slug(BotInboxKind::Approval)),
                        group: BotInboxGroup::Decide,
                        kind: BotInboxKind::Approval,
                        ref_id,
                        conversation_id: t.conversation_id.clone(),
                        bot_id: Some(t.bot_id.clone()),
                        room_id,
                        task_id: Some(t.task_id.clone()),
                        title: format!("{actor} needs approval"),
                        summary,
                        created_at: ts,
                    });
                }
                BotState::WaitingInput => {
                    if job.context.pending_preference_zh.is_some() {
                        // Surfaced via the pending MemoryProposal item in Suggest.
                        continue;
                    }
                    let (kind, title, summary) =
                        if t.workspace_choices.as_ref().is_some_and(|c| !c.is_empty()) {
                            (
                                BotInboxKind::WorkspaceChoice,
                                format!("{actor} needs a workspace"),
                                clip(&t.objective, 200),
                            )
                        } else if let Some(tool) = t.blocked_tool.as_deref() {
                            let detail = t
                                .failure
                                .as_ref()
                                .map(|f| f.code.clone())
                                .unwrap_or_else(|| clip(&t.objective, 200));
                            (
                                BotInboxKind::PolicyBlock,
                                format!("{actor} blocked on {tool}"),
                                detail,
                            )
                        } else {
                            let q = job
                                .context
                                .question
                                .as_ref()
                                .map(|q| clip(&q.text, 200))
                                .unwrap_or_else(|| clip(&t.objective, 200));
                            (BotInboxKind::Question, format!("{actor} has a question"), q)
                        };
                    let ref_id = t.task_id.clone();
                    items.push(BotInboxItem {
                        id: format!("{}:{ref_id}", kind_slug(kind)),
                        group: BotInboxGroup::Decide,
                        kind,
                        ref_id,
                        conversation_id: t.conversation_id.clone(),
                        bot_id: Some(t.bot_id.clone()),
                        room_id,
                        task_id: Some(t.task_id.clone()),
                        title,
                        summary,
                        created_at: ts,
                    });
                }
                BotState::Failed
                    if t.successor_id.is_none()
                        && t.parent_task_id.is_none()
                        && t.control != Some(true)
                        && t.tracking_stopped != Some(true)
                        && self
                            .activity_reads
                            .get(&t.task_id)
                            .is_none_or(|&rev| t.revision.is_none_or(|r| rev < r)) =>
                {
                    let ref_id = t.task_id.clone();
                    let summary = if !t.result.trim().is_empty() {
                        clip(&t.result, 200)
                    } else {
                        t.failure
                            .as_ref()
                            .map(|f| f.code.clone())
                            .unwrap_or_default()
                    };
                    items.push(BotInboxItem {
                        id: format!("{}:{ref_id}", kind_slug(BotInboxKind::Failed)),
                        group: BotInboxGroup::Fix,
                        kind: BotInboxKind::Failed,
                        ref_id,
                        conversation_id: t.conversation_id.clone(),
                        bot_id: Some(t.bot_id.clone()),
                        room_id,
                        task_id: Some(t.task_id.clone()),
                        title: format!("{actor} failed"),
                        summary,
                        created_at: ts,
                    });
                }
                BotState::Unknown if t.tracking_stopped != Some(true) => {
                    let ref_id = t.task_id.clone();
                    let summary = if !t.result.trim().is_empty() {
                        clip(&t.result, 200)
                    } else {
                        clip(&t.objective, 200)
                    };
                    items.push(BotInboxItem {
                        id: format!("{}:{ref_id}", kind_slug(BotInboxKind::Unknown)),
                        group: BotInboxGroup::Fix,
                        kind: BotInboxKind::Unknown,
                        ref_id,
                        conversation_id: t.conversation_id.clone(),
                        bot_id: Some(t.bot_id.clone()),
                        room_id,
                        task_id: Some(t.task_id.clone()),
                        title: format!("{actor} outcome needs review"),
                        summary,
                        created_at: ts,
                    });
                }
                _ => {}
            }
        }

        for room in self.rooms.values().filter(|r| !r.archived) {
            let conv = format!("room:{}", room.id);
            if let Some(goal) = room
                .goal
                .as_ref()
                .filter(|g| g.status == BotGoalStatus::Active && g.waiting_user)
            {
                let ref_id = goal.id.clone();
                items.push(BotInboxItem {
                    id: format!("{}:{ref_id}", kind_slug(BotInboxKind::GoalWaiting)),
                    group: BotInboxGroup::Decide,
                    kind: BotInboxKind::GoalWaiting,
                    ref_id,
                    conversation_id: conv.clone(),
                    bot_id: Some(room.host_id.clone()),
                    room_id: Some(room.id.clone()),
                    task_id: None,
                    title: clip(&goal.title, 120),
                    summary: clip(&goal.objective, 200),
                    created_at: goal.updated_at.max(goal.created_at),
                });
            }
            if room.idle_paused == Some(true) {
                let ref_id = room.id.clone();
                items.push(BotInboxItem {
                    id: format!("{}:{ref_id}", kind_slug(BotInboxKind::RoomPaused)),
                    group: BotInboxGroup::Fix,
                    kind: BotInboxKind::RoomPaused,
                    ref_id,
                    conversation_id: conv,
                    bot_id: Some(room.host_id.clone()),
                    room_id: Some(room.id.clone()),
                    task_id: None,
                    title: format!("{} paused", room.name),
                    summary: room
                        .idle_pause_reason
                        .clone()
                        .unwrap_or_else(|| "Room paused due to stagnation".into()),
                    created_at: 0,
                });
            }
        }

        for b in self.bots.values().filter(|b| !b.archived && !b.disabled) {
            if let Some(code) = b.model_blocked.as_deref().filter(|s| !s.trim().is_empty()) {
                let ref_id = b.id.clone();
                let created_at = self
                    .jobs
                    .values()
                    .filter(|j| j.task.bot_id == b.id && j.task.state == BotState::Failed)
                    .map(|j| j.task.updated_at)
                    .max()
                    .unwrap_or(0);
                items.push(BotInboxItem {
                    id: format!("{}:{ref_id}", kind_slug(BotInboxKind::MissingModel)),
                    group: BotInboxGroup::Fix,
                    kind: BotInboxKind::MissingModel,
                    ref_id,
                    conversation_id: bot(&b.id),
                    bot_id: Some(b.id.clone()),
                    room_id: None,
                    task_id: None,
                    title: format!("{} model unavailable", b.name),
                    summary: code.to_owned(),
                    created_at,
                });
            }
        }

        for (bot_id, book) in &self.memories {
            if self.bots.get(bot_id).is_none_or(|b| b.archived) {
                continue;
            }
            let actor = self.actor_label(bot_id);
            for entry in book.pending_entries() {
                let ref_id = entry.id.clone();
                let conv = if entry.conversation_id.is_empty() {
                    bot(bot_id)
                } else {
                    entry.conversation_id.clone()
                };
                items.push(BotInboxItem {
                    id: format!("{}:{ref_id}", kind_slug(BotInboxKind::MemoryProposal)),
                    group: BotInboxGroup::Suggest,
                    kind: BotInboxKind::MemoryProposal,
                    ref_id,
                    conversation_id: conv,
                    bot_id: Some(bot_id.clone()),
                    room_id: None,
                    task_id: entry.task_id.clone(),
                    title: format!("{actor} memory suggestion"),
                    summary: clip(&entry.text, 200),
                    created_at: entry.updated_at,
                });
            }
        }

        items.sort_by(|a, b| {
            a.group
                .cmp(&b.group)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut decide_count = 0u32;
        let mut fix_count = 0u32;
        let mut suggest_count = 0u32;
        for item in &items {
            match item.group {
                BotInboxGroup::Decide => decide_count += 1,
                BotInboxGroup::Fix => fix_count += 1,
                BotInboxGroup::Suggest => suggest_count += 1,
            }
        }
        BotInbox {
            count: items.len() as u32,
            decide_count,
            fix_count,
            suggest_count,
            items,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_inbox_skips_failed_and_unknown_jobs_for_archived_or_missing_bots_and_rooms() {
        let mut a = Account::default();
        let active_bot = BotDefinition {
            id: "active".into(),
            name: "Active".into(),
            ..Default::default()
        };
        let archived_bot = BotDefinition {
            id: "old".into(),
            name: "Archived".into(),
            archived: true,
            ..Default::default()
        };
        a.bots.insert(active_bot.id.clone(), active_bot.clone());
        a.bots.insert(archived_bot.id.clone(), archived_bot.clone());
        a.rooms.insert(
            "live-room".into(),
            BotRoom {
                id: "live-room".into(),
                name: "Live".into(),
                host_id: "active".into(),
                members: vec!["active".into()],
                ..Default::default()
            },
        );
        a.rooms.insert(
            "dead-room".into(),
            BotRoom {
                id: "dead-room".into(),
                name: "Dead".into(),
                host_id: "active".into(),
                members: vec!["active".into()],
                archived: true,
                ..Default::default()
            },
        );

        let mut push_job = |def: &BotDefinition, conv: &str, state: BotState| {
            let mut job = Job::new(def.clone(), Value::Null, conv.into(), "work".into());
            job.task.state = state;
            job.task.result = "detail".into();
            let tid = job.task.task_id.clone();
            a.jobs.insert(tid.clone(), job);
            tid
        };

        let keep_failed = push_job(&active_bot, "bot:active", BotState::Failed);
        let keep_unknown = push_job(&active_bot, "room:live-room", BotState::Unknown);
        let _drop_archived_bot_failed = push_job(&archived_bot, "bot:old", BotState::Failed);
        let _drop_archived_bot_unknown = push_job(&archived_bot, "bot:old", BotState::Unknown);
        let _drop_archived_room_failed = push_job(&active_bot, "room:dead-room", BotState::Failed);
        let _drop_archived_room_unknown =
            push_job(&active_bot, "room:dead-room", BotState::Unknown);
        let _drop_missing_room_failed = push_job(&active_bot, "room:missing", BotState::Failed);
        let missing_bot = BotDefinition {
            id: "ghost".into(),
            name: "Ghost".into(),
            ..Default::default()
        };
        let _drop_missing_bot = push_job(&missing_bot, "bot:ghost", BotState::Failed);

        let inbox = a.project_inbox();
        let task_ids: Vec<&str> = inbox
            .items
            .iter()
            .filter_map(|i| i.task_id.as_deref())
            .collect();
        assert_eq!(inbox.count, 2);
        assert!(task_ids.contains(&keep_failed.as_str()));
        assert!(task_ids.contains(&keep_unknown.as_str()));
    }
}
