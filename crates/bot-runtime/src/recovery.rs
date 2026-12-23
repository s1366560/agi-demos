//! Recovery commands commit the transition and its receipt in one journal CAS.
use super::*;
use agistack_contracts::recovery::{OperationReceipt, OperationStatus};
use sha2::{Digest, Sha256};

pub(super) fn check(ok: bool, message: &str) -> Result<()> {
    ok.then_some(()).ok_or_else(|| message.into())
}

impl Runtime {
    pub async fn control(&self, c: &Caller, cmd: BotControl) -> Result<()> {
        self.submit_control(c, cmd).await.map(|_| ())
    }

    pub async fn submit_control(&self, c: &Caller, cmd: BotControl) -> Result<Option<BotReceipt>> {
        if cmd.action == "read_activity" {
            let revision = cmd.expected_revision.ok_or("missing task revision")?;
            self.read_activity(&c.owner, &cmd.task_id, revision).await?;
            return Ok(None);
        }
        let op = cmd.operation_id.as_deref();
        if let Some(id) = op {
            check(
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|x| x.is_ascii_alphanumeric() || b"-_.".contains(&x)),
                "invalid operation id",
            )?;
        }
        check(
            cmd.text.as_ref().is_none_or(|text| text.len() <= 65536),
            "control text too long",
        )?;
        let digest = format!(
            "control:{:x}",
            Sha256::digest(serde_json::to_vec(&cmd).map_err(|_| "invalid control")?)
        );
        let receipt = self
            .store
            .update_for(&c.owner, op, Some(&cmd.task_id), |a| {
                if let Some((saved, receipt)) = op.and_then(|id| a.receipts.get(id)) {
                    check(saved == &digest, "operation id conflict")?;
                    return Ok(Some(receipt.clone()));
                }
                if cmd.action == "read" {
                    if let (Some(channel), Some(through)) = (&cmd.text, cmd.through_seq) {
                        check(through >= 0 && through <= a.seq, "invalid read cursor")?;
                        check(
                            !channel.is_empty() && channel.len() <= 256,
                            "invalid conversation",
                        )?;
                        let read = a.read.entry(channel.clone()).or_default();
                        *read = (*read).max(through);
                    }
                    return Ok(None);
                }
                if cmd.action == "new_part" {
                    let receipt = a.apply_new_part(&cmd)?;
                    if let Some(id) = op {
                        let seq = a.tick();
                        a.additions.push(store::Entry {
                            category: "receipt",
                            seq,
                            channel: String::new(),
                            item: id.into(),
                            body: serde_json::to_string(&(&digest, &receipt))
                                .map_err(|_| "invalid receipt")?,
                        });
                    }
                    return Ok(Some(receipt));
                }
                if cmd.action == "resume_room" {
                    let room_id = a.resume_room(&cmd, c.auth.clone())?;
                    if let Some(id) = op {
                        let receipt = BotReceipt {
                            message_id: id.into(),
                            request_id: room_id.clone(),
                            task_id: room_id,
                        };
                        let seq = a.tick();
                        a.additions.push(store::Entry {
                            category: "receipt",
                            seq,
                            channel: String::new(),
                            item: id.into(),
                            body: serde_json::to_string(&(&digest, &receipt))
                                .map_err(|_| "invalid receipt")?,
                        });
                        return Ok(Some(receipt));
                    }
                    return Ok(None);
                }
                if matches!(cmd.action.as_str(), "recheck_policy" | "approve") {
                    if let Some(job) = a
                        .jobs
                        .get(&cmd.task_id)
                        .filter(|j| j.task.blocked_tool.is_some())
                    {
                        let topic = job.provider();
                        check(
                            self.ports.authorized(c, topic) && self.ports.ready(c, topic),
                            "tool provider unavailable",
                        )?;
                    }
                }
                // A new peer decision cannot be held for a future activation.
                // Previously accepted operations still return their own receipt
                // above. Local change proposals have no live peer to contact.
                if matches!(cmd.action.as_str(), "approve" | "deny") {
                    if let Some(job) = a.jobs.get(&cmd.task_id).filter(|j| j.awaiting_peer()) {
                        let topic = job.provider();
                        check(
                            self.ports.authorized(c, topic) && self.ports.ready(c, topic),
                            "delegation channel unavailable",
                        )?;
                    }
                }
                let receipt = a.apply_control(c, &cmd)?;
                if let Some(id) = op {
                    let seq = a.tick();
                    a.additions.push(store::Entry {
                        category: "receipt",
                        seq,
                        channel: String::new(),
                        item: id.into(),
                        body: serde_json::to_string(&(&digest, &receipt))
                            .map_err(|_| "invalid receipt")?,
                    });
                }
                Ok(Some(receipt))
            })
            .await?;
        self.notify.notify_one();
        if cmd.action == "new_part" {
            if let Ok(st) = self.status(&c.owner).await {
                self.ports.changed(c, st.revision).await;
            }
        }
        Ok(receipt)
    }

    pub async fn operation(&self, key: &Owner, id: &str) -> Result<OperationReceipt> {
        check(!id.is_empty() && id.len() <= 128, "invalid operation id")?;
        let a = self.store.read(key).await?;
        let before = a.seq.saturating_add(1);
        let saved = match self
            .store
            .page(key, "receipt", "", id, before, 1)
            .await?
            .pop()
        {
            Some(row) => {
                // A reserved historical ID with no recorded receipt cannot be
                // treated as safe to resend.
                let saved = serde_json::from_str::<Option<(String, BotReceipt)>>(&row)
                    .map_err(|_| "storage unavailable")?;
                if saved.is_none() {
                    return Ok(OperationReceipt::new(id, OperationStatus::Unknown));
                }
                saved
            }
            None => a.receipts.get(id).cloned(),
        };
        let Some((digest, r)) = saved else {
            return Ok(OperationReceipt::new(id, OperationStatus::NotFound));
        };
        let task = if let Some(job) = a.jobs.get(&r.task_id) {
            Some(job.task.clone())
        } else {
            self.store
                .page(key, "summary", "", &r.task_id, before, 1)
                .await?
                .pop()
                .map(|body| {
                    serde_json::from_str::<BotTask>(&body).map_err(|_| "storage unavailable")
                })
                .transpose()?
        };
        let mut result = OperationReceipt::new(id, OperationStatus::Unknown);
        if !digest.starts_with("control:") {
            result.message_id = Some(id.into())
        }
        result.task_id = Some(r.task_id);
        result.request_id = Some(r.request_id);
        if let Some(task) = task {
            result.revision = task.revision.and_then(|n| u64::try_from(n).ok());
            result.session_id = Some(task.conversation_id);
            result.failure = task.failure;
            result.successor_id = task.successor_id;
            result.status = match task.state {
                BotState::Accepted => OperationStatus::Accepted,
                BotState::Planning
                | BotState::Running
                | BotState::Reviewing
                | BotState::WaitingChildren => OperationStatus::Running,
                BotState::WaitingInput | BotState::WaitingApproval => OperationStatus::AwaitingUser,
                BotState::Unknown => OperationStatus::Unknown,
                BotState::Cancelled => OperationStatus::Cancelled,
                BotState::Cancelling => OperationStatus::Cancelling,
                BotState::Completed => OperationStatus::Completed,
                BotState::Failed => OperationStatus::Failed,
            }
        }
        Ok(result)
    }
}
impl Account {
    fn apply_control(&mut self, c: &Caller, cmd: &BotControl) -> Result<BotReceipt> {
        let mut j = self.jobs.remove(&cmd.task_id).ok_or("unknown task")?;
        let mut receipt = BotReceipt {
            message_id: cmd.operation_id.clone().unwrap_or_else(id),
            request_id: j.task.request_id.clone(),
            task_id: j.task.task_id.clone(),
        };
        if cmd.action == "retry" {
            if let Some(successor) = &j.task.successor_id {
                receipt.task_id = successor.clone();
                receipt.request_id = j
                    .retry_request_id
                    .clone()
                    .ok_or("missing successor request")?;
                self.jobs.insert(cmd.task_id.clone(), j);
                return Ok(receipt);
            }
        }
        check(
            cmd.expected_revision
                .is_none_or(|expected| Some(expected) == j.task.revision),
            "stale task revision",
        )?;
        let text = cmd.text.as_deref().unwrap_or_default();
        let a = self;
        match cmd.action.as_str() {
            "cancel" if !j.task.state.terminal() && j.task.state != BotState::Unknown => {
                a.jobs.insert(cmd.task_id.clone(), j);
                a.cancel(&cmd.task_id);
                return Ok(receipt);
            }
            "recheck_policy"
                if j.task.state == BotState::WaitingInput && j.task.blocked_tool.is_some() =>
            {
                check(
                    cmd.operation_id.is_some()
                        && cmd.expected_revision.is_some()
                        && cmd.approval_id.is_none()
                        && text.is_empty(),
                    "invalid policy recheck",
                )?;
                let call = j.blocked_call.take().ok_or("missing policy proposal")?;
                check(
                    call["tool"].as_str() == j.task.blocked_tool.as_deref()
                        && j.task.failure.as_ref().is_some_and(|f| {
                            f.effect == agistack_contracts::recovery::EffectStatus::None
                        }),
                    "unverified policy proposal",
                )?;
                j.audit
                    .push(json!({"action":"policy_recheck","call_id":call["call_id"],"at":now()}));
                j.set(BotState::Running, Phase::Tool(call));
                check(a.valid(&j), "workspace or grant changed")?;
                j.auth = c.auth.clone();
            }
            "approve" | "deny" if j.task.state == BotState::WaitingApproval => {
                check(
                    cmd.approval_id.is_some() && cmd.approval_id == j.task.approval_id,
                    "stale approval",
                )?;
                let allow = cmd.action == "approve";
                if allow {
                    if let Some(details) = &j.task.approval {
                        let peer_pending =
                            details.kind == BotApprovalKind::Peer && j.pending_peer.is_some();
                        check(
                            (details.target == j.task.target || peer_pending)
                                && details.kind != BotApprovalKind::Unknown,
                            "unsupported approval",
                        )?;
                        if details.kind == BotApprovalKind::Question {
                            check(!text.trim().is_empty(), "answer required")?;
                        } else {
                            check(text.trim().is_empty(), "unexpected approval answer")?;
                        }
                    }
                    check(
                        a.grants_still_valid_for(&j, a.active(&j.task.bot_id)?),
                        "approval grant changed",
                    )?;
                    if j.task.blocked_tool.is_some() {
                        let Phase::Tool(call) = &mut j.phase else {
                            return Err("missing policy proposal".into());
                        };
                        let challenge = call
                            .as_object_mut()
                            .and_then(|obj| obj.remove("pending_policy"))
                            .filter(Value::is_string)
                            .ok_or("missing policy challenge")?;
                        call["approved_policy"] = challenge;
                        j.auth = c.auth.clone();
                    }
                }
                j.audit
                    .push(json!({"approval":j.task.approval_id,"allowed":allow,"at":now()}));
                if a.resolve_private_peer_approval(&mut j, allow)? {
                    // Resolved Private Bot outbound peer proposal.
                } else if j.task.changes.is_some() {
                    if allow {
                        j.set(BotState::Running, j.phase.clone())
                    } else {
                        a.change_done(&mut j, "rejected");
                    }
                } else if !j.task.target.starts_with("bot:") {
                    j.answer = cmd.text.clone();
                    j.set(BotState::Running, Phase::Bridge(cmd.action.clone()))
                } else if allow {
                    j.set(BotState::Running, j.phase.clone())
                } else {
                    j.record(
                        context::Kind::Approval,
                        None,
                        "Tool permission denied by user".into(),
                    );
                    j.set(BotState::Planning, Phase::Decide)
                }
            }

            "select_workspace" if j.task.state == BotState::WaitingInput => {
                check(
                    cmd.operation_id.is_some()
                        && cmd.expected_revision.is_some()
                        && cmd.approval_id.is_none()
                        && a.valid(&j),
                    "Workspace choice expired",
                )?;
                j.select_offered_workspace(text, true)?;
            }
            "select_target" => a.select_target(&mut j, cmd)?,
            "retry_review" => a.retry_review(&mut j, cmd)?,
            "resume_budget" if j.task.state == BotState::WaitingInput => j.resume_budget(a)?,
            "stop_tracking" if j.task.state == BotState::Unknown => {
                j.task.tracking_stopped = Some(true);
                if let Some(failure) = &mut j.task.failure {
                    failure.actions.retain(|a| {
                        *a != agistack_contracts::recovery::RecoveryAction::StopTracking
                    });
                }
                j.audit.push(json!({"action":"stop_tracking","at":now()}));
            }
            "resolve" if j.task.state == BotState::Unknown => {
                a.reconcile(&mut j, cmd.outcome, text)?
            }
            "retry" if j.task.state == BotState::Failed && j.task.control != Some(true) => {
                check(j.task.parent_task_id.is_none(), "retry via root task")?;
                check(
                    !j.once_workspace,
                    "Start a new request to confirm temporary workspace access",
                )?;
                check(
                    a.workspace_matches_for(&j, a.active(&j.task.bot_id)?) && a.valid(&j),
                    "workspace or grant changed",
                )?;
                check(
                    !a.jobs.values().any(|other| {
                        other.task.root_task_id == j.task.task_id && !other.task.state.terminal()
                    }),
                    "reconcile child outcomes first",
                )?;
                let mut next = Job::new(
                    j.config.clone(),
                    c.auth.clone(),
                    j.task.conversation_id.clone(),
                    j.task.objective.clone(),
                );
                next.approval_bindings = j.approval_bindings.clone();
                next.workspace_scope = j.workspace_scope.clone();
                next.workspace_pinned = j.workspace_pinned;
                next.room_unified_policy = j.room_unified_policy;
                next.task.workspace.clone_from(&j.task.workspace);
                next.acp_selection = j.acp_selection.clone();
                next.mentions = j.mentions.clone();
                check(
                    j.history_before == 0 && a.memory_cutoff(&j.config.id) == 0
                        || j.history_before > a.memory_cutoff(&j.config.id),
                    "private context changed, start a new request",
                )?;
                next.context = j.context.retry();
                next.inherit_read_index(&j);
                next.memory_pins = j.memory_pins.clone();
                next.task.memory_receipt = j.task.memory_receipt.clone();
                next.input = j.input.clone();
                a.inherit_reviews(&mut j, &mut next)?;
                // A previous coordinator's optional progress, peer excerpts
                // and model claims are never proof of a new review.
                if !next.reviews.is_empty() {
                    for (&index, source) in &next.context.sources {
                        if source.peer_or_status() {
                            if let Some(row) = next.input.get_mut(index) {
                                row.clear();
                            }
                        }
                    }
                }
                next.record(context::Kind::Reconciliation, Some(j.task.task_id.clone()), format!("Explicit retry of {}. Prior result: {}. Check prior effects before acting. Never repeat completed actions.",j.task.task_id,clip(&j.task.result,2048)));
                next.task.retry_of = Some(j.task.task_id.clone());
                j.task.successor_id = Some(next.task.task_id.clone());
                j.retry_request_id = Some(next.task.request_id.clone());
                receipt.task_id = next.task.task_id.clone();
                receipt.request_id = next.task.request_id.clone();
                a.emit(&mut next, BotKind::Accepted, "");
                if a.missing_inherited_review(&next) {
                    a.await_review_confirmation(&mut next);
                }
                a.save(next);
            }
            _ => return Err("invalid control or task state".into()),
        }
        a.save(j);
        Ok(receipt)
    }

    fn reconcile(&mut self, j: &mut Job, outcome: Option<BotOutcome>, text: &str) -> Result<()> {
        let outcome = outcome.unwrap_or(BotOutcome::Uncertain);
        check(
            !text.trim().is_empty() || outcome == BotOutcome::Uncertain,
            "evidence required",
        )?;
        j.task.outcome = Some(outcome);
        j.task.evidence = Some(text.into());
        j.audit
            .push(json!({"action":"reconcile","outcome":outcome,"at":now()}));
        j.record(
            context::Kind::Reconciliation,
            None,
            format!("User evidence ({outcome:?}): {text}"),
        );
        if outcome == BotOutcome::Uncertain {
            return Ok(());
        }
        check(
            !self.jobs.values().any(|other| {
                other.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                    && !other.task.state.terminal()
            }),
            "reconcile child outcomes first",
        )?;
        j.task.tracking_stopped = None;
        j.task.failure = None;
        match outcome {
            BotOutcome::Verified if !j.external() => {
                self.active(&j.task.bot_id)?;
                j.set(BotState::Reviewing, Phase::Review)
            }
            // Peer evidence wakes the coordinator. Only its own structured review
            // can produce a final delivery for the user's request.
            BotOutcome::Verified => self.finish(j, BotState::Completed, text),
            BotOutcome::Unsatisfactory | BotOutcome::NotExecuted => {
                self.finish(j, BotState::Failed, text)
            }
            BotOutcome::Uncertain => unreachable!(),
        }
        Ok(())
    }

    fn emit_part_divider(
        &mut self,
        conversation_id: &str,
        request_id: String,
        is_room: bool,
    ) -> (i64, String) {
        let msg_id = id();
        let seq = self.tick();
        self.events.push(BotEnvelope {
            version: VERSION.into(),
            message_id: msg_id.clone(),
            kind: BotKind::Message,
            from: "system".into(),
            to: "user".into(),
            conversation_id: conversation_id.into(),
            request_id,
            task_id: msg_id.clone(),
            parent_task_id: None,
            root_task_id: msg_id.clone(),
            delegation_id: None,
            reply_to: None,
            payload: BotPayload {
                text: "Started a new context part".into(),
                ..Default::default()
            },
            visible: Some(true),
            audience: Some(BotAudience::User),
            room_mode: is_room.then_some(BotRoomMessageKind::Visible),
            seq,
            created_at: now(),
            ..Default::default()
        });
        (seq, msg_id)
    }

    fn apply_new_part(&mut self, cmd: &BotControl) -> Result<BotReceipt> {
        let conv = cmd.task_id.trim();
        let target_arg = cmd.text.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let req_id = cmd.operation_id.clone().unwrap_or_else(id);

        if let Some(bot_id) = conv.strip_prefix("bot:").filter(|s| !s.is_empty()) {
            self.active(bot_id)?;
            if let Some(raw_target) = target_arg {
                let stripped = raw_target.strip_prefix('@').unwrap_or(raw_target);
                let norm = stripped.strip_prefix("bot:").unwrap_or(stripped);
                check(norm == bot_id, "invalid target bot")?;
            }
            let busy = self.jobs.values().any(|j| {
                j.task.conversation_id == conv
                    && j.task.bot_id == bot_id
                    && j.task.parent_task_id.is_none()
                    && !j.task.state.terminal()
            });
            check(
                !busy,
                "Cannot start a new context part while the Bot is busy",
            )?;
            let (seq, msg_id) = self.emit_part_divider(conv, req_id.clone(), false);
            if let Some(def) = self.bots.get_mut(bot_id) {
                def.part_cutoff = Some(seq);
                def.version += 1;
            }
            self.missions.remove(conv);
            return Ok(BotReceipt {
                message_id: msg_id,
                request_id: req_id,
                task_id: conv.to_owned(),
            });
        }

        if let Some(room_id) = conv.strip_prefix("room:").filter(|s| !s.is_empty()) {
            let room = self
                .rooms
                .get(room_id)
                .filter(|r| !r.archived)
                .ok_or("unknown room")?
                .clone();
            let member_busy = |member_id: &str| {
                self.jobs.values().any(|j| {
                    j.task.conversation_id == conv
                        && j.task.bot_id == member_id
                        && !j.task.state.terminal()
                })
            };

            let updated_members: Vec<String> = if let Some(raw_target) = target_arg {
                let stripped = raw_target.strip_prefix('@').unwrap_or(raw_target);
                let norm = stripped.strip_prefix("bot:").unwrap_or(stripped);
                let resolved = if room.members.iter().any(|m| m == norm) {
                    norm.to_owned()
                } else {
                    room.members
                        .iter()
                        .find(|m| {
                            self.active(m)
                                .is_ok_and(|b| b.name.eq_ignore_ascii_case(norm))
                        })
                        .cloned()
                        .ok_or("unknown room member")?
                };
                self.active(&resolved)?;
                check(
                    !member_busy(&resolved),
                    "Cannot start a new context part while the Bot is busy",
                )?;
                vec![resolved]
            } else {
                let idle: Vec<String> = room
                    .members
                    .iter()
                    .filter(|m| self.active(m).is_ok() && !member_busy(m))
                    .cloned()
                    .collect();
                check(
                    !idle.is_empty(),
                    "Cannot start a new context part while all room members are busy",
                )?;
                idle
            };

            let all_active_reset = room
                .members
                .iter()
                .filter(|m| self.active(m).is_ok())
                .all(|m| updated_members.contains(m));

            let (seq, msg_id) = self.emit_part_divider(conv, req_id.clone(), true);
            if let Some(live_room) = self.rooms.get_mut(room_id) {
                let cutoffs = live_room.part_cutoffs.get_or_insert_with(BTreeMap::new);
                for member_id in &updated_members {
                    cutoffs.insert(member_id.clone(), seq);
                }
                live_room.version += 1;
            }
            if all_active_reset {
                self.missions.remove(conv);
                self.room_mission_cutoffs.remove(room_id);
            } else if let Some(ledger_rev) = self.missions.get(conv).map(|l| l.revision) {
                if ledger_rev > 0 {
                    let map = self
                        .room_mission_cutoffs
                        .entry(room_id.to_owned())
                        .or_default();
                    for member_id in &updated_members {
                        map.insert(member_id.clone(), ledger_rev);
                    }
                }
            }
            return Ok(BotReceipt {
                message_id: msg_id,
                request_id: req_id,
                task_id: conv.to_owned(),
            });
        }

        Err("invalid conversation".into())
    }
}
