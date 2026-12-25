use super::*;

#[tokio::test]
async fn room_stagnation_continue_verdict_enqueues_deferred_active_goal_check() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let worker = define_bot(&rt, &c, "Worker", false).await;
    let room = create_room(
        &rt,
        &c,
        "DeferredGoalRoom",
        &admin.id,
        vec![admin.id.clone(), worker.id.clone()],
    )
    .await;
    let room_conv = format!("room:{}", room.id);

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Deferred Check Goal".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "start".into(),
            acceptance: Some("Goal checked after continue verdict".into()),
            stages: Some(vec![BotGoalStage {
                title: "Verify".into(),
                acceptance: "Done".into(),
                ..Default::default()
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Admin sends 3 identical DM post_to_group relays into the room (report_back = false) so
    // relay #3 is the final room job and simultaneously trips room_stagnation while goal is active!
    let room_id_cb = room.id.clone();
    let worker_id_cb = worker.id.clone();
    let admin_dm = format!("bot:{}", admin.id);
    ports.set_handler(move |prompt, _tool, _sys| {
        if prompt["mode"] == "room_stagnation_review" {
            return Ok(json!({
                "tool": "bot_stagnation_verdict",
                "arguments": {
                    "verdict": "continue",
                    "reason": "Relays were periodic readiness checks; allow the active goal check to proceed."
                }
            }));
        }
        let name = prompt["identity"]["name"].as_str().unwrap_or_default();
        let req = prompt["request"].as_str().unwrap_or_default();
        if name == "Lead" && req.starts_with("Ping room") {
            let has_post = prompt["updates"]
                .as_array()
                .is_some_and(|u| !u.is_empty());
            if !has_post {
                return Ok(json!({
                    "arguments": {
                        "action": "post_to_group",
                        "text": "Check status",
                        "post_to_group": {
                            "group_id": room_id_cb,
                            "intent": "request",
                            "targets": [worker_id_cb],
                            "report_back": false
                        }
                    }
                }));
            }
            return Ok(json!({
                "arguments": {"action": "answer", "text": "Sent", "verified": true, "verification": "sent"}
            }));
        }
        if name == "Worker" && req == "Check status" {
            return Ok(json!({
                "arguments": {"action": "answer", "text": "status unchanged", "verified": true, "verification": "checked"}
            }));
        }
        if name == "Lead" && req.contains("Goal auto-advance check") {
            let completed = prompt["updates"]
                .as_array()
                .is_some_and(|u| u.iter().any(|x| x["source"] == "tool"));
            if !completed {
                return Ok(json!({
                    "arguments": {
                        "action": "room_action",
                        "text": "",
                        "room_action": {
                            "kind": "goal",
                            "op": "complete",
                            "summary": "Goal completed by deferred check after continue verdict",
                            "evidence": "Stagnation verdict cleared and deferred check ran"
                        }
                    }
                }));
            }
            return Ok(json!({
                "arguments": {"action": "answer", "text": "Completed", "verified": true, "verification": "done"}
            }));
        }
        Ok(json!({
            "arguments": {"action": "answer", "text": "ok", "verified": true, "verification": "ok"}
        }))
    });

    // Pause goal before starting the worker so the initial auto-advance check
    // enqueued by `start` cannot race to complete the goal before `pause` runs.
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "pause".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });
    for idx in 1..=2 {
        let dm_job = rt
            .send(&c, msg(&admin_dm, &format!("Ping room {idx}")))
            .await
            .unwrap();
        wait_until(|| {
            let rt = rt.clone();
            let key = c.owner.clone();
            let tid = dm_job.task_id.clone();
            let conv = room_conv.clone();
            Box::pin(async move {
                let snap = rt.snapshot(&key, 0).await.unwrap();
                snap.tasks
                    .iter()
                    .any(|t| t.task_id == tid && t.state == BotState::Completed)
                    && snap
                        .tasks
                        .iter()
                        .filter(|t| t.conversation_id == conv && t.state == BotState::Completed)
                        .count()
                        >= idx
            })
        })
        .await;
    }
    // Hold Worker on Ping #3, resume goal while Worker is actively running (so resume enqueues
    // zero duplicate check), then release Worker -> streak=3 trips room stagnation while goal is
    // Active -> on_room_goal_job_finished defers -> continue verdict enqueues the deferred check!
    ports.hold_request("Check status");
    rt.send(&c, msg(&admin_dm, "Ping room 3")).await.unwrap();
    ports.wait_hold_entered().await;
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "resume".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    ports.hold_release.notify_waiters();

    wait_until(|| {
        let rt = rt.clone();
        let key = c.owner.clone();
        let rid = room.id.clone();
        Box::pin(async move {
            let snap = rt.snapshot(&key, 0).await.unwrap();
            snap.rooms
                .iter()
                .find(|r| r.id == rid)
                .and_then(|r| r.goal.as_ref())
                .is_some_and(|g| g.status == BotGoalStatus::Complete)
        })
    })
    .await;

    assert!(
        ports
            .seen_prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p["mode"] == "room_stagnation_review"),
        "room stagnation review must have run before deferred goal check"
    );

    runner.abort();
}

#[tokio::test]
async fn restarted_worker_durably_recovers_pending_and_expired_in_flight_goal_reviews() {
    let db = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    let journal =
        agistack_runtime::journal::ScopedJournal::owned("agistack.bot", Arc::new(db.journal()));
    let ports = Arc::new(GroupWorkPorts::default());
    let rt = Runtime::new(Store::new(journal.clone()), ports.clone());
    let c = caller();
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let room = create_room(&rt, &c, "DurableRoom", &admin.id, vec![admin.id.clone()]).await;

    for (case_idx, (pending, in_flight, deadline)) in
        [(true, false, 9_999_999_999_999i64), (false, true, 1i64)]
            .into_iter()
            .enumerate()
    {
        if case_idx > 0 {
            rt.mutate_room_goal(
                &c,
                BotGroupGoalCommand {
                    room_id: room.id.clone(),
                    action: "clear".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        rt.mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "draft".into(),
                title: Some(format!("Durable Goal {case_idx}")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        rt.mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "start".into(),
                acceptance: Some("Recovered after restart".into()),
                stages: Some(vec![BotGoalStage {
                    title: "Recover".into(),
                    acceptance: "Done".into(),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Simulate host crash leaving persisted room_goal_review with ZERO runnable jobs.
        let (rev, raw) = journal
            .load(&c.owner.tenant, &c.owner.user)
            .await
            .unwrap()
            .expect("account persisted");
        let mut acct: Value = serde_json::from_str(&raw).unwrap();
        acct["jobs"] = json!({});
        acct["room_goal_review"] = json!({
            room.id.clone(): {
                "review_pending": pending,
                "review_in_flight": in_flight,
                "review_epoch": 1,
                "review_deadline": deadline,
                "streak": 2,
                "review_auth": c.auth,
                "recent_checks": []
            }
        });
        let due = if pending { 0 } else { deadline };
        let written = journal
            .compare_and_append(
                &c.owner.tenant,
                &c.owner.user,
                agistack_runtime::journal::JournalBatch {
                    expected_revision: rev,
                    body: acct.to_string(),
                    due: Some(due),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(written);

        // Fresh restarted Runtime instance with ZERO new user messages must durably pick up
        // the persisted review, invoke bot_goal_advance_verdict, and complete the goal.
        let fresh_ports = Arc::new(GroupWorkPorts::default());
        fresh_ports.push_llm(Ok(json!({
            "tool": "bot_goal_advance_verdict",
            "arguments": {
                "verdict": "continue",
                "reason": "Recovered persisted goal review after host restart."
            }
        })));
        fresh_ports.push_llm(Ok(json!({
            "arguments": {
                "action": "room_action",
                "text": "",
                "room_action": {
                    "kind": "goal",
                    "op": "complete",
                    "summary": "Completed after durable recovery",
                    "evidence": "Restart recovery check passed"
                }
            }
        })));
        fresh_ports.push_llm(Ok(json!({
            "arguments": {"action": "answer", "text": "Recovered", "verified": true, "verification": "ok"}
        })));

        let fresh_rt = Runtime::new(Store::new(journal.clone()), fresh_ports.clone());
        let runner = tokio::spawn({
            let fresh_rt = fresh_rt.clone();
            async move { fresh_rt.serve().await }
        });
        wait_until(|| {
            let rt = fresh_rt.clone();
            let key = c.owner.clone();
            let rid = room.id.clone();
            Box::pin(async move {
                let snap = rt.snapshot(&key, 0).await.unwrap();
                snap.rooms
                    .iter()
                    .find(|r| r.id == rid)
                    .and_then(|r| r.goal.as_ref())
                    .is_some_and(|g| g.status == BotGoalStatus::Complete)
            })
        })
        .await;
        assert!(fresh_ports
            .seen_prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p["mode"] == "room_goal_stagnation_review"));
        runner.abort();
    }
}

#[tokio::test]
async fn resuming_paused_room_restarts_eligible_active_goal_advancement() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let room = create_room(&rt, &c, "PausedRoomGoal", &admin.id, vec![admin.id.clone()]).await;

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Resume Room Goal".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "start".into(),
            acceptance: Some("Goal restarts on room resume".into()),
            stages: Some(vec![BotGoalStage {
                title: "Ship".into(),
                acceptance: "Done".into(),
                ..Default::default()
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Pause room via idle_paused = Some(true) while room has zero active jobs.
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut paused = snap.rooms.into_iter().find(|r| r.id == room.id).unwrap();
    paused.idle_paused = Some(true);
    paused.idle_pause_reason = Some("Stagnation pause".into());
    rt.save_room(&c, paused, false).await.unwrap();

    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "complete",
                "summary": "Restarted and completed after resume_room",
                "evidence": "Admin goal check scheduled by resume_room"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Done", "verified": true, "verification": "ok"}
    })));

    // Clicking Resume in RoomPausedCard calls control(action="resume_room") -> must schedule Admin check!
    rt.control(
        &c,
        BotControl {
            task_id: format!("room:{}", room.id),
            action: "resume_room".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    wait_until(|| {
        let rt = rt.clone();
        let key = c.owner.clone();
        let rid = room.id.clone();
        Box::pin(async move {
            let snap = rt.snapshot(&key, 0).await.unwrap();
            snap.rooms
                .iter()
                .find(|r| r.id == rid)
                .and_then(|r| r.goal.as_ref())
                .is_some_and(|g| g.status == BotGoalStatus::Complete)
        })
    })
    .await;

    runner.abort();
}

#[tokio::test]
async fn starting_draft_goal_in_idle_room_enqueues_admin_check_immediately() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let room = create_room(&rt, &c, "StartIdleRoom", &admin.id, vec![admin.id.clone()]).await;

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Idle Start Goal".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "start".into(),
            acceptance: Some("Started goal advances without extra message".into()),
            stages: Some(vec![BotGoalStage {
                title: "Execute".into(),
                acceptance: "Verified".into(),
                ..Default::default()
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "complete",
                "summary": "Completed by Admin check enqueued on user start",
                "evidence": "Start action enqueued Admin check"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Done", "verified": true, "verification": "ok"}
    })));

    wait_until(|| {
        let rt = rt.clone();
        let key = c.owner.clone();
        let rid = room.id.clone();
        Box::pin(async move {
            let snap = rt.snapshot(&key, 0).await.unwrap();
            snap.rooms
                .iter()
                .find(|r| r.id == rid)
                .and_then(|r| r.goal.as_ref())
                .is_some_and(|g| g.status == BotGoalStatus::Complete)
        })
    })
    .await;

    runner.abort();
}
