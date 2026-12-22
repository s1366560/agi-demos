use super::*;

pub(super) fn allows_artifact(j: &Job) -> bool {
    !j.once_workspace
        && j.depth == 0
        && j.task.memory_receipt.is_none()
        && j.task.control != Some(true)
        && j.task.routine_id.is_none()
        && j.task.conversation_id == bot(&j.config.id)
        && !matches!(j.phase, Phase::Introduce | Phase::Observe)
}

// The model may supply extra fields even when the schema does not offer them.
// Only persist typed diagnostics and identities from this invocation.
fn decision_audit(j: &Job, action: &str, response: &Value, tools: &[Value], used: u32) -> Value {
    let d = &response["arguments"];
    let tool = d["tool"]
        .as_str()
        .filter(|name| action == "tool" && tools.iter().any(|t| t["name"].as_str() == Some(*name)));
    let related = d["task_id"].as_str().filter(|id| {
        matches!(
            action,
            "append"
                | "status"
                | "cancel"
                | "steer"
                | "schedule"
                | "cancel_child"
                | "retry_child"
                | "cancel_and_redelegate"
                | "answer_child"
        ) && j
            .context
            .offered_tasks
            .as_ref()
            .is_some_and(|tasks| tasks.iter().any(|t| t == *id))
    });
    let reply = d["reply_to_question"].as_str().filter(|v| {
        !j.context.offered_questions.is_empty()
            && (matches!(*v, "independent" | "ambiguous")
                || j.context.offered_questions.contains_key(*v))
    });
    let artifact = d["artifact"]["kind"].as_str().filter(|kind| {
        action == "answer" && allows_artifact(j) && matches!(*kind, "page" | "file")
    });
    let team_op = (action == "team_action")
        .then(|| d["team_action"]["op"].as_str())
        .flatten();
    let post_intent = (action == "post_to_group")
        .then(|| {
            d["post_to_group"]["intent"]
                .as_str()
                .or_else(|| d["intent"].as_str())
        })
        .flatten();
    let room_op = (action == "room_action")
        .then(|| d["room_action"]["op"].as_str())
        .flatten();
    let memory_op = (action == "memory_action")
        .then(|| d["memory_action"]["op"].as_str())
        .flatten()
        .filter(|op| matches!(*op, "remember" | "forget" | "recall"));
    json!({
        "action":action,"at":now(),"usage":used,
        "input_tokens":response["input_tokens"].as_u64(),
        "output_tokens":response["output_tokens"].as_u64(),
        "checked":d["verified"].as_bool(),"announce":d["announce"].as_bool(),
        "verification_present":d["verification"].as_str().is_some_and(|s|!s.trim().is_empty()),
        "reminder_permission":d["reminder_permission"].as_str().filter(|s|matches!(*s,"conflict"|"allowed")),
        "tool":tool,"related":related,"reply_to_question":reply,"artifact_kind":artifact,"team_op":team_op,"post_intent":post_intent,"room_op":room_op,"memory_op":memory_op,"observe":j.phase==Phase::Observe,
    })
}

pub(super) use agistack_bot_contracts::decisions::contract;

impl Job {
    // Review useful saved work before restarting discovery. The model may
    // explicitly request more work. A retry never waives outstanding reviews.
    pub(super) fn check_prior_work(&self) -> bool {
        self.context.repository.is_none()
            && matches!(self.phase, Phase::Decide | Phase::Review)
            && self.task.memory_receipt.is_none()
            && !self.context.report
            && self.reviews.is_empty()
            && self.depth == 0
            && (self.steps == 0 && self.task.retry_of.is_some()
                || self.correction() == Some("decision_rejected"))
            && self
                .context
                .archives
                .values()
                .any(|entry| entry.tool == "read")
    }
    pub(super) fn reject_invalid_proposal(&mut self, code: &str) -> bool {
        if !self.inference_started
            || !matches!(self.phase, Phase::Decide | Phase::Review)
            || self.correction().is_some()
        {
            return false;
        }
        // Only model-protocol rejections, never tool errors, policy denials,
        // transport failures or unknown effects. Do not persist raw responses.
        let reason = match code {
            "MULTIPLE_DECISION_CALLS"
            | "NO_DECISION_CALL"
            | "INCOMPLETE_TOOL_CALL"
            | "OUTPUT_LIMIT" => code,
            "Unexpected Bot decision tool"
            | "Malformed Bot decision"
            | "Bot decision does not match its schema" => "INVALID_DECISION_SCHEMA",
            _ => return false,
        };
        self.audit
            .push(json!({"action":"decision_rejected","reason":reason,"at":now()}));
        self.set(BotState::Reviewing, Phase::Review);
        true
    }

    pub(super) fn correction(&self) -> Option<&str> {
        // The context record is persisted between the proposal and the next
        // model reply. Skip the current decision when checking for a loop.
        self.audit
            .iter()
            .rev()
            .find(|row| row["action"] != "context" && row["action"] != "tool")
            .and_then(|row| row["action"].as_str())
            .filter(|a| matches!(*a, "tool_arguments_required" | "decision_rejected"))
    }
}

impl Account {
    pub(super) fn targets(&self, j: &Job) -> Vec<String> {
        if j.task.memory_receipt.is_some() || j.depth >= j.config.max_depth {
            return vec![];
        }
        let Ok(live) = self.active(&j.task.bot_id) else {
            return vec![];
        };
        let mut targets = j
            .config
            .targets
            .iter()
            .filter(|t| {
                live.targets.contains(t)
                    || j.autonomous()
                        && live.autonomous == Some(true)
                        && (t.starts_with("bot:") || t.as_str() == "agent:default")
            })
            .cloned()
            .collect::<Vec<_>>();
        if let Some(r) = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .and_then(|id| self.rooms.get(id))
        {
            if r.archived || !r.members.contains(&j.task.bot_id) {
                return vec![];
            }
            if !j.autonomous() {
                targets.extend(r.members.iter().map(|s| bot(s)));
            }
            targets.retain(|t| {
                t.strip_prefix("bot:")
                    .is_none_or(|id| r.members.iter().any(|m| m == id))
            });
        }
        targets.retain(|t| {
            !j.trail.contains(t)
                && t.strip_prefix("bot:").is_none_or(|id| {
                    id != j.task.bot_id
                        && self
                            .active(id)
                            .is_ok_and(|other| other.private != Some(true))
                })
        });
        targets.sort();
        targets.dedup();
        targets
    }
    pub(super) fn prepare_child(&self, j: &Job, target: &str, objective: String) -> Result<Job> {
        self.prepare_assignment(j, target, objective, Some(j))
    }
    /// An independent Bot may have chosen a different repository than its
    /// coordinator. A retry of that same assignment must preserve the choice.
    pub(super) fn replacement_child(
        &self,
        j: &Job,
        prior: &Job,
        target: &str,
        objective: String,
    ) -> Result<Job> {
        if prior.task.target != target || !prior.autonomous() {
            return self.prepare_child(j, target, objective);
        }
        let child = self.prepare_assignment(j, target, objective, Some(prior))?;
        if prior.workspace_scope.is_some()
            && !child.workspace_matches(self.active(&child.task.bot_id)?)
        {
            return Err("Review workspace changed".into());
        }
        if prior.workspace_scope.is_some() && child.workspace_scope.is_none() {
            return Err("Review workspace unavailable".into());
        }
        Ok(child)
    }
    fn prepare_assignment(
        &self,
        j: &Job,
        target: &str,
        objective: String,
        workspace_source: Option<&Job>,
    ) -> Result<Job> {
        if !self.targets(j).iter().any(|t| t == target)
            || j.depth >= j.config.max_depth
            || self
                .jobs
                .values()
                .filter(|p| p.task.root_task_id == j.task.root_task_id)
                .count()
                >= 63
        {
            return Err("target unavailable or delegation budget exceeded".into());
        }
        let cfg = if let Some(id) = target.strip_prefix("bot:") {
            self.active(id)?.clone()
        } else if target.starts_with("agent:") || target.starts_with("acp:") {
            j.config.clone()
        } else {
            return Err("unsupported target".into());
        };
        let mut child = self.new_job(
            cfg,
            j.auth.clone(),
            j.task.conversation_id.clone(),
            objective,
        );
        if let Some(selection) = &j.acp_selection {
            if target != selection.request.target {
                return Err("ACP recipient changed".into());
            }
            child.acp_selection = Some(selection.clone());
        }
        if let Some(source) = workspace_source {
            child.inherit_workspace(source, target)?;
        } else if !target.starts_with("bot:") || !child.autonomous() || j.workspace_scope.is_none()
        {
            return Err("Independent workspace selection unavailable".into());
        }
        child.depth = j.depth + 1;
        child.config.max_depth = child.config.max_depth.min(j.config.max_depth);
        child.trail = j.trail.clone();
        child.trail.push(target.to_owned());
        child.task.target = target.into();
        child.task.parent_task_id = Some(j.task.task_id.clone());
        child.task.request_id = j.task.request_id.clone();
        child.task.root_task_id = j.task.root_task_id.clone();
        if !target.starts_with("bot:") {
            child.phase = Phase::Bridge("start".into());
        }
        if target.starts_with("agent:") {
            child.agent_run_id = Some(id());
        }
        child.parent_revision = Some(j.context.revision);
        Ok(child)
    }
    fn delegate(&mut self, j: &mut Job, d: &Value) -> Result<()> {
        let assignments = d["assignments"].as_array().ok_or("missing assignments")?;
        if d["action"] == "message"
            && (assignments.len() != 1
                || !assignments[0]["target"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("bot:")))
        {
            return Err("direct message requires a Bot".into());
        }
        let allowed = self.targets(j);
        let existing = self
            .jobs
            .values()
            .filter(|other| other.task.root_task_id == j.task.root_task_id)
            .count();
        if assignments.is_empty()
            || assignments.len() > 8
            || existing + assignments.len() >= 64
            || j.depth >= j.config.max_depth
        {
            return Err("delegation budget exceeded".into());
        }
        let mut planned = vec![];
        let mut seen = std::collections::BTreeSet::new();
        for item in assignments {
            let target = item["target"].as_str().ok_or("missing target")?;
            if !seen.insert(target) {
                return Err("duplicate assignment target".into());
            }
            let objective = j.assignment(item)?;
            self.check_room_delegate_target(j, target)?;
            if !allowed.iter().any(|t| t == target) {
                return Err("target not granted or cycle".into());
            }
            let choose_workspace = item["choose_workspace"] == true;
            // Validate child preparation before gating or dispatching.
            let _ = self.prepare_assignment(
                j,
                target,
                objective.clone(),
                (!choose_workspace).then_some(j),
            )?;
            let required = item["required"] != false
                || target
                    .strip_prefix("bot:")
                    .is_some_and(|id| j.mentions.iter().any(|m| m == id));
            planned.push((target.to_owned(), objective, required, choose_workspace));
        }
        if j.is_private() {
            return self.pause_private_peer_delegate(j, d, planned);
        }
        self.dispatch_planned_delegation(j, d, planned)
    }

    pub(super) fn dispatch_delegation(&mut self, j: &mut Job, proposal: &Value) -> Result<()> {
        let assignments = proposal["assignments"]
            .as_array()
            .ok_or("missing assignments")?;
        let mut planned = Vec::with_capacity(assignments.len());
        for item in assignments {
            let target = item["target"].as_str().ok_or("missing target")?.to_owned();
            let objective = item["objective"]
                .as_str()
                .ok_or("missing objective")?
                .to_owned();
            let required = item["required"].as_bool().unwrap_or(true);
            let choose_workspace = item["choose_workspace"].as_bool().unwrap_or(false);
            planned.push((target, objective, required, choose_workspace));
        }
        self.dispatch_planned_delegation(j, proposal, planned)
    }

    fn dispatch_planned_delegation(
        &mut self,
        j: &mut Job,
        d: &Value,
        planned: Vec<(String, String, bool, bool)>,
    ) -> Result<()> {
        let mut children = Vec::with_capacity(planned.len());
        for (target, objective, required, choose_workspace) in planned {
            let child =
                self.prepare_assignment(j, &target, objective, (!choose_workspace).then_some(j))?;
            children.push((child, required));
        }
        j.plan_reports(d, children.len());
        j.audit.push(json!({"action":"review_plan","at":now(),"report_first":j.report_first,
            "assignments":children.iter().map(|(c,required)|json!({
                "task_id":c.task.task_id,"target":c.task.target,"required":required})).collect::<Vec<_>>()}));
        self.announce_step(j, d);
        for (mut child, required) in children {
            let target = child.task.target.clone();
            let revision = j.delegated_revision(&child.task.objective);
            child.parent_revision = Some(revision);
            j.reviews.insert(
                child.task.task_id.clone(),
                review::Review::new(&child, required, revision),
            );
            let text = child.task.objective.clone();
            self.event(
                &mut child,
                if d["action"] == "message" {
                    BotKind::Message
                } else {
                    BotKind::Delegate
                },
                &text,
                &j.task.target,
                &target,
            );
            self.save(child)
        }
        j.set(BotState::WaitingChildren, Phase::Idle);
        Ok(())
    }
    fn tool(&mut self, j: &mut Job, d: &Value, tools: &[Value]) -> Result<()> {
        let selected = tools.iter().find_map(|t| {
            let name = t["name"].as_str()?;
            (d["tool"] == name).then_some((name, t))
        });
        let Some((name, tool)) = selected.filter(|(_, t)| {
            d["arguments"].is_object()
                && agistack_runtime::validate_json_schema(&t["parameters"], &d["arguments"], "$")
                    .is_ok()
        }) else {
            // The model proposed an action but no tool has run. Rebuild
            // the contract from the live catalog rather than guessing at a
            // target, a path or the shape of the missing input.
            let repeated = j.correction().is_some();
            j.audit.push(json!({"action":"tool_arguments_required","tool":selected.map(|(name,_)|name),"at":now()}));
            if repeated || tools.is_empty() {
                return Err("INCOMPLETE_TOOL_CALL".into());
            }
            j.set(BotState::Reviewing, Phase::Review);
            return Ok(());
        };
        let observation = d["arguments"]["path"]
            .as_str()
            .filter(|_| matches!(name, "write" | "edit" | "patch"))
            .and_then(|path| j.observations.get(path))
            .cloned();
        let mut call = json!({"observation":observation,"tool":name,"arguments":d["arguments"],"workspace":j.config.workspace,
            "allow_network":j.config.allow_network,"binding":tool["binding"],"task_id":j.task.task_id,
            "call_id":id(),"timeout_ms":120_000});
        if name == "bash" && j.autonomous() {
            call["client_sandbox"] = json!(true);
        }
        let live = self.active(&j.task.bot_id)?;
        if !self.permits_tool_for(j, live, name) {
            return Err("tool grant revoked".into());
        }
        let read = is_workspace_read(name);
        let pinned = if j.room_unified_policy && !name.starts_with("mcp__") {
            self.room_tool_pinned(j, name, &tool["binding"])
        } else if j.autonomous() {
            j.binding_matches(name, &tool["binding"])
        } else {
            self.approvals
                .get(&j.config.id)
                .and_then(|v| v.get(name))
                .is_some_and(|saved| {
                    tool["binding"] == *saved
                        && match &j.approval_bindings {
                            Some(original) => original.get(name) == Some(saved),
                            None => live.version == j.config.version,
                        }
                })
        };
        let external = name.starts_with("mcp__") || name == "bash" && j.config.allow_network;
        let private_external = j.is_private() && external;
        let live_preapproved = if j.room_unified_policy {
            self.room_tool_auto_allowed(j, name)
        } else {
            j.autonomous() || live.preapproved.iter().any(|x| x == name)
        };
        let allowed = read
            || !(j.tainted_for_tool() || external && j.context.guarded || private_external)
                && pinned
                && j.config.preapproved.iter().any(|x| x == name)
                && live_preapproved;
        call["automatic"] = json!(allowed && !read);
        self.announce_step(j, d);
        if allowed {
            j.set(BotState::Running, Phase::Tool(call));
        } else {
            j.task.approval_id = Some(id());
            let summary =
                json!({"tool":name,"arguments":d["arguments"],"workspace":j.config.workspace,
                "network":j.config.allow_network,"grant_version":j.config.version,"file_version":call["observation"]["version"]})
                .to_string();
            j.task.approval_text = summary.clone();
            j.set(BotState::WaitingApproval, Phase::Tool(call));
            self.emit(j, BotKind::Approval, &summary);
            self.wake_owner(j, &summary);
        }
        Ok(())
    }
    pub(super) fn announce_step(&mut self, j: &mut Job, d: &Value) {
        let announce = d["announce"].as_bool().unwrap_or(j.steps == 1);
        self.progress(j, d["text"].as_str().unwrap_or_default(), announce);
    }
    pub(super) fn decide(&mut self, j: &mut Job, response: Value, tools: &[Value]) -> Result<()> {
        if j.context.repository.as_ref().is_some_and(|p| !p.accepted) {
            return Err("Repository review is incomplete".into());
        }
        let mut response = response;
        let args = &mut response["arguments"];
        if args["reply_to_question"]
            .as_str()
            .is_some_and(|s| s != "independent")
        {
            // A reply is a routing decision only. Discard any simultaneous
            // proposals and let the original task make its own next decision.
            *args = json!({"action":"append","text":"","reply_to_question":args["reply_to_question"],"task_id":args["task_id"]});
        }
        if args["work_scope"] == "repository"
            && matches!(args["action"].as_str(), Some("tool" | "answer" | "ask"))
        {
            args["action"] = json!("repository_review");
            args["text"] = json!("");
        }
        let d = &response["arguments"];
        let text = d["text"].as_str().unwrap_or("");
        let used = response["usage"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32;
        j.task.tokens = j.task.tokens.saturating_add(used);
        let action = match d["action"].as_str() {
            Some(
                a @ ("answer"
                | "repository_review"
                | "continue"
                | "draft"
                | "read_evidence"
                | "ask"
                | "fail"
                | "delegate"
                | "message"
                | "tool"
                | "append"
                | "status"
                | "cancel"
                | "steer"
                | "update"
                | "wait"
                | "spawn_child"
                | "cancel_child"
                | "cancel_and_redelegate"
                | "retry_child"
                | "answer_child"
                | "read_history"
                | "read_material"
                | "schedule"
                | "propose_memory"
                | "select_workspace"
                | "team_action"
                | "post_to_group"
                | "room_action"
                | "memory_action"),
            ) => a,
            _ => {
                j.audit
                    .push(json!({"action":"invalid_decision","at":now(),"usage":used}));
                return Err("invalid or missing decision".into());
            }
        };
        if matches!(
            action,
            "spawn_child"
                | "cancel_child"
                | "cancel_and_redelegate"
                | "retry_child"
                | "answer_child"
        ) && j.phase != Phase::Observe
        {
            j.audit
                .push(json!({"action":"invalid_observe_action","usage":used,"at":now()}));
            return Err("Decision not available for this phase".into());
        }
        let checking = j.check_prior_work();
        if checking
            && (!matches!(
                action,
                "answer" | "continue" | "ask" | "fail" | "read_evidence"
            ) || !d["artifact"].is_null()
                || !d["memory"].is_null())
            || !checking && action == "continue"
        {
            j.audit
                .push(json!({"action":"invalid_recovery_action","usage":used,"at":now()}));
            return Err("Decision not available for this phase".into());
        }
        // Never promote a private selection to a user supplement on a
        // different task. Its coordinator could then forward it verbatim.
        if j.task.memory_receipt.is_some()
            && (!matches!(
                action,
                "answer" | "ask" | "fail" | "read_history" | "read_material"
            ) || !d["artifact"].is_null())
        {
            j.audit.push(
                json!({"action":"private_memory_restricted","proposed":action,
                "at":now(),"usage":used}),
            );
            return Err("Keep private memory separate from other actions.".into());
        }
        // A project handle attached to a final answer is not a valid choice
        // and provides no evidence of a read. Keep the original task open.
        if action == "answer"
            && j.choosing_workspace()
            && d["workspace_id"].as_str().is_some_and(|v| !v.is_empty())
        {
            j.audit
                .push(json!({"action":"mixed_workspace_answer","at":now(),"usage":used}));
            return self.select_workspace(j, &Value::Null);
        }
        // Never invent recipients or send an incomplete delegation.
        if matches!(j.phase, Phase::Decide | Phase::Review)
            && matches!(action, "delegate" | "message")
            && d["assignments"].as_array().is_none_or(Vec::is_empty)
        {
            j.audit
                .push(json!({"action":"incomplete_delegation","proposed":action,
                "at":now(),"usage":used}));
            j.input.push("No message was sent. Correct the incomplete proposal. For delegate or message, include a nonempty assignments array with target and objective in every item. Use only provided target IDs.".into());
            return Err("Incomplete delegation proposal. No message was sent.".into());
        }
        j.audit
            .push(decision_audit(j, action, &response, tools, used));
        j.steps = j.steps.saturating_add(1);
        if j.phase == Phase::Observe {
            return self.observe(j, d);
        }
        if j.phase == Phase::Introduce && action != "answer" {
            return Err("invalid introduction".into());
        }
        if self.answer_question(j, d)? {
            return Ok(());
        }
        self.adopt_legacy_reviews(j);
        if j.task.retry_of.is_some()
            && !j.reviews.is_empty()
            && matches!(action, "delegate" | "message")
        {
            self.await_review_confirmation(j);
            return Ok(());
        }
        if self.blocked_review(j, action, text) {
            return Ok(());
        }
        if action == "answer" && self.stale_review(j, d) {
            return Ok(());
        }
        match action {
            "select_workspace" => self.select_workspace(j, d)?,
            "repository_review" => self.start_repository(j, d, tools)?,
            "continue" => {
                self.progress(j, text, !text.trim().is_empty());
                j.set(BotState::Reviewing, Phase::Review);
            }
            "read_evidence" => j.select_evidence(d)?,
            "read_material" => self.select_material(j, d)?,
            "read_history" => self.select_history(j, d)?,
            "schedule" => self.schedule_reminder(j, d)?,
            "propose_memory" => self.propose_preference(j, d)?,
            "answer"
                if (j.room_round_sequential || j.room_goal_check) && rooms::is_pass_reply(text) =>
            {
                self.finish(j, BotState::Completed, "[PASS]");
            }
            "answer"
                if d["verified"] == true
                    && !text.trim().is_empty()
                    && d["verification"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty()) =>
            {
                if let Some(artifact) = d.get("artifact").filter(|value| !value.is_null()) {
                    if !allows_artifact(j) {
                        return Err("artifact requires a private user request".into());
                    }
                    self.store_artifact(j, artifact)?;
                }
                self.propose_memory(j, d);
                self.finish(j, BotState::Completed, text);
                if j.task.memory_receipt.is_none() {
                    self.save_summary(j, d);
                }
            }
            "draft" if j.phase == Phase::Decide && !text.trim().is_empty() => {
                j.record(
                    context::Kind::Draft,
                    None,
                    format!("Draft to verify: {text}"),
                );
                j.set(BotState::Reviewing, Phase::Review)
            }
            "answer" => {
                if !text.trim().is_empty() {
                    j.record(
                        context::Kind::Draft,
                        None,
                        format!("Unverified draft: {text}"),
                    );
                }
                self.request_clarification(j,"ANSWER_EVIDENCE_REQUIRED",
                    "未收到完整的验收依据，已保留当前进展。请确认是否继续核对。 / Verification is incomplete. Reply to continue checking.");
            }
            "ask" if !text.is_empty() => {
                j.context.pending_reminder =
                    d["reminder_permission"] == "conflict" && allows_artifact(j);
                j.set(BotState::WaitingInput, Phase::Idle);
                self.emit(j, BotKind::Input, text);
                if !j.context.pending_reminder {
                    j.context.question = self.events.last().map(questions::Question::from_event);
                }
                self.wake_owner(j, text);
            }
            "fail" => self.finish_decision_failure(j, text),
            "delegate" | "message" => self.delegate(j, d)?,
            "tool" => self.tool(j, d, tools)?,
            "team_action" => self.team_action(j, d)?,
            "post_to_group" => self.post_to_group(j, d)?,
            "room_action" => self.room_action(j, d)?,
            "memory_action" => self.memory_action(j, d)?,
            "append" | "status" | "cancel" => self.route_control(j, action, d)?,
            _ => return Err("invalid or unverified decision".into()),
        }
        Ok(())
    }
}
