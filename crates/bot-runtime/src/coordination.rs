//! Owner wakeups and interleaved control turns. Delegation is an outstanding
//! obligation until a peer sends a terminal result or the user reconciles it.
use super::*;
mod observe;

impl Account {
    pub(super) fn progress(&mut self, j: &mut Job, text: &str, announce: bool) {
        if text.trim().is_empty() || text == j.task.progress {
            return;
        }
        self.record_progress(j, text, announce);
    }

    pub(super) fn record_progress(&mut self, j: &mut Job, text: &str, announce: bool) {
        self.record_status(j, text, announce, None);
    }

    fn record_status(&mut self, j: &mut Job, text: &str, announce: bool, code: Option<&str>) {
        j.task.progress_code = code.map(str::to_owned);
        j.task.progress = text.to_owned();
        self.emit(j, BotKind::Progress, text);
        if announce {
            if j.depth == 0 {
                if j.context.initial_progress.is_none() && !text.trim().is_empty() {
                    j.context.initial_progress = Some(clip(text, 768));
                }
                if let Some(e) = self.events.last_mut() {
                    e.visible = Some(true);
                    e.audience = Some(BotAudience::User);
                }
            } else {
                self.wake_owner(j, text);
            }
        } else if j.external() {
            self.observe_peer_activity(j);
        }
    }

    // Coalesce streaming updates. Only the model can decide whether an
    // advance in an Agent's raw output warrants a new message in chat.
    fn observe_peer_activity(&mut self, child: &Job) {
        let Some(owner) = child
            .task
            .parent_task_id
            .as_ref()
            .and_then(|id| self.jobs.get_mut(id))
        else {
            return;
        };
        if owner.task.state == BotState::WaitingChildren && owner.phase == Phase::Idle {
            owner.phase = Phase::Observe;
            owner.due = now().max(owner.last_observed_at + 30_000);
        }
    }

    pub(super) fn wake_owner(&mut self, child: &Job, text: &str) {
        let Some(id) = &child.task.parent_task_id else {
            return;
        };
        let Some(mut parent) = self.jobs.remove(id) else {
            return;
        };
        let state = child.task.state;
        let pending = self
            .jobs
            .values()
            .any(|j| j.task.parent_task_id.as_ref() == Some(id) && !j.task.state.terminal());
        match parent.task.state {
            BotState::WaitingChildren => {
                parent.record(
                    context::Kind::Peer,
                    Some(child.task.task_id.clone()),
                    format!(
                        "{} ({}) {:?}: {}",
                        child.task.target,
                        child.task.task_id,
                        state,
                        clip(text, 12000)
                    ),
                );
                // Report before fencing older observers. A planned first receipt
                // needs no additional inference. Blockers still wake the owner.
                let reported = self.report_receipt(&mut parent, child);
                if !pending && state.terminal() {
                    parent.pending_supplement = false;
                    if self.missing_inherited_review(&parent) {
                        self.await_review_confirmation(&mut parent);
                    } else {
                        parent.set(BotState::Reviewing, Phase::Review);
                    }
                } else if reported && state == BotState::Completed && !parent.pending_supplement {
                    parent.set(BotState::WaitingChildren, Phase::Idle);
                } else if !parent.pending_supplement
                    || parent.phase != Phase::Observe
                    || parent.fence.is_empty()
                {
                    // Preserve any already-running assessment of this supplement.
                    parent.set(BotState::WaitingChildren, Phase::Observe);
                }
            }
            BotState::Cancelling => {
                if state != BotState::Cancelled {
                    self.finish(
                        &mut parent,
                        BotState::Unknown,
                        "A delegated operation may have finished. Verify the outcome before continuing.",
                    );
                } else if !pending {
                    self.finish(&mut parent, BotState::Cancelled, "");
                }
            }
            _ if !parent.task.state.terminal() => {
                parent.record(
                    context::Kind::Peer,
                    Some(child.task.task_id.clone()),
                    format!(
                        "{} ({}) {:?}: {}",
                        child.task.target,
                        child.task.task_id,
                        state,
                        clip(text, 12000)
                    ),
                );
                let payload = match state {
                    BotState::Completed => BotEventPayload::TaskCompleted {
                        result: clip(text, 12000),
                        evidence: child.task.evidence.clone(),
                        changes: child.task.changes.clone(),
                        tokens: child.task.tokens,
                    },
                    BotState::Failed => BotEventPayload::TaskFailed {
                        code: String::new(),
                        message: clip(text, 12000),
                        retryable: !child.task.side_effects_possible.unwrap_or(false),
                        side_effects_possible: child.task.side_effects_possible.unwrap_or(false),
                    },
                    BotState::Cancelled => BotEventPayload::TaskCancelled {
                        reason: clip(text, 12000),
                    },
                    BotState::WaitingInput => BotEventPayload::TaskInputRequired {
                        question_id: child.task.task_id.clone(),
                        prompt: clip(text, 12000),
                    },
                    BotState::WaitingApproval => BotEventPayload::TaskApprovalRequired {
                        approval_id: child.task.approval_id.clone().unwrap_or_default(),
                        text: clip(text, 12000),
                        approval: child.task.approval.clone(),
                        changes: child.task.changes.clone(),
                    },
                    _ => BotEventPayload::TaskOrphaned {
                        reason: clip(text, 12000),
                        last_heartbeat_ms: child.task.last_heartbeat_ms,
                        side_effects_possible: child.task.side_effects_possible.unwrap_or(true),
                    },
                };
                parent.enqueue_coordinator_event(BotDomainEvent {
                    event_id: super::id(),
                    seq: self.seq,
                    idempotency_key: format!(
                        "wake:{}:{:?}:{}",
                        child.task.task_id, state, child.seq
                    ),
                    correlation_id: child.task.root_task_id.clone(),
                    causation_id: Some(child.task.task_id.clone()),
                    conversation_id: child.task.conversation_id.clone(),
                    task_id: child.task.task_id.clone(),
                    parent_task_id: child.task.parent_task_id.clone(),
                    target: child.task.target.clone(),
                    source: child.task.target.clone(),
                    timestamp_ms: now(),
                    payload,
                });
            }
            _ => {
                self.jobs.insert(id.clone(), parent);
                return;
            }
        }
        self.save(parent);
    }

    /// A notification can inform the user or steer a direct child. It may
    /// never finish the parent, issue approvals, or start a second execution.
    pub(super) fn observe(&mut self, j: &mut Job, d: &Value) -> Result<()> {
        let text = d["text"].as_str().unwrap_or_default();
        match d["action"].as_str() {
            Some("wait") => {}
            Some("update") if !text.trim().is_empty() => self.progress(j, text, true),
            Some("steer") if !text.trim().is_empty() && text.len() <= 65536 => {
                let id = d["task_id"].as_str().ok_or("missing task")?;
                let child = self
                    .jobs
                    .get(id)
                    .filter(|x| {
                        x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                            && x.task.request_id == j.task.request_id
                            && x.task.root_task_id == j.task.root_task_id
                            && self.targets(j).contains(&x.task.target)
                            && self.valid(x)
                            && j.context
                                .offered_tasks
                                .as_ref()
                                .is_none_or(|ids| ids.iter().any(|item| item == id))
                    })
                    .ok_or("unrelated child")?
                    .clone();
                if j.audit.iter().any(|row| {
                    row["action"] == "supplement_queued"
                        && row["child"] == id
                        && row["revision"] == j.context.revision
                }) {
                    // Already delivered to a Bot or queued at this Agent's bridge.
                } else if child.task.target.starts_with("acp:") {
                    self.unsupported_steer(j);
                } else {
                    if (j.context.guarded || j.is_strictly_guarded())
                        && !j.context.sources.iter().any(|(&i, s)| {
                            s.user_revision() == Some(j.context.revision)
                                && j.input.get(i).is_some_and(|raw| s.user_excerpt(raw, text))
                        })
                    {
                        return Err("Only the current user supplement can be forwarded".into());
                    }
                    if j.is_private() {
                        let target = child.task.target.clone();
                        let proposal =
                            json!({"phase":"observe","action":"steer","task_id":id,"text":text});
                        let summary = json!({"kind":"peer","action":"steer","target":target,"task_id":id,"text":text});
                        j.coordinator_inbox.clear();
                        j.pending_supplement = false;
                        self.pause_private_peer_observe(j, "steer", &target, proposal, summary)?;
                        self.sync_mission_tasks_with(&j.task.conversation_id, Some(j));
                        return Ok(());
                    }
                    self.apply_observe_steer(j, child, id, text)?;
                }
            }
            Some("spawn_child") => {
                self.ensure_room_not_paused_for_job(j)?;
                let target = d["target"].as_str().ok_or("missing target")?;
                let objective = d["objective"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| (!text.trim().is_empty()).then_some(text))
                    .ok_or("missing objective")?;
                let child = self.prepare_child(j, target, objective.to_string())?;
                if j.is_private() {
                    let proposal = json!({
                        "phase":"observe","action":"spawn_child","target":target,
                        "objective":objective,"text":text,"has_objective":d["objective"].is_string()
                    });
                    let summary = json!({"kind":"peer","action":"spawn_child","target":target,"objective":objective});
                    j.coordinator_inbox.clear();
                    j.pending_supplement = false;
                    self.pause_private_peer_observe(j, "spawn_child", target, proposal, summary)?;
                    self.sync_mission_tasks_with(&j.task.conversation_id, Some(j));
                    return Ok(());
                }
                self.finish_observe_spawn(
                    j,
                    child,
                    target,
                    objective,
                    text,
                    d["objective"].is_string(),
                );
            }
            Some("cancel_child") => {
                let id = d["task_id"].as_str().ok_or("missing task")?;
                let owned = self.jobs.get(id).is_some_and(|x| {
                    x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                        && !x.task.state.terminal()
                });
                if !owned {
                    return Err("unrelated or already terminal child".into());
                }
                self.cancel(id);
                self.record_mission_decision(&j.task.conversation_id, format!("cancel_child {id}"));
                if !text.trim().is_empty() {
                    self.progress(j, text, true);
                }
            }
            Some("cancel_and_redelegate") => {
                self.ensure_room_not_paused_for_job(j)?;
                let old_id = d["task_id"].as_str().ok_or("missing task")?;
                let old = self
                    .jobs
                    .get(old_id)
                    .filter(|x| x.task.parent_task_id.as_ref() == Some(&j.task.task_id))
                    .ok_or("unrelated child")?
                    .clone();
                if old.task.state == BotState::Unknown
                    || old.task.side_effects_possible == Some(true)
                {
                    return Err("verify child outcome before redelegating".into());
                }
                let target = d["target"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&old.task.target)
                    .to_string();
                let objective = d["objective"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&old.task.objective)
                    .to_string();
                // Validate replacement before cancelling or pausing for approval.
                let _ = self.replacement_child(j, &old, &target, objective.clone())?;
                if j.is_private() {
                    let proposal = json!({
                        "phase":"observe","action":"cancel_and_redelegate",
                        "task_id":old_id,"target":target,"objective":objective,"text":text
                    });
                    let summary = json!({"kind":"peer","action":"cancel_and_redelegate","target":target,"task_id":old_id,"objective":objective});
                    j.coordinator_inbox.clear();
                    j.pending_supplement = false;
                    self.pause_private_peer_observe(
                        j,
                        "cancel_and_redelegate",
                        &target,
                        proposal,
                        summary,
                    )?;
                    self.sync_mission_tasks_with(&j.task.conversation_id, Some(j));
                    return Ok(());
                }
                self.apply_observe_redelegate(j, old_id, &old, &target, &objective, text)?;
            }
            Some("retry_child") => {
                self.ensure_room_not_paused_for_job(j)?;
                const MAX_AUTO_RETRIES: u32 = 2;
                let old_id = d["task_id"].as_str().ok_or("missing task")?;
                let old = self
                    .jobs
                    .get(old_id)
                    .filter(|x| x.task.parent_task_id.as_ref() == Some(&j.task.task_id))
                    .ok_or("unrelated child")?
                    .clone();
                if old.task.state != BotState::Failed {
                    return Err("child is not in a retryable state".into());
                }
                if old.task.side_effects_possible == Some(true) {
                    return Err("child may have side effects; human confirmation required".into());
                }
                let next_retry = old.task.retry_count.unwrap_or(0).saturating_add(1);
                if next_retry > MAX_AUTO_RETRIES {
                    return Err("retry budget exhausted".into());
                }
                let target = d["target"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&old.task.target)
                    .to_string();
                let objective = d["objective"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&old.task.objective)
                    .to_string();
                let replacement = self.replacement_child(j, &old, &target, objective.clone())?;
                if j.is_private() {
                    let proposal = json!({
                        "phase":"observe","action":"retry_child",
                        "task_id":old_id,"target":target,"objective":objective,
                        "retry_count":next_retry,"text":text
                    });
                    let summary = json!({"kind":"peer","action":"retry_child","target":target,"task_id":old_id,"objective":objective});
                    j.coordinator_inbox.clear();
                    j.pending_supplement = false;
                    self.pause_private_peer_observe(j, "retry_child", &target, proposal, summary)?;
                    self.sync_mission_tasks_with(&j.task.conversation_id, Some(j));
                    return Ok(());
                }
                self.finish_observe_retry(j, old_id, replacement, next_retry, &objective, text);
            }
            Some("answer_child") if !text.trim().is_empty() && text.len() <= 65536 => {
                let child_id = d["task_id"].as_str().ok_or("missing task")?;
                let child = self
                    .jobs
                    .get(child_id)
                    .filter(|x| {
                        x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                            && x.task.target.starts_with("bot:")
                            && x.task.state == BotState::WaitingInput
                    })
                    .ok_or("child is not waiting for input")?
                    .clone();
                if j.is_private() {
                    let target = child.task.target.clone();
                    let proposal = json!({"phase":"observe","action":"answer_child","task_id":child_id,"text":text});
                    let summary = json!({"kind":"peer","action":"answer_child","target":target,"task_id":child_id,"text":text});
                    j.coordinator_inbox.clear();
                    j.pending_supplement = false;
                    self.pause_private_peer_observe(j, "answer_child", &target, proposal, summary)?;
                    self.sync_mission_tasks_with(&j.task.conversation_id, Some(j));
                    return Ok(());
                }
                self.apply_observe_answer_child(j, child, child_id, text)?;
            }
            _ => return Err("invalid observation".into()),
        }
        j.coordinator_inbox.clear();
        j.pending_supplement = false;
        j.set(BotState::WaitingChildren, Phase::Idle);
        self.sync_mission_tasks_with(&j.task.conversation_id, Some(j));
        Ok(())
    }

    fn unsupported_steer(&mut self, j: &mut Job) {
        let note = "This ACP agent cannot accept changes during a turn. The coordinator will include your update in its review.";
        j.record(context::Kind::Status, None, note.into());
        if j.task.progress_code.as_deref() != Some("acp_steer_unsupported") {
            self.record_status(j, note, j.depth == 0, Some("acp_steer_unsupported"));
        }
    }

    #[cfg(test)]
    pub(super) fn append(&mut self, j: &mut Job, text: &str) -> Result<()> {
        self.append_from(j, text, Some(id()))
    }
    pub(super) fn append_from(
        &mut self,
        j: &mut Job,
        text: &str,
        origin: Option<String>,
    ) -> Result<()> {
        if j.context.billed.is_some() {
            return Err(
                "Resume or cancel the saved model decision before changing this task".into(),
            );
        }
        if j.task.control == Some(true)
            || j.task.blocked_tool.is_some()
            || j.task.state.terminal()
            || matches!(j.task.state, BotState::Unknown | BotState::Cancelling)
        {
            return Err("task cannot accept changes in this state".into());
        }
        if let Some(question) = self.open_question(j) {
            j.record(
                context::Kind::Question,
                Some(question.message_id),
                question.text,
            );
        }
        let kind = if origin.is_some() {
            context::Kind::User
        } else {
            context::Kind::Coordinator
        };
        j.record(kind, origin, format!("Additional instructions: {text}"));
        if j.task.target.starts_with("acp:") {
            self.unsupported_steer(j);
            if let Some(e) = self
                .events
                .last_mut()
                .filter(|e| e.task_id == j.task.task_id && e.kind == BotKind::Progress)
            {
                e.visible = Some(true);
            }
            self.wake_owner(
                j,
                &format!("ACP cannot be steered. Include this in your review: {text}"),
            );
        } else if j.task.target.starts_with("agent:") {
            j.queue_steer(text);
        } else if j.task.state == BotState::WaitingChildren {
            if self.jobs.values().any(|x| {
                x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                    && x.task.target.starts_with("acp:")
                    && !x.task.state.terminal()
            }) {
                self.unsupported_steer(j);
            }
            j.pending_supplement = true;
            j.set(BotState::WaitingChildren, Phase::Observe);
        } else if j.task.state == BotState::WaitingApproval
            && j.task.changes.is_none()
            && (matches!(j.phase, Phase::Tool(_)) || j.pending_peer.is_some())
        {
            // A pending, undispatched tool or peer proposal was made against
            // older requirements. A later click must not authorize the old action.
            let observe_peer = j
                .pending_peer
                .as_ref()
                .is_some_and(|p| p["phase"] == "observe");
            let pending_children = observe_peer
                && self.jobs.values().any(|x| {
                    x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                        && !x.task.state.terminal()
                });
            j.audit.push(
                json!({"action":"approval_superseded","revision":j.context.revision,"at":now()}),
            );
            if pending_children {
                if self.jobs.values().any(|x| {
                    x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                        && x.task.target.starts_with("acp:")
                        && !x.task.state.terminal()
                }) {
                    self.unsupported_steer(j);
                }
                j.pending_supplement = true;
                j.set(BotState::WaitingChildren, Phase::Observe);
            } else {
                j.set(BotState::Planning, Phase::Decide);
            }
        } else if j.task.state == BotState::WaitingInput {
            if j.task.budget_block.is_some() {
                // Recheck the window when resuming with the new requirements.
                j.audit.push(
                    json!({"action":"budget_supplement","revision":j.context.revision,"at":now()}),
                );
            } else if self.missing_inherited_review(j) {
                self.await_review_confirmation(j);
            } else {
                j.set(BotState::Planning, Phase::Decide);
            }
        } else if matches!(j.phase, Phase::Decide | Phase::Review) {
            j.set(BotState::Planning, Phase::Decide);
        }
        Ok(())
    }

    pub(super) fn cancel(&mut self, id: &str) {
        let Some(mut j) = self.jobs.remove(id) else {
            return;
        };
        if j.task.state.terminal()
            || matches!(j.task.state, BotState::Cancelling | BotState::Unknown)
        {
            self.jobs.insert(id.into(), j);
            return;
        }
        let to = j.task.target.clone();
        self.event(&mut j, BotKind::Cancel, "", "user", &to);
        let children = self
            .jobs
            .values()
            .filter(|v| v.task.parent_task_id.as_deref() == Some(id) && !v.task.state.terminal())
            .map(|v| v.task.task_id.clone())
            .collect::<Vec<_>>();
        for child in &children {
            self.cancel(child);
        }
        let uncertain = children
            .iter()
            .any(|id| self.jobs[id].task.state == BotState::Unknown);
        let outstanding = children
            .iter()
            .any(|id| !self.jobs[id].task.state.terminal());
        if uncertain
            || (matches!(j.phase, Phase::Tool(_)) && j.phase.effect() && !j.fence.is_empty())
        {
            self.finish(
                &mut j,
                BotState::Unknown,
                "An operation may have taken effect. Verify before continuing.",
            );
        } else if j.external() && j.task.changes.is_none() && j.task.state != BotState::Accepted {
            j.task.approval_id = None;
            j.task.approval_text.clear();
            j.deadline = now() + 10_000;
            j.set(BotState::Cancelling, Phase::Bridge("cancel".into()));
        } else if outstanding {
            j.set(BotState::Cancelling, Phase::Idle);
        } else {
            self.finish(&mut j, BotState::Cancelled, "");
        }
        self.save(j);
    }

    pub(super) fn finish(&mut self, j: &mut Job, state: BotState, text: &str) {
        j.record_failure(state, text);
        self.publish_outcome(j, state, text)
    }

    pub(super) fn finish_decision_failure(&mut self, j: &mut Job, text: &str) {
        // Model-authored prose is not a trusted provider error or diagnostic.
        j.record_failure(BotState::Failed, "");
        self.publish_outcome(j, BotState::Failed, text)
    }

    pub(super) fn publish_outcome(&mut self, j: &mut Job, state: BotState, text: &str) {
        j.close_steers();
        j.baseline = None;
        for change in j
            .task
            .changes
            .iter_mut()
            .flatten()
            .filter(|c| c.status == "pending")
        {
            change.status = if state == BotState::Unknown {
                "unknown"
            } else {
                "not_applied"
            }
            .into();
        }
        j.set(state, Phase::Idle);
        j.task.result = text.into();
        j.task.approval_id = None;
        j.task.approval_text.clear();
        let kind = match state {
            BotState::Completed => BotKind::Result,
            BotState::Cancelled => BotKind::Cancelled,
            BotState::Unknown => BotKind::Progress,
            _ => BotKind::Failed,
        };
        self.emit(j, kind, text);
        if state == BotState::Completed
            && j.task.parent_task_id.is_none()
            && j.task.control != Some(true)
        {
            self.mark_mission_completed(&j.task.conversation_id, j.context.origin.as_deref());
        }
        self.on_room_job_finished(j, state, text);
        self.flush_cross_room_goal_checks(j);
        self.wake_owner(j, text);
        self.sync_mission_tasks_with(&j.task.conversation_id, Some(j));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private_parent_with_child(child_state: BotState) -> (Account, Job, String) {
        let mut a = Account::default();
        let parent_cfg = BotDefinition {
            id: "priv".into(),
            name: "Secret".into(),
            private: Some(true),
            autonomous: Some(false),
            targets: vec!["bot:helper".into()],
            ..Default::default()
        };
        let helper_cfg = BotDefinition {
            id: "helper".into(),
            name: "Helper".into(),
            ..Default::default()
        };
        a.bots.insert(parent_cfg.id.clone(), parent_cfg.clone());
        a.bots.insert(helper_cfg.id.clone(), helper_cfg.clone());

        let mut parent = a.new_job(parent_cfg, Value::Null, "bot:priv".into(), "check".into());
        let mut child = a.new_job(helper_cfg, Value::Null, "bot:priv".into(), "sub".into());
        child.depth = 1;
        child.task.parent_task_id = Some(parent.task.task_id.clone());
        child.task.request_id = parent.task.request_id.clone();
        child.task.root_task_id = parent.task.root_task_id.clone();
        child.set(child_state, Phase::Idle);
        let child_id = child.task.task_id.clone();
        a.jobs.insert(child_id.clone(), child);

        a.pause_private_peer_observe(
            &mut parent,
            "spawn_child",
            "bot:helper",
            json!({"phase":"observe","action":"spawn_child","target":"bot:helper","objective":"extra"}),
            json!({"kind":"peer","action":"spawn_child","target":"bot:helper"}),
        )
        .unwrap();
        assert_eq!(parent.task.state, BotState::WaitingApproval);
        assert!(parent.pending_peer.is_some());
        (a, parent, child_id)
    }

    #[test]
    fn append_superseding_observe_pending_peer_preserves_waiting_children_when_active() {
        let (mut a, mut parent, _child_id) = private_parent_with_child(BotState::Running);
        a.append_from(&mut parent, "new instruction", Some(id()))
            .unwrap();
        assert_eq!(parent.task.state, BotState::WaitingChildren);
        assert_eq!(parent.phase, Phase::Observe);
        assert!(parent.pending_supplement);
        assert!(parent.pending_peer.is_none());
        assert!(parent.task.approval.is_none());
        assert!(parent.task.approval_id.is_none());
        assert!(parent
            .audit
            .iter()
            .any(|row| row["action"] == "approval_superseded"));
    }

    #[test]
    fn append_superseding_observe_pending_peer_plans_when_no_active_children_remain() {
        let (mut a, mut parent, _child_id) = private_parent_with_child(BotState::Completed);
        a.append_from(&mut parent, "new instruction", Some(id()))
            .unwrap();
        assert_eq!(parent.task.state, BotState::Planning);
        assert_eq!(parent.phase, Phase::Decide);
        assert!(!parent.pending_supplement);
        assert!(parent.pending_peer.is_none());
        assert!(parent.task.approval.is_none());
    }
}
