use super::*;

pub(super) fn allows_artifact(j: &Job) -> bool {
    j.depth == 0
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
            "append" | "status" | "cancel" | "steer" | "schedule"
        ) && j
            .context
            .offered_tasks
            .as_ref()
            .is_some_and(|tasks| tasks.iter().any(|t| t == *id))
    });
    let artifact = d["artifact"]["kind"].as_str().filter(|kind| {
        action == "answer" && allows_artifact(j) && matches!(*kind, "page" | "file")
    });
    json!({
        "action":action,"at":now(),"usage":used,
        "input_tokens":response["input_tokens"].as_u64(),
        "output_tokens":response["output_tokens"].as_u64(),
        "checked":d["verified"].as_bool(),"announce":d["announce"].as_bool(),
        "verification_present":d["verification"].as_str().is_some_and(|s|!s.trim().is_empty()),
        "reminder_permission":d["reminder_permission"].as_str().filter(|s|matches!(*s,"conflict"|"allowed")),
        "tool":tool,"related":related,"artifact_kind":artifact,"observe":j.phase==Phase::Observe,
    })
}

pub(super) fn contract(observe: bool, direct: bool) -> Value {
    if observe {
        return json!({"name":"bot_decide","description":"Assess this change without ending the request.",
            "parameters":{"type":"object","required":["action","text"],"properties":{
                "action":{"type":"string","enum":["wait","update","steer"]},
                "task_id":{"type":"string"},"text":{"type":"string"}}}});
    }
    if direct {
        return json!({"name":"bot_decide","description":"Return a checked result, ask a question, or explain a failure.",
            "parameters":{"type":"object","required":["action","text","verified","verification"],
            "properties":{"action":{"type":"string","enum":["answer","ask","fail"]},
             "text":{"type":"string"},"verified":{"type":"boolean"},"verification":{"type":"string"},
             "memory":{"type":"string"}}}});
    }
    json!({"name":"bot_decide","description":"Choose a single next action or verify and deliver.",
    "parameters":{"type":"object","required":["action","text"],"properties":{
        "action":{"type":"string","enum":["answer","ask","fail","message","delegate","tool","append","status","cancel"]},
        "text":{"type":"string"},"announce":{"type":"boolean"},"verified":{"type":"boolean"},"verification":{"type":"string"},
        "report_first":{"type":"string","enum":["zh","en","off"],"description":"For parallel delegation: announce the first receipt in the user's language when requested or useful."},
        "memory":{"type":"string"},"task_id":{"type":"string"},"tool":{"type":"string"},
        "arguments":{"type":"object"},"assignments":{"type":"array","description":"Required for delegate and message. One entry per allowed target.","minItems":1,"items":{
            "type":"object","required":["target","objective"],
            "properties":{"target":{"type":"string"},"objective":{"type":"string"},
                "required":{"type":"boolean","description":"Defaults to true. False only for an explicitly optional contribution."}}}}
    }}})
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
            .filter(|t| live.targets.contains(t))
            .cloned()
            .collect::<Vec<_>>();
        if let Some(r) = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .and_then(|id| self.rooms.get(id))
        {
            if !r.archived && r.members.contains(&j.task.bot_id) {
                targets.extend(r.members.iter().map(|s| bot(s)));
            }
        }
        targets.retain(|t| !j.trail.contains(t));
        targets.sort();
        targets.dedup();
        targets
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
        let mut children = vec![];
        let mut seen = std::collections::BTreeSet::new();
        for item in assignments {
            let target = item["target"].as_str().ok_or("missing target")?;
            if !seen.insert(target) {
                return Err("duplicate assignment target".into());
            }
            let objective = j.assignment(item)?;
            if !allowed.iter().any(|t| t == target) {
                return Err("target not granted or cycle".into());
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
            child.depth = j.depth + 1;
            child.config.max_depth = child.config.max_depth.min(j.config.max_depth);
            child.deadline = child.deadline.min(j.deadline);
            child.trail = j.trail.clone();
            child.trail.push(target.to_owned());
            child.task.target = target.into();
            child.task.parent_task_id = Some(j.task.task_id.clone());
            child.task.request_id = j.task.request_id.clone();
            child.task.root_task_id = j.task.root_task_id.clone();
            if !target.starts_with("bot:") {
                child.phase = Phase::Bridge("start".into());
            }
            let required = item["required"] != false
                || target
                    .strip_prefix("bot:")
                    .is_some_and(|id| j.mentions.iter().any(|m| m == id));
            children.push((child, required))
        }
        j.plan_reports(d, children.len());
        j.audit.push(json!({"action":"review_plan","at":now(),"report_first":j.report_first,
            "assignments":children.iter().map(|(c,required)|json!({
                "task_id":c.task.task_id,"target":c.task.target,"required":required})).collect::<Vec<_>>()}));
        self.announce_step(j, d);
        for (mut child, required) in children {
            let target = child.task.target.clone();
            j.reviews.insert(
                child.task.task_id.clone(),
                review::Review {
                    target: target.clone(),
                    required,
                    revision: j.context.revision,
                },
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
        let name = d["tool"].as_str().ok_or("missing tool")?;
        let tool = tools
            .iter()
            .find(|t| t["name"] == name)
            .ok_or("unavailable tool")?;
        if !d["arguments"].is_object() {
            return Err("invalid tool arguments".into());
        }
        let observation = d["arguments"]["path"]
            .as_str()
            .filter(|_| matches!(name, "write" | "edit" | "patch"))
            .and_then(|path| j.observations.get(path))
            .cloned();
        let mut call = json!({"observation":observation,"tool":name,"arguments":d["arguments"],"workspace":j.config.workspace,
            "allow_network":j.config.allow_network,"binding":tool["binding"],"task_id":j.task.task_id,
            "call_id":id(),"timeout_ms":(j.deadline-now()).clamp(1,120000)});
        let live = self.active(&j.task.bot_id)?;
        if !j.permits_tool(live, name) {
            return Err("tool grant revoked".into());
        }
        let read = is_workspace_read(name);
        let pinned = self
            .approvals
            .get(&j.config.id)
            .and_then(|v| v.get(name))
            .is_some_and(|saved| {
                tool["binding"] == *saved
                    && match &j.approval_bindings {
                        Some(original) => original.get(name) == Some(saved),
                        None => live.version == j.config.version,
                    }
            });
        let external = name.starts_with("mcp__") || name == "bash" && j.config.allow_network;
        let allowed = read
            || !(j.tainted_for_tool() || external && j.context.guarded)
                && pinned
                && j.config.preapproved.iter().any(|x| x == name)
                && live.preapproved.iter().any(|x| x == name);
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
    fn announce_step(&mut self, j: &mut Job, d: &Value) {
        let announce = d["announce"].as_bool().unwrap_or(j.steps == 1);
        self.progress(j, d["text"].as_str().unwrap_or_default(), announce);
    }
    pub(super) fn decide(&mut self, j: &mut Job, response: Value, tools: &[Value]) -> Result<()> {
        let d = &response["arguments"];
        let text = d["text"].as_str().unwrap_or("");
        let used = response["usage"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32;
        j.task.tokens = j.task.tokens.saturating_add(used);
        let action = match d["action"].as_str() {
            Some(
                a @ ("answer" | "ask" | "fail" | "delegate" | "message" | "tool" | "append"
                | "status" | "cancel" | "steer" | "update" | "wait" | "read_history"
                | "read_material" | "schedule" | "propose_memory"),
            ) => a,
            _ => {
                j.audit
                    .push(json!({"action":"invalid_decision","at":now(),"usage":used}));
                return Err("invalid or missing decision".into());
            }
        };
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
        // A malformed proposal can still incur a charge. Keep guidance for a
        // user-confirmed successor, without initiating a second paid call.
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
        j.steps += 1;
        if j.task.tokens > j.config.token_budget {
            return Err("token budget exceeded".into());
        }
        if j.phase == Phase::Observe {
            return self.observe(j, d);
        }
        if j.phase == Phase::Introduce && action != "answer" {
            return Err("invalid introduction".into());
        }
        self.adopt_legacy_reviews(j);
        if self.blocked_review(j, action, text) {
            return Ok(());
        }
        if action == "answer" && self.stale_review(j, d) {
            return Ok(());
        }
        match action {
            "read_material" => self.select_material(j, d)?,
            "read_history" => self.select_history(j, d)?,
            "schedule" => self.schedule_reminder(j, d)?,
            "propose_memory" => self.propose_preference(j, d)?,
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
            "answer" if j.phase == Phase::Decide => {
                j.record(
                    context::Kind::Draft,
                    None,
                    format!("Draft to verify: {text}"),
                );
                j.set(BotState::Reviewing, Phase::Review)
            }
            "ask" if !text.is_empty() => {
                j.context.pending_reminder =
                    d["reminder_permission"] == "conflict" && allows_artifact(j);
                j.set(BotState::WaitingInput, Phase::Idle);
                self.emit(j, BotKind::Input, text);
                self.wake_owner(j, text);
            }
            "fail" => self.finish_decision_failure(j, text),
            "delegate" | "message" => self.delegate(j, d)?,
            "tool" => self.tool(j, d, tools)?,
            "append" | "status" | "cancel"
                if j.depth == 0 && j.steps == 1 && j.task.routine_id.is_none() =>
            {
                let task = d["task_id"].as_str().ok_or("missing related task")?;
                let other = self
                    .jobs
                    .get(task)
                    .filter(|x| {
                        x.task.conversation_id == j.task.conversation_id
                            && !x.task.state.terminal()
                            && (action != "append" || x.task.memory_receipt.is_none())
                            && x.depth == 0
                            && x.task.parent_task_id.is_none()
                            && x.task.control != Some(true)
                            && j.context
                                .offered_tasks
                                .as_ref()
                                .is_none_or(|ids| ids.iter().any(|id| id == task))
                    })
                    .ok_or("unrelated or closed task")?;
                j.task.control = Some(true);
                j.task.related_task_id = Some(task.into());
                if action == "cancel" {
                    if matches!(other.task.state, BotState::Unknown | BotState::Cancelling) {
                        return Err("cancellation is pending or requires reconciliation".into());
                    }
                    self.cancel(task);
                    // The target emits authoritative pending and confirmed
                    // cards. Model prose must never announce cancellation early.
                    self.finish(j, BotState::Completed, "");
                    if let Some(reply) = self.events.last_mut() {
                        reply.visible = Some(false);
                        reply.audience = Some(BotAudience::Activity);
                    }
                    return Ok(());
                } else if action == "append" {
                    let mut other = other.clone();
                    self.append_from(&mut other, &j.task.objective, j.context.origin.clone())?;
                    self.save(other);
                }
                self.finish(j, BotState::Completed, text);
            }
            _ => return Err("invalid or unverified decision".into()),
        }
        Ok(())
    }
}
