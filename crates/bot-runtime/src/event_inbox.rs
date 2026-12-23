//! Durable, idempotent coordinator event inbox and HostEventBus bridge event ingestion.
//! Ensures child completions, failures, timeouts, and orphans are never silently dropped
//! regardless of the parent coordinator's current state.
use super::*;

const MAX_SEEN_EVENT_KEYS: usize = 256;
const MAX_INBOX_EVENTS: usize = 64;
const HEARTBEAT_RECONCILE_BACKOFF_MS: i64 = 5_000;

impl Job {
    /// Durably enqueue a domain event onto this job's coordinator inbox with
    /// idempotency-key deduplication. Never drops notifications due to state.
    pub(super) fn enqueue_coordinator_event(&mut self, event: BotDomainEvent) -> bool {
        if !event.idempotency_key.is_empty()
            && self
                .seen_event_keys
                .iter()
                .any(|k| k == &event.idempotency_key)
        {
            return false;
        }
        if !event.idempotency_key.is_empty() {
            if self.seen_event_keys.len() >= MAX_SEEN_EVENT_KEYS {
                self.seen_event_keys.remove(0);
            }
            self.seen_event_keys.push(event.idempotency_key.clone());
        }
        if self.coordinator_inbox.len() >= MAX_INBOX_EVENTS {
            self.coordinator_inbox.remove(0);
        }
        self.coordinator_inbox.push(event);
        true
    }

    pub(super) fn has_recent_heartbeat(&self, now_ms: i64) -> bool {
        self.task
            .last_heartbeat_ms
            .is_some_and(|hb| now_ms.saturating_sub(hb) < 15_000)
    }

    fn refreshes_pending_approval(&self, payload: &BotEventPayload) -> bool {
        self.awaiting_peer()
            && match payload {
                BotEventPayload::TaskHeartbeat { .. } => true,
                BotEventPayload::TaskApprovalRequired {
                    approval_id,
                    text,
                    approval,
                    changes: None,
                } => {
                    self.task.approval_id.as_ref() == Some(approval_id)
                        && self.task.approval_text == *text
                        && self.task.approval == *approval
                }
                _ => false,
            }
    }
}

impl Account {
    /// Ingest a pushed `BotDomainEvent` from `agistack.bot-agent-bridge` or
    /// `agistack.bot-acp`. Updates child task state durably and wakes the parent
    /// coordinator immediately without waiting for polling.
    pub(super) fn ingest_bridge_event(&mut self, event: BotDomainEvent) -> bool {
        let Some(mut child) = self.jobs.remove(&event.task_id) else {
            return false;
        };
        if !child.external() || child.task.state.terminal() {
            self.jobs.insert(event.task_id, child);
            return false;
        }
        if !event.idempotency_key.is_empty()
            && child
                .seen_event_keys
                .iter()
                .any(|k| k == &event.idempotency_key)
        {
            self.jobs.insert(event.task_id, child);
            return false;
        }
        if !event.idempotency_key.is_empty() {
            if child.seen_event_keys.len() >= MAX_SEEN_EVENT_KEYS {
                child.seen_event_keys.remove(0);
            }
            child.seen_event_keys.push(event.idempotency_key.clone());
        }
        let ts = event.timestamp_ms.max(now());
        let conv_id = child.task.conversation_id.clone();
        child.task.last_heartbeat_ms = Some(ts);
        if child.refreshes_pending_approval(&event.payload) {
            // Publish liveness to incremental readers without changing the
            // decision revision, clearing an in-flight poll or echoing the question.
            child.seq = self.tick();
            self.jobs.insert(event.task_id, child);
            self.sync_mission_tasks(&conv_id);
            return true;
        }
        let parent_id = child.task.parent_task_id.clone();

        match &event.payload {
            BotEventPayload::TaskAccepted { .. } => {
                if !child.peer_accepted && !child.stopping() {
                    child.peer_accepted = true;
                    self.emit(&mut child, BotKind::Accepted, "");
                }
            }
            BotEventPayload::TaskHeartbeat { summary, .. } => {
                if !summary.trim().is_empty() {
                    self.progress(&mut child, summary, false);
                }
                if matches!(&child.phase, Phase::Bridge(a) if a == "poll")
                    && child.task.state == BotState::Running
                {
                    child.due = now() + HEARTBEAT_RECONCILE_BACKOFF_MS;
                }
            }
            BotEventPayload::TaskProgress { text, announce, .. } => {
                if !text.trim().is_empty() {
                    self.progress(&mut child, text, *announce);
                }
            }
            BotEventPayload::TaskApprovalRequired {
                approval_id,
                text,
                approval,
                ..
            } => {
                if !approval_id.is_empty() {
                    let repeated = child.awaiting_peer()
                        && child.task.approval_id.as_deref() == Some(approval_id.as_str());
                    child.task.approval_id = Some(approval_id.clone());
                    child.task.approval = approval.clone();
                    child.task.approval_text = text.clone();
                    child.set(BotState::WaitingApproval, Phase::Bridge("poll".into()));
                    child.due = now() + HEARTBEAT_RECONCILE_BACKOFF_MS;
                    if !repeated {
                        self.emit(&mut child, BotKind::Approval, text);
                        self.wake_owner(&child, text);
                    }
                }
            }
            BotEventPayload::TaskCompleted {
                result, changes, ..
            } => {
                if let Some(files) = changes.as_ref().filter(|c| !c.is_empty()) {
                    let reply = json!({
                        "status": "completed",
                        "text": result,
                        "changes": files,
                    });
                    if let Err(reason) = self.propose_changes(&mut child, &reply) {
                        self.finish(&mut child, BotState::Unknown, &reason);
                    }
                } else if !result.trim().is_empty() {
                    self.finish(&mut child, BotState::Completed, result);
                } else {
                    self.finish(
                        &mut child,
                        BotState::Unknown,
                        "Missing delegated completion evidence.",
                    );
                }
            }
            BotEventPayload::TaskFailed {
                message,
                side_effects_possible,
                ..
            } => {
                child.task.side_effects_possible = Some(*side_effects_possible);
                self.finish(&mut child, BotState::Failed, message);
            }
            BotEventPayload::TaskTimedOut {
                elapsed_ms,
                side_effects_possible,
            } => {
                child.task.side_effects_possible = Some(*side_effects_possible);
                let msg = format!(
                    "Delegated task timed out after {}ms. Coordinator may retry or escalate.",
                    elapsed_ms
                );
                self.finish(&mut child, BotState::Unknown, &msg);
            }
            BotEventPayload::TaskCancelled { reason } => {
                self.finish(&mut child, BotState::Cancelled, reason);
            }
            BotEventPayload::TaskOrphaned {
                reason,
                side_effects_possible,
                ..
            } => {
                child.task.side_effects_possible = Some(*side_effects_possible);
                self.finish(&mut child, BotState::Unknown, reason);
            }
            _ => {}
        }

        self.save(child);
        if event.needs_coordinator_attention() {
            if let Some(pid) = parent_id {
                if let Some(parent) = self.jobs.get_mut(&pid) {
                    parent.enqueue_coordinator_event(event);
                }
            }
        }
        self.sync_mission_tasks(&conv_id);
        true
    }
}

impl Runtime {
    /// Entry point for `HostEventBus` subscribers (`bot.v2.event.bridge`) to push
    /// bridge lifecycle events into durable state and immediately wake the scheduler.
    pub async fn ingest_bridge_event(&self, owner: &Owner, event: BotDomainEvent) -> Result<bool> {
        let applied = self
            .store
            .update(owner, |a| Ok(a.ingest_bridge_event(event.clone())))
            .await?;
        if applied {
            self.notify.notify_one();
        }
        Ok(applied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_bot(id: &str, targets: Vec<&str>) -> BotDefinition {
        BotDefinition {
            id: id.into(),
            version: 1,
            name: id.into(),
            concurrency: 3,
            max_depth: 3,
            targets: targets.into_iter().map(String::from).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn bridge_event_ingestion_is_idempotent_and_wakes_parent() {
        let mut acc = Account::default();
        let cfg = test_bot("coord", vec!["acp:coder"]);
        acc.bots.insert("coord".into(), cfg.clone());

        let mut parent = acc.new_job(
            cfg.clone(),
            Value::Null,
            "bot:coord".into(),
            "build app".into(),
        );
        parent.set(BotState::WaitingChildren, Phase::Idle);
        let parent_id = parent.task.task_id.clone();
        let mut child = acc
            .prepare_child(&parent, "acp:coder", "write module".into())
            .unwrap();
        child.set(BotState::Running, Phase::Bridge("poll".into()));
        let child_id = child.task.task_id.clone();
        acc.save(parent);
        acc.save(child);

        let hb = BotDomainEvent {
            event_id: "e1".into(),
            seq: 1,
            idempotency_key: "k1:hb".into(),
            correlation_id: parent_id.clone(),
            causation_id: None,
            conversation_id: "bot:coord".into(),
            task_id: child_id.clone(),
            parent_task_id: Some(parent_id.clone()),
            target: "acp:coder".into(),
            source: "bot.acp.v1".into(),
            timestamp_ms: now(),
            payload: BotEventPayload::TaskHeartbeat {
                delegation_key: "k1".into(),
                lease_until_ms: now() + 25_000,
                summary: "compiling".into(),
            },
        };
        assert!(acc.ingest_bridge_event(hb.clone()));
        assert!(!acc.ingest_bridge_event(hb)); // idempotent dedup
        assert!(acc.jobs[&child_id].has_recent_heartbeat(now()));

        let timeout = BotDomainEvent {
            event_id: "e2".into(),
            seq: 2,
            idempotency_key: "k1:timeout".into(),
            correlation_id: parent_id.clone(),
            causation_id: None,
            conversation_id: "bot:coord".into(),
            task_id: child_id.clone(),
            parent_task_id: Some(parent_id.clone()),
            target: "acp:coder".into(),
            source: "bot.acp.v1".into(),
            timestamp_ms: now(),
            payload: BotEventPayload::TaskTimedOut {
                elapsed_ms: 60_000,
                side_effects_possible: false,
            },
        };
        assert!(acc.ingest_bridge_event(timeout));
        assert_eq!(acc.jobs[&child_id].task.state, BotState::Unknown);
        assert_eq!(acc.jobs[&child_id].task.side_effects_possible, Some(false));
        assert_eq!(acc.jobs[&parent_id].phase, Phase::Observe);
        assert_eq!(acc.jobs[&parent_id].coordinator_inbox.len(), 1);
    }

    #[test]
    fn wake_owner_never_drops_child_outcome_when_parent_is_planning() {
        let mut acc = Account::default();
        let cfg = test_bot("coord", vec!["bot:worker"]);
        let worker_cfg = test_bot("worker", vec![]);
        acc.bots.insert("coord".into(), cfg.clone());
        acc.bots.insert("worker".into(), worker_cfg);

        let mut parent = acc.new_job(cfg, Value::Null, "bot:coord".into(), "coordinate".into());
        parent.set(BotState::Planning, Phase::Decide);
        let parent_id = parent.task.task_id.clone();
        let mut child = acc
            .prepare_child(&parent, "bot:worker", "subtask".into())
            .unwrap();
        let child_id = child.task.task_id.clone();
        acc.save(parent);
        acc.finish(&mut child, BotState::Completed, "done work");
        acc.save(child);

        let updated_parent = &acc.jobs[&parent_id];
        assert_eq!(updated_parent.coordinator_inbox.len(), 1);
        assert_eq!(updated_parent.coordinator_inbox[0].task_id, child_id);
        assert!(updated_parent
            .input
            .iter()
            .any(|line| line.contains("done work")));
    }

    #[test]
    fn coordinator_can_retry_cancel_redelegate_and_answer_child() {
        let mut acc = Account::default();
        let cfg = test_bot("coord", vec!["bot:worker", "acp:coder"]);
        let worker_cfg = test_bot("worker", vec![]);
        acc.bots.insert("coord".into(), cfg.clone());
        acc.bots.insert("worker".into(), worker_cfg);

        let mut parent = acc.new_job(cfg, Value::Null, "bot:coord".into(), "ship feature".into());
        parent.set(BotState::WaitingChildren, Phase::Observe);
        let mut failed_child = acc
            .prepare_child(&parent, "acp:coder", "write code".into())
            .unwrap();
        failed_child.task.state = BotState::Failed;
        failed_child.task.side_effects_possible = Some(false);
        let failed_id = failed_child.task.task_id.clone();
        acc.save(failed_child);

        // Retry failed child without side effects
        acc.observe(
            &mut parent,
            &json!({"action": "retry_child", "task_id": failed_id, "text": "Retrying"}),
        )
        .unwrap();
        let retried = acc
            .jobs
            .values()
            .find(|j| j.task.retry_of.as_deref() == Some(failed_id.as_str()))
            .expect("retried child should exist");
        assert_eq!(retried.task.retry_count, Some(1));

        // Side-effect-possible child must be rejected from auto-retry
        let mut risky = acc
            .prepare_child(&parent, "acp:coder", "mutate".into())
            .unwrap();
        risky.task.state = BotState::Unknown;
        risky.task.side_effects_possible = Some(true);
        let risky_id = risky.task.task_id.clone();
        acc.save(risky);
        assert!(acc
            .observe(
                &mut parent,
                &json!({"action": "retry_child", "task_id": risky_id, "text": "try"})
            )
            .is_err());
        // Older journals may lack the optional side-effect flag. Unknown
        // execution cannot become a new call through either control path.
        acc.jobs
            .get_mut(&risky_id)
            .unwrap()
            .task
            .side_effects_possible = None;
        let count = acc.jobs.len();
        for action in ["retry_child", "cancel_and_redelegate"] {
            assert!(acc
                .observe(
                    &mut parent,
                    &json!({"action": action, "task_id": risky_id, "text": "try"})
                )
                .is_err());
            assert_eq!(acc.jobs.len(), count);
            assert_eq!(acc.jobs[&risky_id].task.state, BotState::Unknown);
        }

        // Coordinator can answer a child bot waiting for input
        let mut waiting = acc
            .prepare_child(&parent, "bot:worker", "ask".into())
            .unwrap();
        waiting.set(BotState::WaitingInput, Phase::Idle);
        let waiting_id = waiting.task.task_id.clone();
        acc.save(waiting);
        acc.observe(
            &mut parent,
            &json!({"action": "answer_child", "task_id": waiting_id, "text": "Use Rust"}),
        )
        .unwrap();
        assert_eq!(acc.jobs[&waiting_id].task.state, BotState::Planning);
        assert_eq!(acc.jobs[&waiting_id].phase, Phase::Decide);
    }

    #[test]
    fn mission_ledger_persists_goal_and_requirements() {
        let mut acc = Account::default();
        acc.record_mission_requirement("bot:main", Some("m1".into()), "Build event bus", true);
        acc.record_mission_requirement(
            "bot:main",
            Some("m2".into()),
            "Keep tasks non-blocking",
            false,
        );
        let ctx = acc.mission_context("bot:main").expect("mission ledger");
        assert_eq!(ctx["revision"], 2);
        assert_eq!(ctx["active_goal"], "Build event bus");
        assert_eq!(ctx["requirements"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn decide_routes_all_five_observe_actions_and_rejects_them_outside_observe() {
        let mut acc = Account::default();
        let cfg = test_bot("coord", vec!["bot:worker", "acp:coder"]);
        acc.bots.insert("coord".into(), cfg.clone());
        acc.bots.insert("worker".into(), test_bot("worker", vec![]));

        let mut parent = acc.new_job(cfg.clone(), Value::Null, "bot:coord".into(), "ship".into());
        parent.set(BotState::WaitingChildren, Phase::Observe);

        let mut cancel_c = acc
            .prepare_child(&parent, "bot:worker", "cancel".into())
            .unwrap();
        cancel_c.set(BotState::Running, Phase::Decide);
        let cancel_id = cancel_c.task.task_id.clone();
        acc.save(cancel_c);

        let mut redeg_c = acc
            .prepare_child(&parent, "bot:worker", "old".into())
            .unwrap();
        redeg_c.set(BotState::Running, Phase::Decide);
        redeg_c.task.side_effects_possible = Some(false);
        let redeg_id = redeg_c.task.task_id.clone();
        acc.save(redeg_c);

        let mut retry_c = acc
            .prepare_child(&parent, "acp:coder", "code".into())
            .unwrap();
        retry_c.task.state = BotState::Failed;
        retry_c.task.side_effects_possible = Some(false);
        let retry_id = retry_c.task.task_id.clone();
        acc.save(retry_c);

        let mut wait_c = acc
            .prepare_child(&parent, "bot:worker", "ask".into())
            .unwrap();
        wait_c.set(BotState::WaitingInput, Phase::Idle);
        let wait_id = wait_c.task.task_id.clone();
        acc.save(wait_c);

        let offered = vec![
            cancel_id.clone(),
            redeg_id.clone(),
            retry_id.clone(),
            wait_id.clone(),
        ];
        let run_obs = |acc: &mut Account, p: &mut Job, args: Value| {
            p.set(BotState::WaitingChildren, Phase::Observe);
            p.context.offered_tasks = Some(offered.clone());
            acc.decide(p, json!({"usage": 5, "arguments": args}), &[])
        };

        run_obs(&mut acc, &mut parent, json!({"action":"spawn_child","target":"acp:coder","objective":"extra audit","text":"Spawning"})).unwrap();
        assert_eq!(parent.audit.last().unwrap()["action"], "spawn_child");
        assert!(acc.jobs.values().any(|j| j.task.objective == "extra audit"));

        run_obs(
            &mut acc,
            &mut parent,
            json!({"action":"cancel_child","task_id":cancel_id,"text":""}),
        )
        .unwrap();
        assert_eq!(acc.jobs[&cancel_id].task.state, BotState::Cancelled);
        assert_eq!(parent.audit.last().unwrap()["related"], cancel_id);

        run_obs(&mut acc, &mut parent, json!({"action":"cancel_and_redelegate","task_id":redeg_id,"target":"bot:worker","objective":"fresh","text":""})).unwrap();
        assert_eq!(acc.jobs[&redeg_id].task.state, BotState::Cancelled);
        assert!(acc
            .jobs
            .values()
            .any(|j| j.task.retry_of.as_deref() == Some(redeg_id.as_str())));
        assert_eq!(parent.audit.last().unwrap()["related"], redeg_id);

        run_obs(
            &mut acc,
            &mut parent,
            json!({"action":"retry_child","task_id":retry_id,"text":"Retrying"}),
        )
        .unwrap();
        assert!(acc
            .jobs
            .values()
            .any(|j| j.task.retry_of.as_deref() == Some(retry_id.as_str())
                && j.task.retry_count == Some(1)));
        assert_eq!(parent.audit.last().unwrap()["related"], retry_id);

        run_obs(
            &mut acc,
            &mut parent,
            json!({"action":"answer_child","task_id":wait_id,"text":"Use Rust"}),
        )
        .unwrap();
        assert_eq!(acc.jobs[&wait_id].task.state, BotState::Planning);
        assert_eq!(parent.audit.last().unwrap()["related"], wait_id);

        let mut decide_job = acc.new_job(cfg, Value::Null, "bot:coord".into(), "plan".into());
        decide_job.set(BotState::Planning, Phase::Decide);
        decide_job.context.offered_tasks = Some(offered);
        for action in [
            "spawn_child",
            "cancel_child",
            "cancel_and_redelegate",
            "retry_child",
            "answer_child",
        ] {
            let err = acc.decide(&mut decide_job, json!({"usage":3,"arguments":{"action":action,"task_id":wait_id,"target":"acp:coder","objective":"x","text":"x"}}), &[]).unwrap_err();
            assert_eq!(err, "Decision not available for this phase");
        }
        assert_eq!(decide_job.steps, 0);
    }

    #[tokio::test]
    async fn mission_ledger_syncs_on_task_save_finish_and_projects_on_snapshot() {
        struct NoopPorts;
        #[async_trait]
        impl Ports for NoopPorts {
            async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
                Err("unexpected request".into())
            }
        }
        let store = crate::store::sqlite::open(std::path::Path::new(":memory:")).unwrap();
        let owner = Owner {
            tenant: "t1".into(),
            user: "u1".into(),
        };
        let rt = Runtime::new(store.clone(), Arc::new(NoopPorts));

        let (root_id, child_id) = store
            .update(&owner, |acc| {
                let cfg = test_bot("coord", vec!["acp:coder"]);
                acc.bots.insert("coord".into(), cfg.clone());
                let mut root =
                    acc.new_job(cfg, Value::Null, "bot:coord".into(), "Ship fixes".into());
                root.context.origin = Some("m1".into());
                let root_id = root.task.task_id.clone();
                let mut child = acc
                    .prepare_child(&root, "acp:coder", "run checks".into())
                    .unwrap();
                child.set(BotState::Running, Phase::Bridge("poll".into()));
                let child_id = child.task.task_id.clone();
                acc.save(root);
                acc.save(child);
                acc.record_mission_requirement("bot:coord", Some("m1".into()), "Ship fixes", true);
                Ok((root_id, child_id))
            })
            .await
            .unwrap();

        // save() syncs active_tasks without a new user message
        store
            .update(&owner, |acc| {
                let mut root = acc.jobs.remove(&root_id).unwrap();
                root.task.state = BotState::Running;
                root.task.progress = "running checks".into();
                acc.save(root);
                Ok(())
            })
            .await
            .unwrap();

        let snap = rt.snapshot(&owner, 0).await.unwrap();
        let ledger = &snap.missions.as_ref().expect("missions projected")["bot:coord"];
        let root_node = ledger
            .active_tasks
            .iter()
            .find(|t| t.task_id == root_id)
            .unwrap();
        assert_eq!(root_node.state, BotState::Running);
        assert_eq!(root_node.summary, "running checks");

        // ingest_bridge_event() prunes completed child from active_tasks
        let done_ev = BotDomainEvent {
            event_id: "ev-done".into(),
            seq: 1,
            idempotency_key: "k-done".into(),
            correlation_id: root_id.clone(),
            causation_id: None,
            conversation_id: "bot:coord".into(),
            task_id: child_id.clone(),
            parent_task_id: Some(root_id.clone()),
            target: "acp:coder".into(),
            source: "bot.acp.v1".into(),
            timestamp_ms: now(),
            payload: BotEventPayload::TaskCompleted {
                result: "passed".into(),
                evidence: None,
                changes: None,
                tokens: 10,
            },
        };
        assert!(rt.ingest_bridge_event(&owner, done_ev).await.unwrap());
        let after_child = rt.snapshot(&owner, 0).await.unwrap();
        assert!(after_child.missions.unwrap()["bot:coord"]
            .active_tasks
            .iter()
            .all(|t| t.task_id != child_id));

        // finish() + save() satisfies origin requirement and prunes root from active_tasks
        store
            .update(&owner, |acc| {
                let mut root = acc.jobs.remove(&root_id).unwrap();
                acc.finish(&mut root, BotState::Completed, "all green");
                acc.save(root);
                Ok(())
            })
            .await
            .unwrap();
        let done_snap = rt.snapshot(&owner, 0).await.unwrap();
        let done_ledger = &done_snap.missions.unwrap()["bot:coord"];
        assert!(done_ledger.active_tasks.is_empty());
        assert_eq!(
            done_ledger.requirements[0].status,
            RequirementStatus::Satisfied
        );

        // New root goal supersedes prior unlinked active requirements while keeping linked ones
        store
            .update(&owner, |acc| {
                acc.record_mission_requirement(
                    "bot:coord",
                    Some("m_unlinked".into()),
                    "Old unlinked",
                    false,
                );
                let mut live = acc.new_job(
                    acc.bots["coord"].clone(),
                    Value::Null,
                    "bot:coord".into(),
                    "Live task".into(),
                );
                live.context.origin = Some("m_live".into());
                acc.save(live);
                acc.record_mission_requirement(
                    "bot:coord",
                    Some("m_live".into()),
                    "Live task",
                    false,
                );
                acc.record_mission_requirement("bot:coord", Some("m_new".into()), "New goal", true);
                let ledger = &acc.missions["bot:coord"];
                let status_of = |mid: &str| {
                    ledger
                        .requirements
                        .iter()
                        .find(|r| r.source_message_id.as_deref() == Some(mid))
                        .unwrap()
                        .status
                };
                assert_eq!(ledger.active_goal, "New goal");
                assert_eq!(status_of("m1"), RequirementStatus::Satisfied);
                assert_eq!(status_of("m_unlinked"), RequirementStatus::Superseded);
                assert_eq!(status_of("m_live"), RequirementStatus::Active);
                assert_eq!(status_of("m_new"), RequirementStatus::Active);
                Ok(())
            })
            .await
            .unwrap();
    }
}
