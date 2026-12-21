use super::*;
use tokio::task::JoinSet;
mod lease;
mod ownership;
use lease::LEASE_MS;
use ownership::ClaimScope;

impl Job {
    pub(super) fn holds(&self, claim: &Job) -> bool {
        !self.fence.is_empty()
            && self.fence == claim.fence
            && self.bridge_epoch() == claim.bridge_epoch()
            && self.due == claim.expires()
            && self.due > now()
    }

    pub(super) fn provider(&self) -> &'static str {
        if matches!(self.phase, Phase::Bridge(_)) || self.awaiting_peer() {
            return if self.task.target.starts_with("acp:") {
                "bot.acp.v1"
            } else {
                "bot.agent.v1"
            };
        }
        match (&self.phase, &self.blocked_call) {
            (Phase::Tool(call), _) | (Phase::Idle, Some(call)) => Self::tool_provider(call),
            _ => "llm.bot.generate",
        }
    }

    fn tool_provider(call: &Value) -> &'static str {
        if call["tool"]
            .as_str()
            .is_some_and(|n| n.starts_with("mcp__"))
        {
            "tools.invoke.bot_mcp"
        } else {
            "tools.invoke.bot_workspace"
        }
    }

    // Reconciliation and cancellation must run even if the original
    // provider disappeared. No new effect is dispatched along these paths.
    fn eligible(&self, t: i64, starting: bool, gate: &impl Fn(&Value, &str) -> bool) -> bool {
        if self.stopping() && self.deadline <= t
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
    pub(super) fn awaiting_peer(&self) -> bool {
        self.task.state == BotState::WaitingApproval
            && self.external()
            && self.task.changes.is_none()
            && (self.phase == Phase::Idle || matches!(&self.phase, Phase::Bridge(a) if a=="poll"))
    }

    pub(super) fn runnable(&self) -> bool {
        self.awaiting_peer()
            || (self.phase != Phase::Idle && self.task.state != BotState::WaitingApproval)
    }
    pub(super) fn stopping(&self) -> bool {
        self.task.state == BotState::Cancelling
            || matches!(&self.phase,Phase::Bridge(a) if a=="cancel")
    }

    // Only inference and protocol control may borrow a reserved slot. Tools
    // and follow-on work still obey the configured execution concurrency.
    fn interactive(&self) -> bool {
        self.stopping()
            || self.awaiting_peer()
            || self.phase == Phase::Observe
            || self.can_route_control()
            || (self.depth == 0 && self.steps == 0 && self.phase == Phase::Decide)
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

    #[cfg(test)]
    pub(super) fn claim_slot(
        &mut self,
        reserved: bool,
        starting: bool,
        gate: impl Fn(&Value, &str) -> bool,
    ) -> Result<Option<Job>> {
        self.claim_on(None, reserved, starting, gate)
    }

    #[cfg(test)]
    pub(super) fn claim_on(
        &mut self,
        instance: Option<&str>,
        reserved: bool,
        starting: bool,
        gate: impl Fn(&Value, &str) -> bool,
    ) -> Result<Option<Job>> {
        self.claim_scoped(ClaimScope::Published(instance), reserved, starting, gate)
    }

    fn claim_scoped(
        &mut self,
        scope: ClaimScope<'_>,
        reserved: bool,
        starting: bool,
        gate: impl Fn(&Value, &str) -> bool,
    ) -> Result<Option<Job>> {
        let t = now();
        let instance = scope.instance();
        let fired = matches!(scope, ClaimScope::Published(_))
            && self.fire_authorized(t, |auth| gate(auth, "llm.bot.generate"));
        let key = self
            .jobs
            .iter()
            .filter(|(_, j)| j.runnable() && j.due <= t && (!reserved || j.interactive()))
            .filter(|(_, j)| scope.accepts(j, t))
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
        if j.bridge_owner.is_some() {
            j.claim_bridge(instance, t);
        }
        if j.awaiting_peer() {
            // Legacy accounts parked these cards in Idle. Never re-send a start
            // or a decision. A concurrent user command clears this poll's fence.
            j.phase = Phase::Bridge("poll".into());
            if !gate(&j.auth, j.provider()) {
                self.finish(
                    &mut j,
                    BotState::Unknown,
                    "Agent approval unavailable. Verify the outcome before continuing.",
                );
                self.save(j);
                return Ok(None);
            }
        }
        let timed_out = j.stopping() && j.deadline <= t;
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
        if stale && j.phase.effect() {
            if j.external() && j.task.changes.is_none() {
                j.set(BotState::Running, Phase::Bridge("poll".into()));
            } else {
                self.finish(
                    &mut j,
                    BotState::Unknown,
                    "Execution interrupted. Confirm the outcome before continuing.",
                );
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
        // Capacity deferral is not a launch. Another Host can still start an
        // unclaimed job if this scheduler exits while the queue is full.
        if j.bridge_owner.is_none() {
            j.claim_bridge(instance, t);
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
        // Model calls only propose decisions. Reclaiming a lost inference
        // lease cannot dispatch the old proposal, whose fence is now invalid.
        if stale && j.inference_started {
            j.audit.push(json!({"action":"inference_reclaimed","at":t}));
            j.inference_started = false;
        }
        j.fence = id();
        j.due = t + LEASE_MS;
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
        j.archived_grants(b)
            && j.grants_still_valid(b)
            && self.may_use_reviews(j, &j.context.historical_peers)
    }
    fn apply_bridge(&mut self, j: &mut Job, reply: &Value) {
        if self.acp_not_started(j, reply) {
            return;
        }
        if let Some(baseline) = reply.get("baseline") {
            j.baseline = Some(baseline.clone());
        }
        let text = reply["text"].as_str().unwrap_or_default();
        let approval = reply["approval_id"].as_str();
        let status = reply["status"].as_str();
        j.observe_steer(reply);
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
            Some("waiting_intervention") => {
                // Unknown is deliberately non-terminal and wakes the owner.
                // Do not create an approval or poll a completed transport.
                j.task.approval = None;
                self.finish(j, BotState::Unknown, text);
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
                let details = reply.get("approval_kind").map(|value| BotApproval {
                    target: j.task.target.clone(),
                    kind: match value.as_str() {
                        Some("question") => BotApprovalKind::Question,
                        Some("peer") => BotApprovalKind::Peer,
                        _ => BotApprovalKind::Unknown,
                    },
                    ..Default::default()
                });
                if repeated && (j.task.approval_text != text || j.task.approval != details) {
                    self.finish(
                        j,
                        BotState::Unknown,
                        "Agent changed an outstanding approval.",
                    );
                    return;
                }
                j.task.approval_id = approval.map(String::from);
                j.task.approval = details;
                j.task.approval_text = text.into();
                j.set(BotState::WaitingApproval, Phase::Bridge("poll".into()));
                j.due += 2000;
                if !repeated {
                    self.emit(j, BotKind::Approval, text);
                    self.wake_owner(j, text);
                }
            }
            Some("running") => {
                j.task.approval_id = None;
                j.task.approval_text.clear();
                self.progress(j, text, false);
                let next = if j.prepare_steer() { "steer" } else { "poll" };
                j.set(BotState::Running, Phase::Bridge(next.into()));
                j.due += if next == "poll" && j.has_recent_heartbeat(now()) {
                    5_000
                } else {
                    500
                };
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
        // A heartbeat can advance the snapshot cursor while a poll is in
        // flight. Compare its reply against the already persisted approval.
        let refreshed = (j.awaiting_peer() && j.seq != claim.seq).then(|| j.task.clone());
        let (poll_seq, poll_task) = refreshed
            .as_ref()
            .map_or((claim.seq, &claim.task), |task| (j.seq, task));
        j.fence.clear();
        if let Some(owner) = &mut j.bridge_owner {
            owner.heartbeat = now();
        }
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
        } else if matches!(reply, Err(e) if e == workspace::CHANGED) {
            self.workspace_changed(&mut j);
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
            if let Phase::Tool(call) = &claim.phase {
                match reply {
                    Ok((response, _)) if self.pause_policy(&mut j, call, response) => {
                        self.save(j);
                        return Ok(());
                    }
                    Ok((response, _)) => j.capture_read(call, response),
                    Err(_) => j.capture_read(call, &json!({"denied":true})),
                }
            }
            match reply {
                Err(_) if matches!(&claim.phase, Phase::Bridge(a) if a=="steer") => {
                    // Dispatch may have reached the peer. Never submit twice.
                    j.observe_steer(&Value::Null);
                    j.set(BotState::Running, Phase::Bridge("poll".into()));
                }
                Err(e) if j.context.repository.is_none() && j.reject_invalid_proposal(e) => {}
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
                    Phase::Decide | Phase::Review if j.context.repository.is_some() => {
                        if let Err(reason) = self.accept_repository_step(&mut j, response) {
                            self.finish(&mut j, BotState::Failed, &reason);
                        }
                    }
                    Phase::Decide | Phase::Review | Phase::Introduce => {
                        j.context.billed = None;
                        j.confirm_lines();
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
                    Phase::Tool(call)
                        if call["tool"] == "bash"
                            && response["denied"] == true
                            && response["code"] == "SANDBOX_UNAVAILABLE"
                            && response["execution"] == "not_started" =>
                    {
                        j.audit.push(json!({"action":"terminal_not_started","call_id":call["call_id"],"at":now()}));
                        j.record(context::Kind::Status,call["call_id"].as_str().map(String::from),
                            "Terminal unavailable. Command not started. Use available alternatives or explain the remaining limits.".into());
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
                        self.archive_tool(&mut j, call, output);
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
            && j.task == *poll_task
            && j.seq == poll_seq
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
        while self.publish().await.is_err() {
            if !self.ports.is_current() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let instance = self.worker_instance();
        let mut workers = JoinSet::new();
        let mut channels = JoinSet::new();
        const EXECUTION: usize = 64;
        const INTERACTIVE_RESERVE: usize = 16;
        const CAPACITY: usize = EXECUTION + INTERACTIVE_RESERVE;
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
                Some(_)=channels.join_next(),if !channels.is_empty()=>(),
            }
            if !self.ports.is_current() {
                // A hot replacement retires admission only. Dropping this
                // JoinSet would abort every accepted call and its commit.
                while workers.join_next().await.is_some() {}
                while channels.join_next().await.is_some() {}
                return;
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
                let Ok(claims) = rt.claim_store() else {
                    break;
                };
                let mut select = |a: &mut Account, scope: ClaimScope<'_>| {
                    if !self.ports.is_current() {
                        return Err("inactive worker".into());
                    }
                    let blocked = std::cell::Cell::new(false);
                    let starting = startup.elapsed() < Duration::from_secs(5);
                    let claim = a.claim_scoped(scope, reserved, starting, |auth, topic| {
                        let caller = Caller {
                            owner: key.clone(),
                            auth: auth.clone(),
                        };
                        if !self.ports.authorized(&caller, topic) {
                            return false;
                        }
                        let ready = topic.is_empty() || self.ports.ready(&caller, topic);
                        if !ready {
                            blocked.set(true);
                        }
                        ready
                    });
                    missing |= blocked.get();
                    let Some(job) = claim? else { return Ok(None) };
                    let caller = Caller {
                        owner: key.clone(),
                        auth: job.auth.clone(),
                    };
                    let binding = self.ports.bind_work(&caller, &job.task.task_id)?;
                    Ok(Some((job, binding)))
                };
                // A different process may have published the next release.
                // Keep servicing our live pipes under the account CAS, without
                // letting that path fire a routine or start a new delegation.
                let resumed = if let Some(id) = instance.as_deref() {
                    rt.store
                        .update(&key, |a| select(a, ClaimScope::Continuing(id)))
                        .await
                        .ok()
                } else {
                    None
                };
                let picked = match resumed {
                    Some(result) => result,
                    None => claims
                        .update(&key, |a| {
                            select(a, ClaimScope::Published(instance.as_deref()))
                        })
                        .await
                        .ok()
                        .flatten(),
                };
                let Some((job, binding)) = picked else {
                    continue;
                };
                if let Some(channel) = ownership::Channel::launched(&key, &job) {
                    channels.spawn(channel.watch(rt.clone(), binding.clone()));
                }
                workers.spawn(async move {
                    let work = rt.execute(key, job);
                    if let Some(binding) = binding {
                        binding.run(work).await;
                    } else {
                        work.await;
                    }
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
    async fn execute(&self, key: Owner, mut j: Job) {
        j.track_lease();
        let c = Caller {
            owner: key.clone(),
            auth: j.auth.clone(),
        };
        // Renewals never extend the RPC timeout. No wall clock limit spans
        // multiple steps, user approvals or waits for other participants.
        let limit = if j.stopping() {
            10_000
        } else if j.external() {
            12_000
        } else {
            125_000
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
                    if !a.valid(&j) || !j.archived_authorized(self.ports.as_ref(),&c) {break Err("Grant revoked".into())}
                    if self.renew_if_due(&c, &j).await.is_err() { return; }
                }
            }
        };
        let (result, block) = match result {
            Ok(v) => (Ok(v), None),
            Err(metering::Failure::Block(block, binding)) => {
                (Err(metering::OVERFLOW.to_owned()), Some((block, binding)))
            }
            Err(metering::Failure::Other(e)) => (Err(e), None),
        };
        let committed = self
            .store
            .update_guarded(&key, None, None, Some(j.expires()), |a| {
                if !self.ports.authorized(&c, j.provider()) {
                    return Err("stale lease".into());
                }
                let before = a.events.len();
                if !j.archived_authorized(self.ports.as_ref(), &c) {
                    a.complete(&j, &Err("Grant revoked".into()))?;
                } else if let Some((block, binding)) = block
                    .as_ref()
                    .filter(|_| matches!(j.phase, Phase::Decide | Phase::Review) && a.valid(&j))
                {
                    let mut current = a
                        .jobs
                        .remove(&j.task.task_id)
                        .filter(|v| v.holds(&j))
                        .ok_or("stale lease")?;
                    current.context.metered_model =
                        (!binding.model.is_empty()).then(|| binding.model.clone());
                    current.context.metered_provider =
                        (!binding.provider.is_empty()).then(|| binding.provider.clone());
                    a.pause_budget(&mut current, block);
                    a.save(current);
                } else {
                    a.complete(&j, &result)?;
                }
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
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;

mod dispatch;
