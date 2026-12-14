use super::*;
use tokio::task::JoinSet;

impl Job {
    fn holds(&self, claim: &Job) -> bool {
        !self.fence.is_empty()
            && self.fence == claim.fence
            && self.due == claim.due
            && self.due > now()
    }

    fn provider(&self) -> &'static str {
        if matches!(self.phase, Phase::Bridge(_)) || self.awaiting_peer() {
            return if self.task.target.starts_with("acp:") {
                "bot.acp.v1"
            } else {
                "bot.agent.v1"
            };
        }
        match &self.phase {
            Phase::Tool(call)
                if call["tool"]
                    .as_str()
                    .is_some_and(|n| n.starts_with("mcp__")) =>
            {
                "tools.invoke.bot_mcp"
            }
            Phase::Tool(_) => "tools.invoke.bot_workspace",
            _ => "llm.bot.generate",
        }
    }

    // Reconciliation and deadline handling must run even if the original
    // provider disappeared. No new effect is dispatched along these paths.
    fn eligible(&self, t: i64, starting: bool, gate: &impl Fn(&Value, &str) -> bool) -> bool {
        if self.deadline <= t
            || (!self.fence.is_empty() && self.phase.effect())
            || (!starting && self.awaiting_peer())
        {
            return gate(&self.auth, "");
        }
        if !gate(&self.auth, self.provider()) {
            return false;
        }
        // A cold catalog can hide tools during activation. Once startup has
        // settled an intentionally disabled optional provider must not block
        // model-only conversations. Actual tool calls always gate above.
        if starting
            && self.task.memory_receipt.is_none()
            && matches!(self.phase, Phase::Decide | Phase::Review)
        {
            let mcp = self
                .config
                .tools
                .iter()
                .any(|name| name.starts_with("mcp__"));
            let workspace = !self.config.workspace.is_empty()
                && self
                    .config
                    .tools
                    .iter()
                    .any(|name| !name.starts_with("mcp__"));
            return (!mcp || gate(&self.auth, "tools.invoke.bot_mcp"))
                && (!workspace || gate(&self.auth, "tools.invoke.bot_workspace"));
        }
        true
    }

    // A remote peer can disconnect while its card is displayed. A local
    // proposal instead remains suspended until the user approves a specific file.
    fn awaiting_peer(&self) -> bool {
        self.task.state == BotState::WaitingApproval
            && self.external()
            && self.task.changes.is_none()
            && (self.phase == Phase::Idle || matches!(&self.phase, Phase::Bridge(a) if a=="poll"))
    }

    pub(super) fn runnable(&self) -> bool {
        self.awaiting_peer()
            || (self.phase != Phase::Idle && self.task.state != BotState::WaitingApproval)
    }
    fn stopping(&self) -> bool {
        self.task.state == BotState::Cancelling
            || matches!(&self.phase,Phase::Bridge(a) if a=="cancel")
    }

    // Only inference and protocol control may borrow a reserved slot. Tools
    // and follow-on work still obey the configured execution concurrency.
    fn interactive(&self) -> bool {
        self.stopping()
            || self.awaiting_peer()
            || self.phase == Phase::Observe
            || (self.depth == 0
                && self.task.routine_id.is_none()
                && self.phase == Phase::Decide
                && self.steps == 0)
            || matches!(&self.phase,Phase::Bridge(a) if matches!(a.as_str(),"approve"|"deny"|"steer"))
    }

    pub(super) fn external(&self) -> bool {
        !self.task.target.starts_with("bot:")
    }
}

impl Account {
    #[cfg(test)]
    pub(super) fn claim(&mut self) -> Result<Option<Job>> {
        self.claim_slot(false, false, |_, _| true)
    }

    pub(super) fn claim_slot(
        &mut self,
        reserved: bool,
        starting: bool,
        gate: impl Fn(&Value, &str) -> bool,
    ) -> Result<Option<Job>> {
        let t = now();
        let fired = self.fire_authorized(t, |auth| gate(auth, "llm.bot.generate"));
        let key = self
            .jobs
            .iter()
            .filter(|(_, j)| j.runnable() && j.due <= t && (!reserved || j.interactive()))
            .filter(|(_, j)| j.eligible(t, starting, &gate))
            .min_by_key(|(_, j)| (!j.stopping(), !j.interactive(), j.due, j.task.created_at))
            .map(|(k, _)| k.clone());
        let Some(key) = key else {
            return if fired {
                Ok(None)
            } else {
                Err("no work".into())
            };
        };
        let mut j = self.jobs.remove(&key).ok_or("no work")?;
        if j.awaiting_peer() {
            // Legacy accounts parked these cards in Idle. Never re-send a start
            // or a decision. A concurrent user command clears this poll's fence.
            j.phase = Phase::Bridge("poll".into());
            if j.deadline > t && !gate(&j.auth, j.provider()) {
                self.finish(
                    &mut j,
                    BotState::Unknown,
                    "Agent approval unavailable. Verify the outcome before continuing.",
                );
                self.save(j);
                return Ok(None);
            }
        }
        let timed_out = j.deadline <= t;
        let stale = !j.fence.is_empty();
        let (busy, executing) = self
            .jobs
            .values()
            .filter(|x| x.task.bot_id == j.task.bot_id && !x.fence.is_empty() && x.due > t)
            .fold((0, 0), |(busy, executing), job| {
                (busy + 1, executing + usize::from(!job.interactive()))
            });
        if j.stopping() && (timed_out || stale) {
            if timed_out {
                self.finish(
                    &mut j,
                    BotState::Unknown,
                    "Cancellation was not confirmed. Verify the outcome.",
                );
            } else {
                j.set(BotState::Cancelling, Phase::Bridge("poll".into()));
            }
            self.save(j);
            return Ok(None);
        }
        if !j.stopping() && (timed_out || stale && (j.phase.effect() || j.inference_started)) {
            if j.phase == Phase::Observe {
                j.set(BotState::WaitingChildren, Phase::Idle);
            } else if j.external() && j.task.changes.is_none() {
                j.set(BotState::Running, Phase::Bridge("poll".into()));
                if timed_out {
                    self.finish(
                        &mut j,
                        BotState::Unknown,
                        "Agent deadline exceeded. Verify the outcome.",
                    );
                }
            } else if j.inference_started && stale {
                self.finish(&mut j,BotState::Failed,"Model response was interrupted and may have been billed. Confirm before retrying.");
            } else if j.phase.effect() && stale {
                self.finish(
                    &mut j,
                    BotState::Unknown,
                    "Execution interrupted. Confirm the outcome before continuing.",
                );
            } else {
                self.finish(&mut j, BotState::Failed, "Deadline exceeded")
            }
            self.save(j);
            return Ok(None);
        }
        if !j.stopping() && (j.steps >= 32 || j.task.tokens >= j.config.token_budget) {
            if j.phase == Phase::Observe {
                j.set(BotState::WaitingChildren, Phase::Idle);
            } else {
                self.finish(&mut j, BotState::Failed, "Execution budget exhausted");
            }
            self.save(j);
            return Ok(None);
        }
        let capacity = j.config.concurrency as usize;
        if !j.stopping() && (busy > capacity || !j.interactive() && executing >= capacity) {
            j.due = t + 100;
            self.jobs.insert(key, j);
            return Ok(None);
        }
        if j.task.state == BotState::Accepted {
            j.task.state = if j.external() {
                BotState::Running
            } else {
                if j.depth != 0 {
                    self.emit(&mut j, BotKind::Accepted, "");
                }
                BotState::Planning
            }
        }
        if j.phase == Phase::Observe {
            j.last_observed_at = t;
        }
        j.fence = id();
        j.due = t + if matches!(j.phase, Phase::Bridge(_)) {
            16000
        } else {
            130000
        };
        j.seq = self.tick();
        if j.task.revision.is_none() {
            j.task.revision = Some(j.seq);
        }
        self.jobs.insert(key, j.clone());
        Ok(Some(j))
    }
    pub(super) fn cancel_revoked(&mut self) {
        let revoked = self
            .jobs
            .values()
            .filter(|j| !j.task.state.terminal() && !self.valid(j))
            .map(|j| j.task.task_id.clone())
            .collect::<Vec<_>>();
        for task in revoked {
            self.cancel(&task)
        }
    }
    pub(super) fn valid(&self, j: &Job) -> bool {
        if j.stopping() {
            return true;
        }
        if j.task.memory_receipt.is_some() && matches!(j.phase, Phase::Tool(_) | Phase::Bridge(_)) {
            return false;
        }
        let Ok(b) = self.active(&j.task.bot_id) else {
            return false;
        };
        if let Some(room) = j.task.conversation_id.strip_prefix("room:") {
            if !self
                .rooms
                .get(room)
                .is_some_and(|r| !r.archived && r.members.contains(&j.task.bot_id))
            {
                return false;
            }
        }
        if let Some(parent) = j
            .task
            .parent_task_id
            .as_ref()
            .and_then(|id| self.jobs.get(id))
        {
            if !self.targets(parent).contains(&j.task.target) {
                return false;
            }
        }
        j.grants_still_valid(b) && self.may_use_reviews(j, &j.context.historical_peers)
    }
    fn apply_bridge(&mut self, j: &mut Job, reply: &Value) {
        if let Some(baseline) = reply.get("baseline") {
            j.baseline = Some(baseline.clone());
        }
        let text = reply["text"].as_str().unwrap_or_default();
        let approval = reply["approval_id"].as_str();
        let status = reply["status"].as_str();
        let changes = reply["changes"].as_array().is_some_and(|c| !c.is_empty());
        if status == Some("completed")
            && (reply["accepted"] == false || !changes && text.trim().is_empty())
        {
            self.finish(
                j,
                BotState::Unknown,
                "Missing delegated completion evidence.",
            );
            return;
        }
        if !j.peer_accepted
            && !j.stopping()
            && reply["accepted"] != false
            && matches!(status, Some("running" | "waiting_approval" | "completed"))
        {
            j.peer_accepted = true;
            self.emit(j, BotKind::Accepted, "");
        }
        match status {
            Some("running" | "waiting_approval") if j.stopping() => {
                j.set(BotState::Cancelling, Phase::Bridge("poll".into()));
                j.due += 150;
            }
            Some("completed") if changes => {
                if let Err(reason) = self.propose_changes(j, reply) {
                    self.finish(j, BotState::Unknown, &reason);
                }
            }
            Some("completed") => self.finish(j, BotState::Completed, text),
            Some("cancelled") => self.finish(j, BotState::Cancelled, text),
            Some("failed") => self.finish(j, BotState::Failed, text),
            Some("waiting_approval") if approval.is_some_and(|id| !id.is_empty()) => {
                let repeated = j.awaiting_peer() && j.task.approval_id.as_deref() == approval;
                if repeated && j.task.approval_text != text {
                    self.finish(
                        j,
                        BotState::Unknown,
                        "Agent changed an outstanding approval.",
                    );
                    return;
                }
                j.task.approval_id = approval.map(String::from);
                j.task.approval_text = text.into();
                j.set(BotState::WaitingApproval, Phase::Bridge("poll".into()));
                j.due = (j.due + 2000).min(j.deadline);
                if !repeated {
                    self.emit(j, BotKind::Approval, text);
                    self.wake_owner(j, text);
                }
            }
            Some("running") => {
                j.task.approval_id = None;
                j.task.approval_text.clear();
                self.progress(j, text, false);
                if matches!(&j.phase,Phase::Bridge(a) if a=="steer") && !j.followups.is_empty() {
                    j.followups.remove(0);
                }
                let next = if !j.followups.is_empty() && j.task.target.starts_with("agent:") {
                    "steer"
                } else {
                    "poll"
                };
                j.set(BotState::Running, Phase::Bridge(next.into()));
                j.due += 500;
            }
            _ => self.finish(
                j,
                BotState::Unknown,
                if text.is_empty() {
                    "Check delegated outcome"
                } else {
                    text
                },
            ),
        }
    }
    pub(super) fn complete(
        &mut self,
        claim: &Job,
        reply: &Result<(Value, Vec<Value>)>,
    ) -> Result<()> {
        let mut j = self
            .jobs
            .remove(&claim.task.task_id)
            .filter(|j| j.holds(claim))
            .ok_or("stale lease")?;
        j.fence.clear();
        if claim.phase == Phase::Observe {
            let result = match reply {
                Ok((response, tools)) if self.valid(&j) => {
                    self.decide(&mut j, response.clone(), tools)
                }
                _ => Err("coordinator update unavailable".into()),
            };
            // A failed optional progress assessment must not abandon the tree.
            if let Err(reason) = result {
                j.audit
                    .push(json!({"action":"observe_failed","reason":reason,"at":now()}));
                j.set(BotState::WaitingChildren, Phase::Idle);
            }
        } else if !self.valid(&j) {
            self.finish(
                &mut j,
                if claim.phase.effect() {
                    BotState::Unknown
                } else {
                    BotState::Failed
                },
                "Grant changed during execution",
            )
        } else {
            match reply {
                Err(e)
                    if e == metering::OVERFLOW
                        && matches!(claim.phase, Phase::Decide | Phase::Review) =>
                {
                    j.audit.push(json!({"action":"context_limit","at":now()}));
                    j.set(BotState::WaitingInput, Phase::Idle);
                    self.emit(&mut j, BotKind::Input, metering::OVERFLOW);
                    self.wake_owner(&j, metering::OVERFLOW);
                }
                Err(e) => {
                    let uncertain = claim.phase.effect() || j.external();
                    self.finish(
                        &mut j,
                        if uncertain {
                            BotState::Unknown
                        } else {
                            BotState::Failed
                        },
                        e,
                    );
                }
                Ok((response, tools)) => match &claim.phase {
                    Phase::Decide | Phase::Review | Phase::Introduce => {
                        if let Err(e) = self.decide(&mut j, response.clone(), tools) {
                            self.finish(&mut j, BotState::Failed, &e)
                        }
                    }
                    Phase::Tool(_) if j.task.changes.is_some() => {
                        self.change_done(
                            &mut j,
                            if response["denied"] == true {
                                "conflict"
                            } else {
                                "applied"
                            },
                        );
                    }
                    Phase::Tool(call)
                        if response["denied"] == true
                            && matches!(
                                call["tool"].as_str(),
                                Some("write" | "edit" | "patch")
                            )
                            && matches!(
                                response["code"].as_str(),
                                Some("FS_STALE_VERSION" | "FS_ALREADY_EXISTS" | "FS_NOT_OBSERVED")
                            )
                            && j.config.tools.iter().any(|t| t == "read") =>
                    {
                        let path = call["arguments"]["path"].as_str().unwrap_or_default();
                        j.observations.remove(path);
                        j.audit.push(json!({"tool":call["tool"],"call_id":call["call_id"],"denied":response["code"],"at":now()}));
                        j.record(context::Kind::Tool,call["call_id"].as_str().map(String::from),format!("File conflict on {path}. Nothing written. Before proposing another edit, re-read and reassess the current file."));
                        j.set(BotState::Reviewing, Phase::Review);
                    }
                    Phase::Tool(_) if response["denied"] == true => {
                        self.finish(
                            &mut j,
                            BotState::Failed,
                            response["output"].as_str().unwrap_or("Tool denied"),
                        );
                    }
                    Phase::Tool(call) => {
                        if let Some(path) = call["arguments"]["path"].as_str() {
                            if response["observation"].is_object() {
                                j.observations
                                    .insert(path.into(), response["observation"].clone());
                            }
                        }
                        let output = response["output"].as_str().unwrap_or("");
                        if call["tool"]
                            .as_str()
                            .is_some_and(|t| t.starts_with("mcp__") || t == "bash")
                        {
                            j.context.untrusted_material = true;
                        }
                        j.record(
                            context::Kind::Tool,
                            call["call_id"].as_str().map(String::from),
                            format!("Tool {} returned: {output}", call["tool"]),
                        );
                        j.audit.push(
                            json!({"tool":call["tool"],"call_id":call["call_id"],"at":now()}),
                        );
                        j.set(BotState::Reviewing, Phase::Review);
                    }
                    Phase::Bridge(_) => self.apply_bridge(&mut j, response),
                    Phase::Idle | Phase::Observe => return Err("stale lease".into()),
                },
            }
        }
        // Lease renewals and unchanged poll responses never invalidate an
        // approval already on screen. Retain the next poll deadline.
        if matches!(&claim.phase, Phase::Bridge(action) if action == "poll")
            && j.phase == claim.phase
            && j.task == claim.task
            && j.seq == claim.seq
        {
            self.jobs.insert(j.task.task_id.clone(), j);
        } else {
            self.save(j);
        }
        Ok(())
    }
}

impl Runtime {
    /// Aborting this future on unload also aborts the JoinSet. Unfinished
    /// calls are fenced, and ambiguous side effects require reconciliation.
    pub async fn serve(&self) {
        let mut workers = JoinSet::new();
        const EXECUTION: usize = 64;
        const CAPACITY: usize = EXECUTION + 8;
        let startup = tokio::time::Instant::now();
        let mut cursor = None;
        let mut page = Vec::new().into_iter();
        let mut delay = Duration::ZERO;
        const POLL: Duration = Duration::from_millis(200);
        loop {
            tokio::select! {
                _=tokio::time::sleep(delay), if workers.len() < CAPACITY=>(),
                _=self.notify.notified()=>(),
                Some(_)=workers.join_next(),if !workers.is_empty()=>(),
            }
            if workers.len() >= CAPACITY {
                continue;
            }
            // A page can exceed the worker pool. Keep its tail across wakeups,
            // otherwise busy owners at the front could starve the next owner.
            if page.len() == 0 {
                let Ok((owners, next)) = self.store.due(now(), cursor.take()).await else {
                    delay = POLL;
                    continue;
                };
                cursor = next;
                page = owners.into_iter();
            }
            let mut missing = false;
            while workers.len() < CAPACITY {
                let Some((key, store)) = page.next() else {
                    break;
                };
                let reserved = workers.len() >= EXECUTION;
                let rt = self.with_store(store);
                let Ok(Some(job)) = rt
                    .store
                    .update(&key, |a| {
                        let blocked = std::cell::Cell::new(false);
                        let starting = startup.elapsed() < Duration::from_secs(5);
                        let claim = a.claim_slot(reserved, starting, |auth, topic| {
                            let caller = Caller {
                                owner: key.clone(),
                                auth: auth.clone(),
                            };
                            if !self.ports.authorized(&caller, topic) {
                                return false;
                            }
                            let ready = topic.is_empty() || self.ports.ready(topic);
                            if !ready {
                                blocked.set(true);
                            }
                            ready
                        });
                        missing |= blocked.get();
                        claim
                    })
                    .await
                else {
                    continue;
                };
                workers.spawn(async move {
                    rt.execute(key, job).await;
                });
                self.notify.notify_one();
            }
            delay = if missing {
                (delay.max(POLL) * 2).min(Duration::from_secs(2))
            } else {
                POLL
            };
        }
    }
    async fn execute(&self, key: Owner, j: Job) {
        let c = Caller {
            owner: key.clone(),
            auth: j.auth.clone(),
        };
        let limit = if j.stopping() {
            10000
        } else {
            (j.deadline - now()).clamp(1, if j.external() { 12000 } else { 125000 })
        };
        let request = self.dispatch(&c, &j);
        tokio::pin!(request);
        let deadline = tokio::time::sleep(Duration::from_millis(limit as u64));
        tokio::pin!(deadline);
        let result = loop {
            tokio::select! {
                value=&mut request=>break value,
                _=&mut deadline=>break Err("Operation timed out".into()),
                _=tokio::time::sleep(Duration::from_millis(300))=>{
                    let Ok(a)=self.store.read(&key).await else {return};
                    if !self.ports.authorized(&c, j.provider()) || a.jobs.get(&j.task.task_id).is_none_or(|v|!v.holds(&j)){return}
                    if !a.valid(&j){break Err("Grant revoked".into())}
                }
            }
        };
        let committed = self
            .store
            .update_guarded(&key, None, None, Some(j.due), |a| {
                if !self.ports.authorized(&c, j.provider()) {
                    return Err("stale lease".into());
                }
                let before = a.events.len();
                a.complete(&j, &result)?;
                Ok((a.events.len() != before).then_some(a.seq))
            })
            .await;
        match committed {
            Ok(Some(revision)) => {
                self.notify.notify_one();
                let _ = tokio::time::timeout(
                    Duration::from_millis(200),
                    self.ports.changed(&c, revision),
                )
                .await;
            }
            Err(error) if error != "stale lease" => {
                tracing::warn!(code = "COMMIT_UNCONFIRMED", "Bot completion not committed")
            }
            _ => {}
        }
    }
    async fn dispatch(&self, c: &Caller, j: &Job) -> Result<(Value, Vec<Value>)> {
        let a = self.store.read(&c.owner).await?;
        if !self.ports.authorized(c, j.provider())
            || !a.valid(j)
            || a.jobs.get(&j.task.task_id).is_none_or(|v| !v.holds(j))
        {
            return Err("Grant or lease expired".into());
        }
        let mut tools = vec![];
        let mut diagnostic = Value::Null;
        let mut guarded = false;
        let mut material = false;
        let mut historical_peers = j.context.historical_peers.clone();
        let (topic, payload) = match &j.phase {
            Phase::Introduce => {
                let mut payload = onboarding::introduction(j);
                let budget = metering::fixed(&mut payload, &j.config, j.task.tokens)?;
                diagnostic = json!({"action":"context","template":format!("introduce.v{}",j.context.generation()?),"budget":budget});
                ("llm.bot.generate", payload)
            }
            Phase::Decide | Phase::Review | Phase::Observe => {
                if j.phase != Phase::Observe
                    && j.task.memory_receipt.is_none()
                    && !j.config.tools.is_empty()
                {
                    let catalog = self
                        .ports
                        .request(c, "tools.catalog", json!({"workspace":j.config.workspace}))
                        .await?;
                    tools = catalog["tools"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|t| {
                            let name = t["name"].as_str().unwrap_or_default();
                            a.active(&j.task.bot_id)
                                .is_ok_and(|live| j.permits_tool(live, name))
                        })
                        .cloned()
                        .collect();
                }
                // Private library excerpts belong to this Bot's own conversation.
                // Group and delegated requests have a separate audience.
                let reference = if j.phase == Phase::Observe
                    || j.context.report
                    || j.task.routine_id.is_some()
                    || j.task.memory_receipt.is_some()
                    || j.depth != 0
                    || j.task.conversation_id != bot(&j.config.id)
                {
                    String::new()
                } else {
                    self.reference_context(&c.owner, &a, j).await?
                };
                material = !reference.is_empty();
                let history = self.history_context(&c.owner, &a, j).await?;
                // Initial tokenizer construction and large contexts are CPU-bound.
                let job = j.clone();
                let catalog = tools.clone();
                let prepared = tokio::task::spawn_blocking(move || {
                    a.prepare_context(&job, &catalog, reference, history)
                })
                .await
                .map_err(|_| "Context preparation unavailable")??;
                guarded = prepared.guarded;
                historical_peers = prepared.historical_peers;
                diagnostic = prepared.diagnostic;
                ("llm.bot.generate", prepared.payload)
            }
            Phase::Tool(call) => ("tools.invoke", call.clone()),
            Phase::Bridge(action) => {
                let topic = if j.task.target.starts_with("acp:") {
                    "bot.acp.v1"
                } else {
                    "bot.agent.v1"
                };
                let message = if action == "steer" {
                    j.followups.first().unwrap_or(&j.task.objective)
                } else {
                    &j.task.objective
                };
                (
                    topic,
                    json!({"action":if action=="deny"{"approve"}else{action},
                    "target":j.task.target,"task_id":j.task.task_id,"message":message,
                    "approved":action=="approve","answer":j.answer,"approval_id":j.task.approval_id,"timeout_ms":(j.deadline-now()).max(1)}),
                )
            }
            Phase::Idle => return Err("job paused".into()),
        };
        let mut payload = payload;
        if topic == "bot.acp.v1" && payload["action"] == "start" {
            payload["grant"] = json!(j
                .config
                .acp_grants
                .iter()
                .flatten()
                .find(|e| e.target == j.task.target));
            payload["directory"] = json!(j.config.workspace);
            payload["tools"] = json!(j.config.tools);
        }
        // Persist dispatch intent only after local preparation. A preflight
        // crash may be retried, a billed inference must never silently repeat.
        if topic == "llm.bot.generate" {
            let offered: Vec<String> =
                serde_json::from_str::<Value>(payload["prompt"].as_str().unwrap_or(""))
                    .ok()
                    .into_iter()
                    .flat_map(|v| v["active_tasks"].as_array().cloned().unwrap_or_default())
                    .filter_map(|v| v["task_id"].as_str().map(String::from))
                    .collect();
            self.store
                .update_guarded(&c.owner, None, None, Some(j.due), |a| {
                    if !self.ports.authorized(c, topic)
                        || !a.valid(j)
                        || !a.may_use_reviews(j, &historical_peers)
                    {
                        return Err("Grant revoked".into());
                    }
                    let current = a
                        .jobs
                        .get_mut(&j.task.task_id)
                        .filter(|job| job.holds(j) && !job.inference_started)
                        .ok_or("stale lease")?;
                    current.context.offered_tasks = Some(offered.clone());
                    current
                        .context
                        .historical_peers
                        .clone_from(&historical_peers);
                    current.context.guarded = guarded;
                    current.context.untrusted_material |= material;
                    current.audit.push(diagnostic.clone());
                    current.inference_started = true;
                    Ok(())
                })
                .await?;
        }
        let materials = (topic == "llm.bot.generate").then(|| library::offered(&payload));
        let history = (topic == "llm.bot.generate").then(|| history::offered(&payload));
        let mut response = self.ports.request(c, topic, payload).await?;
        if let Some(offered) = history {
            offered.validate(&mut response)?;
        }
        if let Some(offered) = materials {
            offered.validate(&response)?;
        }
        Ok((response, tools))
    }
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
