//! Group 3-way zero-echo protocol (`Visible` | `Invite` | `Call`), mention routing,
//! sequential `Everyone` mode (`[PASS]`), `stop_room`, `resume_room`, and member removal.
use super::*;

mod permissions;
mod post;
mod stagnation;

#[cfg(test)]
pub(crate) use stagnation::StagnationOutcome;
pub(crate) use stagnation::{RoomStagnation, StagnationReviewClaim};

pub(crate) fn is_pass_reply(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("[PASS]")
}

fn is_mention_prefix_boundary(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(c) => !c.is_ascii_alphanumeric() && c != '_',
    }
}

fn is_mention_suffix_boundary(next: Option<char>, ascii_token: bool) -> bool {
    match next {
        None => true,
        Some(c) if ascii_token => !c.is_alphanumeric() && c != '_',
        Some(c) => !c.is_ascii_alphanumeric() && c != '_',
    }
}

fn text_has_token_mention(text: &str, token: &str, case_insensitive: bool) -> bool {
    if token.is_empty() {
        return false;
    }
    let ascii_token = token.is_ascii();
    let token_len = token.len();
    for (at_idx, _) in text.match_indices('@') {
        let prev = text[..at_idx].chars().next_back();
        if !is_mention_prefix_boundary(prev) {
            continue;
        }
        let rest = &text[at_idx + 1..];
        let matched = if case_insensitive && ascii_token {
            rest.get(..token_len)
                .is_some_and(|slice| slice.eq_ignore_ascii_case(token))
        } else {
            rest.starts_with(token)
        };
        if !matched {
            continue;
        }
        let after = rest[token_len..].chars().next();
        if is_mention_suffix_boundary(after, ascii_token) {
            return true;
        }
    }
    false
}

fn text_has_broadcast_mention(text: &str) -> bool {
    text_has_token_mention(text, "all", true)
        || text_has_token_mention(text, "everyone", true)
        || text_has_token_mention(text, "所有人", false)
        || text_has_token_mention(text, "全体", false)
}

fn collect_member_mentions(
    text: &str,
    by_name_len: &[(usize, String, String)],
    out: &mut Vec<String>,
) {
    let mut cursor = 0usize;
    for (at_idx, _) in text.match_indices('@') {
        if at_idx < cursor {
            continue;
        }
        let prev = text[..at_idx].chars().next_back();
        if !is_mention_prefix_boundary(prev) {
            continue;
        }
        let rest = &text[at_idx + 1..];
        for (len, name, id) in by_name_len {
            if rest.starts_with(name.as_str()) {
                let after = rest[*len..].chars().next();
                if is_mention_suffix_boundary(after, name.is_ascii()) {
                    if !out.contains(id) {
                        out.push(id.clone());
                    }
                    cursor = at_idx + 1 + *len;
                    break;
                }
            }
        }
    }
}

impl Account {
    pub(crate) fn ordered_active_room_members(&self, room: &BotRoom) -> Vec<String> {
        let mut active = Vec::new();
        if room.members.contains(&room.host_id)
            && self
                .active(&room.host_id)
                .is_ok_and(|b| b.private != Some(true))
        {
            active.push(room.host_id.clone());
        }
        let mut rest: Vec<(String, String)> = room
            .members
            .iter()
            .filter(|id| *id != &room.host_id)
            .filter_map(|id| {
                let b = self.active(id).ok()?;
                (b.private != Some(true)).then(|| (b.name.to_lowercase(), id.clone()))
            })
            .collect();
        rest.sort();
        for (_, id) in rest {
            if !active.contains(&id) {
                active.push(id);
            }
        }
        active
    }

    pub(crate) fn classify_room_mode(
        &self,
        job: &Job,
        kind: BotKind,
        from: &str,
        to: &str,
    ) -> Option<BotRoomMessageKind> {
        if !job.task.conversation_id.starts_with("room:") {
            return None;
        }
        Some(match kind {
            BotKind::Message if from == "user" => BotRoomMessageKind::Invite,
            BotKind::Delegate => BotRoomMessageKind::Call,
            BotKind::Message if from != "user" && to != "user" => BotRoomMessageKind::Call,
            _ => BotRoomMessageKind::Visible,
        })
    }

    pub(crate) fn enqueue_room_message(
        &mut self,
        c: &Caller,
        m: &BotMessage,
        room_id: &str,
        explicit_mentions: &[String],
    ) -> Result<BotReceipt> {
        let room = self
            .rooms
            .get(room_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?
            .clone();
        // Any user message in the room clears stagnation pause, goal waiting_user, and resets streaks.
        self.clear_room_stagnation(room_id);
        self.clear_room_goal_waiting(room_id);
        self.cancel_stale_room_goal_checks(room_id, None, true);

        if let Some(ref task) = m.reply_to {
            let old = self.jobs.remove(task).ok_or("unknown task")?;
            if old.task.conversation_id != m.conversation_id {
                self.jobs.insert(task.clone(), old);
                return Err("wrong conversation".into());
            }
            let member_id = old.task.bot_id.clone();
            if !room.members.contains(&member_id) {
                self.jobs.insert(task.clone(), old);
                return Err("bot unavailable".into());
            }
            let mut followup = false;
            let mut job = if old.task.state.terminal() {
                let cfg = self.active(&member_id)?.clone();
                let mut next = self.new_job(
                    cfg,
                    c.auth.clone(),
                    m.conversation_id.clone(),
                    m.text.clone(),
                );
                next.task.related_task_id = Some(task.clone());
                self.jobs.insert(task.clone(), old);
                next
            } else {
                if !self.valid(&old) {
                    self.jobs.insert(task.clone(), old);
                    return Err("target grant changed".into());
                }
                followup = true;
                old
            };
            if !followup {
                job.context.origin = Some(m.message_id.clone());
            }
            job.mentions.extend(explicit_mentions.iter().cloned());
            let recipient = job.task.target.clone();
            self.event(&mut job, BotKind::Message, &m.text, "user", &recipient);
            if let Some(e) = self.events.last_mut() {
                e.message_id = m.message_id.clone();
                e.room_mode = Some(BotRoomMessageKind::Invite);
                if followup {
                    e.requirements_revision = Some(job.context.revision.saturating_add(1));
                }
            }
            job.last_message_id = Some(m.message_id.clone());
            if followup {
                self.append_from(&mut job, &m.text, Some(m.message_id.clone()))?;
            }
            let receipt = BotReceipt {
                message_id: m.message_id.clone(),
                request_id: job.task.request_id.clone(),
                task_id: job.task.task_id.clone(),
            };
            if !followup && job.task.state == BotState::Accepted {
                self.emit(&mut job, BotKind::Accepted, "");
            }
            self.save(job);
            self.record_mission_requirement(
                &m.conversation_id,
                Some(m.message_id.clone()),
                &m.text,
                !followup,
            );
            return Ok(receipt);
        }

        let active_members = self.ordered_active_room_members(&room);
        if active_members.is_empty() {
            return Err("bot unavailable".into());
        }

        // Parse explicit user mentions: broadcast (@all/@everyone/@所有人/@全体),
        // @<MemberName> in text, and explicit BotMessage.mentions IDs.
        let broadcast = text_has_broadcast_mention(&m.text);
        let mut invited_parallel: Vec<String> = Vec::new();
        if broadcast {
            invited_parallel = active_members.clone();
        } else {
            for id in explicit_mentions {
                if active_members.contains(id) && !invited_parallel.contains(id) {
                    invited_parallel.push(id.clone());
                }
            }
            let mut by_name_len: Vec<(usize, String, String)> = active_members
                .iter()
                .filter_map(|id| {
                    let b = self.bots.get(id)?;
                    (!b.name.is_empty()).then(|| (b.name.len(), b.name.clone(), id.clone()))
                })
                .collect();
            by_name_len.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
            collect_member_mentions(&m.text, &by_name_len, &mut invited_parallel);
        }

        let mode = room.mode.unwrap_or(BotRoomMode::AdminFirst);
        let has_active_admin = active_members
            .first()
            .is_some_and(|first| first == &room.host_id);
        let has_explicit_mentions = !invited_parallel.is_empty();

        let (spawn_now, sequential_tail): (Vec<String>, Vec<String>) = if has_explicit_mentions {
            (invited_parallel, vec![])
        } else if mode == BotRoomMode::AdminFirst && has_active_admin {
            (vec![room.host_id.clone()], vec![])
        } else {
            let mut iter = active_members.into_iter();
            let first = iter.next().ok_or("bot unavailable")?;
            (vec![first], iter.collect())
        };
        let sequential = !sequential_tail.is_empty()
            || (!has_explicit_mentions && (mode == BotRoomMode::Everyone || !has_active_admin));

        let mut jobs = Vec::with_capacity(spawn_now.len());
        for (idx, member_id) in spawn_now.iter().enumerate() {
            let cfg = self.active(member_id)?.clone();
            let mut job = self.new_job(
                cfg,
                c.auth.clone(),
                m.conversation_id.clone(),
                m.text.clone(),
            );
            job.context.origin = Some(m.message_id.clone());
            job.last_message_id = Some(m.message_id.clone());
            job.mentions.extend(explicit_mentions.iter().cloned());
            if idx == 0 && sequential {
                job.room_round_sequential = true;
                job.room_round_queue = sequential_tail.clone();
            }
            jobs.push(job);
        }

        let to = if jobs.len() == 1 && !sequential {
            jobs[0].task.target.clone()
        } else {
            m.conversation_id.clone()
        };
        // Emit exactly ONE user Invite envelope for the room message.
        self.event(&mut jobs[0], BotKind::Message, &m.text, "user", &to);
        if let Some(e) = self.events.last_mut() {
            e.message_id = m.message_id.clone();
            e.room_mode = Some(BotRoomMessageKind::Invite);
            e.visible = Some(true);
            e.audience = Some(BotAudience::User);
        }
        let shared_history_before = jobs[0].history_before;
        jobs[0].last_message_id = Some(m.message_id.clone());
        let receipt = BotReceipt {
            message_id: m.message_id.clone(),
            request_id: jobs[0].task.request_id.clone(),
            task_id: jobs[0].task.task_id.clone(),
        };
        for (idx, mut job) in jobs.into_iter().enumerate() {
            if idx > 0 {
                job.history_before = shared_history_before;
            }
            self.emit(&mut job, BotKind::Accepted, "");
            self.save(job);
        }
        self.record_mission_requirement(
            &m.conversation_id,
            Some(m.message_id.clone()),
            &m.text,
            true,
        );
        Ok(receipt)
    }

    pub(crate) fn on_room_job_finished(&mut self, j: &mut Job, state: BotState, text: &str) {
        let Some(room_id) = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .map(str::to_owned)
        else {
            return;
        };
        // 1) Suppress visible bubble on [PASS] during sequential Everyone rounds or Goal checks.
        if (j.room_round_sequential || j.room_goal_check)
            && state == BotState::Completed
            && is_pass_reply(text)
        {
            if let Some(e) = self
                .events
                .last_mut()
                .filter(|e| e.task_id == j.task.task_id && e.kind == BotKind::Result)
            {
                e.visible = Some(false);
                e.audience = Some(BotAudience::Activity);
                e.room_mode = Some(BotRoomMessageKind::Visible);
            }
        }
        // 2) Ensure room_post_request results appear visibly in the room timeline.
        if j.room_post_request && state == BotState::Completed {
            if let Some(e) = self
                .events
                .last_mut()
                .filter(|e| e.task_id == j.task.task_id && e.kind == BotKind::Result)
            {
                e.visible = Some(true);
                e.audience = Some(BotAudience::User);
                e.room_mode = Some(BotRoomMessageKind::Visible);
            }
        }
        // 3) Hard-signal stagnation check for Bot-to-Bot room relays.
        let paused = self.record_room_stagnation(j, state, text);
        if paused || state == BotState::Cancelled {
            j.room_round_queue.clear();
            return;
        }
        // 4) Advance sequential Everyone queue (if any members remain and room is active/unpaused).
        let remaining = std::mem::take(&mut j.room_round_queue);
        if !remaining.is_empty() {
            if let Some(room) = self
                .rooms
                .get(&room_id)
                .filter(|r| !r.archived && r.idle_paused != Some(true))
                .cloned()
            {
                let mut iter = remaining.into_iter();
                while let Some(next_id) = iter.next() {
                    if !room.members.contains(&next_id) {
                        continue;
                    }
                    let Ok(cfg) = self.active(&next_id).cloned() else {
                        continue;
                    };
                    if cfg.private == Some(true) {
                        continue;
                    }
                    let mut next = self.new_job(
                        cfg,
                        j.auth.clone(),
                        j.task.conversation_id.clone(),
                        j.task.objective.clone(),
                    );
                    next.context.origin = j.context.origin.clone();
                    next.last_message_id = j.last_message_id.clone();
                    next.room_round_sequential = true;
                    next.room_round_queue = iter.collect();
                    // Include the just-emitted prior member reply in the next member's history window.
                    next.history_before = self.seq.saturating_add(1);
                    self.emit(&mut next, BotKind::Accepted, "");
                    self.save(next);
                    break;
                }
            }
        }
        // 5) Trigger Staged Group Goal idle auto-advance / stagnation check when room becomes idle.
        self.on_room_goal_job_finished(&room_id, j, state, text);
    }

    pub(crate) fn inject_room_context(&self, j: &Job, ctx: &mut Value, system: &mut String) {
        let Some(room_id) = j.task.conversation_id.strip_prefix("room:") else {
            return;
        };
        let Some(room) = self.rooms.get(room_id).filter(|r| !r.archived) else {
            return;
        };
        let members: Vec<Value> = self
            .ordered_active_room_members(room)
            .into_iter()
            .filter_map(|id| {
                let b = self.bots.get(&id)?;
                Some(json!({
                    "id": b.id,
                    "name": b.name,
                    "role": b.role,
                    "is_admin": room.host_id == b.id,
                }))
            })
            .collect();
        let mut room_obj = json!({
            "id": room.id,
            "name": room.name,
            "mode": room.mode.unwrap_or_default(),
            "host_id": room.host_id,
            "is_admin": room.host_id == j.config.id,
            "members": members,
        });
        if let Some(notice) = room.notice.as_deref().filter(|s| !s.trim().is_empty()) {
            room_obj["notice"] = json!(notice);
        }
        ctx["room"] = room_obj;
        system.push_str(
            "\nIn a group room, @mentions in your reply text are visual only and trigger zero wakes; use delegate to assign work to room members.",
        );
        if j.room_round_sequential {
            system.push_str(
                "\nYou are taking a sequential group turn. Review prior visible replies in history; if you have nothing new to add, call bot_decide with action=\"answer\", text=\"[PASS]\", verified=true, verification=\"pass\".",
            );
        }
    }

    pub(crate) fn cancel_removed_room_members(
        &mut self,
        room_id: &str,
        old_members: &[String],
        new_members: &[String],
    ) {
        let removed: Vec<&String> = old_members
            .iter()
            .filter(|m| !new_members.contains(m))
            .collect();
        if removed.is_empty() {
            return;
        }
        let conv = format!("room:{room_id}");
        for job in self.jobs.values_mut() {
            if job.task.conversation_id == conv {
                job.room_round_queue.retain(|m| new_members.contains(m));
            }
        }
        let to_cancel: Vec<String> = self
            .jobs
            .values()
            .filter(|j| {
                j.task.conversation_id == conv
                    && !j.task.state.terminal()
                    && removed.iter().any(|m| **m == j.task.bot_id)
            })
            .map(|j| j.task.task_id.clone())
            .collect();
        for tid in to_cancel {
            if let Some(job) = self.jobs.get_mut(&tid) {
                job.room_round_queue.clear();
            }
            self.cancel(&tid);
        }
    }

    pub(crate) fn resume_room(&mut self, cmd: &BotControl, auth: Value) -> Result<String> {
        let raw = if !cmd.task_id.trim().is_empty() {
            cmd.task_id.trim()
        } else {
            cmd.text.as_deref().unwrap_or_default().trim()
        };
        let room_id = raw.strip_prefix("room:").unwrap_or(raw);
        if room_id.is_empty() {
            return Err("missing room_id".into());
        }
        if !self.rooms.get(room_id).is_some_and(|r| !r.archived) {
            return Err("unknown room".into());
        }
        self.clear_room_stagnation(room_id);
        self.enqueue_room_goal_check(room_id, auth);
        self.tick();
        Ok(room_id.to_owned())
    }
}

impl Runtime {
    pub async fn stop_room(&self, caller: &Caller, cmd: BotRoomStopCommand) -> Result<u32> {
        let raw_room = cmd.room_id.trim();
        let room_id = raw_room.strip_prefix("room:").unwrap_or(raw_room);
        if room_id.is_empty() {
            return Err("missing room_id".into());
        }
        let member_filter = cmd
            .member_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_prefix("bot:").unwrap_or(s).to_owned());

        let stopped = self
            .store
            .update(&caller.owner, |a| {
                let room = a
                    .rooms
                    .get(room_id)
                    .filter(|r| !r.archived)
                    .ok_or("unknown room")?
                    .clone();
                if let Some(ref mid) = member_filter {
                    if !room.members.contains(mid) {
                        return Err("unknown room member".into());
                    }
                }
                let conv = format!("room:{room_id}");
                if let Some(ref mid) = member_filter {
                    for job in a.jobs.values_mut() {
                        if job.task.conversation_id == conv {
                            job.room_round_queue.retain(|m| m != mid);
                        }
                    }
                } else {
                    for job in a.jobs.values_mut() {
                        if job.task.conversation_id == conv {
                            job.room_round_queue.clear();
                        }
                    }
                }
                let mut pre_active: Vec<(u32, String, String, String)> = a
                    .jobs
                    .values()
                    .filter(|j| {
                        j.task.conversation_id == conv
                            && !j.task.state.terminal()
                            && !matches!(j.task.state, BotState::Unknown | BotState::Cancelling)
                    })
                    .map(|j| {
                        (
                            j.depth,
                            j.task.task_id.clone(),
                            j.task.bot_id.clone(),
                            j.task.request_id.clone(),
                        )
                    })
                    .collect();
                pre_active.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let targets: Vec<String> = pre_active
                    .iter()
                    .filter(|(_, _, bot_id, _)| {
                        member_filter.as_deref().is_none_or(|mid| bot_id == mid)
                    })
                    .map(|(_, tid, _, _)| tid.clone())
                    .collect();
                let before_events = a.events.len();
                for tid in &targets {
                    if let Some(job) = a.jobs.get_mut(tid) {
                        job.room_round_queue.clear();
                    }
                    a.cancel(tid);
                }
                let mut halted_count = 0u32;
                let mut halted_members: BTreeMap<String, (String, String)> = BTreeMap::new();
                for (_, tid, bot_id, req_id) in pre_active {
                    let halted = a.jobs.get(&tid).is_some_and(|j| {
                        matches!(
                            j.task.state,
                            BotState::Cancelled | BotState::Cancelling | BotState::Unknown
                        )
                    });
                    if halted {
                        if let Some(job) = a.jobs.get_mut(&tid) {
                            job.room_round_queue.clear();
                        }
                        halted_count += 1;
                        halted_members.entry(bot_id).or_insert((tid, req_id));
                    }
                }
                // Suppress empty raw cancel events from this stop_room call, then emit
                // exactly one visible "Stopped" row per halted member.
                for ev in &mut a.events[before_events..] {
                    if ev.conversation_id == conv && ev.kind == BotKind::Cancelled {
                        ev.visible = Some(false);
                        ev.audience = Some(BotAudience::Activity);
                    }
                }
                for (member_id, (task_id, request_id)) in halted_members {
                    let seq = a.tick();
                    let msg_id = id();
                    a.events.push(BotEnvelope {
                        version: VERSION.into(),
                        message_id: msg_id,
                        kind: BotKind::Cancelled,
                        from: bot(&member_id),
                        to: "user".into(),
                        conversation_id: conv.clone(),
                        request_id,
                        task_id: task_id.clone(),
                        parent_task_id: None,
                        root_task_id: task_id,
                        delegation_id: None,
                        reply_to: None,
                        payload: BotPayload {
                            text: "Stopped".into(),
                            ..Default::default()
                        },
                        visible: Some(true),
                        audience: Some(BotAudience::User),
                        room_mode: Some(BotRoomMessageKind::Visible),
                        seq,
                        created_at: now(),
                        ..Default::default()
                    });
                }
                Ok(halted_count)
            })
            .await?;
        self.notify.notify_one();
        Ok(stopped)
    }
}
