use super::*;

#[tokio::test]
async fn goal_stagnation_continue_verdict_recovers_from_transient_check_failures() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let room = create_room(&rt, &c, "TransientRoom", &admin.id, vec![admin.id.clone()]).await;
    let room_conv = format!("room:{}", room.id);

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Transient Goal".into()),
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
            acceptance: Some("Finished".into()),
            stages: Some(vec![BotGoalStage {
                title: "Ship".into(),
                acceptance: "Verified".into(),
                ..Default::default()
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // User turn -> Check #1 transient error -> Check #2 transient error ->
    // agent verdict inspects failed checks and chooses "continue" -> Check #3 completes goal!
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Kickoff", "verified": true, "verification": "ok"}
    })));
    ports.push_llm(Err("upstream rate limited".into()));
    ports.push_llm(Err("temporary gateway timeout".into()));
    ports.push_llm(Ok(json!({
        "tool": "bot_goal_advance_verdict",
        "arguments": {
            "verdict": "continue",
            "reason": "Both prior checks failed transiently; retry advancement without waiting for user."
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "complete",
                "summary": "Recovered after transient failure",
                "evidence": "Check 3 succeeded"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Completed", "verified": true, "verification": "done"}
    })));

    rt.send(&c, msg(&room_conv, "Start work")).await.unwrap();
    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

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

    let review_prompt = ports
        .seen_prompts
        .lock()
        .unwrap()
        .iter()
        .find(|p| p["mode"] == "room_goal_stagnation_review")
        .cloned()
        .expect("must invoke structured room_goal_stagnation_review");
    let checks = review_prompt["recent_checks"].as_array().unwrap();
    assert_eq!(checks.len(), 2);
    assert!(checks.iter().all(|ch| ch["state"] == "failed"));

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(snap.messages.iter().any(|m| {
        m.conversation_id == room_conv
            && m.kind == BotKind::Progress
            && m.payload
                .text
                .starts_with("Goal advancement verdict (continue):")
    }));

    runner.abort();
}

#[tokio::test]
async fn goal_stagnation_unavailable_verdict_does_not_mark_waiting_user() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let room = create_room(&rt, &c, "UnavailRoom", &admin.id, vec![admin.id.clone()]).await;
    let room_conv = format!("room:{}", room.id);

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Resilient Goal".into()),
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
            acceptance: Some("Done".into()),
            stages: Some(vec![BotGoalStage {
                title: "Step 1".into(),
                acceptance: "OK".into(),
                ..Default::default()
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Kickoff", "verified": true, "verification": "ok"}
    })));
    ports.push_llm(Err("transient 502 #1".into()));
    ports.push_llm(Err("transient 502 #2".into()));
    // Verdict review itself fails transiently -> must log unavailable verdict, keep waiting_user=false,
    // and schedule a bounded delayed Admin recovery check that completes the goal automatically!
    ports.push_llm(Err("verdict model temporarily unavailable".into()));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "complete",
                "summary": "Recovered automatically after unavailable verdict",
                "evidence": "Scheduled recovery check succeeded"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Recovered and completed", "verified": true, "verification": "done"}
    })));

    rt.send(&c, msg(&room_conv, "Begin")).await.unwrap();
    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    wait_until(|| {
        let rt = rt.clone();
        let key = c.owner.clone();
        let conv = room_conv.clone();
        Box::pin(async move {
            let snap = rt.snapshot(&key, 0).await.unwrap();
            snap.messages.iter().any(|m| {
                m.conversation_id == conv
                    && m.kind == BotKind::Progress
                    && m.payload
                        .text
                        .starts_with("Goal advancement verdict (unavailable):")
            })
        })
    })
    .await;

    let snap_mid = rt.snapshot(&c.owner, 0).await.unwrap();
    let goal_mid = snap_mid
        .rooms
        .iter()
        .find(|r| r.id == room.id)
        .and_then(|r| r.goal.as_ref())
        .unwrap();
    assert!(
        !goal_mid.waiting_user,
        "unavailable verdict must never unilaterally mark goal waiting_user"
    );
    assert!(
        snap_mid
            .tasks
            .iter()
            .any(|t| t.conversation_id == room_conv && !t.state.terminal()),
        "unavailable verdict must schedule a bounded delayed Admin recovery check"
    );

    // Without any user message, the delayed recovery check wakes up and completes the goal.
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
async fn drafting_goal_hands_draft_to_group_admin_who_sees_draft_context_and_can_start() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let coder = define_bot(&rt, &c, "Coder", false).await;
    let room = create_room(
        &rt,
        &c,
        "DraftRoom",
        &admin.id,
        vec![admin.id.clone(), coder.id.clone()],
    )
    .await;

    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // Admin planning turn receives the Drafting goal in <group_goal> and starts it.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "start",
                "acceptance": "All tests green",
                "stages": [{
                    "title": "Build",
                    "acceptance": "Compiled and verified"
                }]
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Planned and started the goal.", "verified": true, "verification": "started"}
    })));
    // Subsequent auto-advance check after start yields [PASS] so room settles cleanly.
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "[PASS]", "verified": true, "verification": "pass"}
    })));

    let drafted = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "draft".into(),
                title: Some("Ship v0.4".into()),
                objective: Some("Implement staged delivery plan".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(drafted.status, BotGoalStatus::Drafting);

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
                .is_some_and(|g| g.status == BotGoalStatus::Active)
        })
    })
    .await;

    let prompts = ports.seen_prompts.lock().unwrap().clone();
    assert!(
        prompts.iter().any(|p| {
            p["identity"]["name"] == "Lead"
                && p["group_goal"]["status"] == "drafting"
                && p["group_goal"]["title"] == "Ship v0.4"
                && p["group_goal"]["role"] == "admin"
        }),
        "Group Admin planning turn must receive the Drafting goal in <group_goal>"
    );

    runner.abort();
}

#[tokio::test]
async fn resuming_paused_idle_goal_enqueues_single_admin_check_without_duplicates() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let coder = define_bot(&rt, &c, "Coder", false).await;
    let room = create_room(
        &rt,
        &c,
        "ResumeRoom",
        &admin.id,
        vec![admin.id.clone(), coder.id.clone()],
    )
    .await;
    let room_conv = format!("room:{}", room.id);

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Resumable Goal".into()),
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
            acceptance: Some("Done".into()),
            stages: Some(vec![BotGoalStage {
                title: "Phase 1".into(),
                acceptance: "Ready".into(),
                ..Default::default()
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Part A: Pause while a member job is running; let it finish so the room is completely idle.
    ports.hold_request("@Coder finish draft");
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Draft ready", "verified": true, "verification": "ok"}
    })));
    let coder_job = rt
        .send(&c, msg(&room_conv, "@Coder finish draft"))
        .await
        .unwrap();
    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });
    ports.wait_hold_entered().await;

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
    ports.hold_release.notify_waiters();
    wait_until(|| {
        let rt = rt.clone();
        let key = c.owner.clone();
        let tid = coder_job.task_id.clone();
        Box::pin(async move {
            let snap = rt.snapshot(&key, 0).await.unwrap();
            snap.tasks
                .iter()
                .any(|t| t.task_id == tid && t.state == BotState::Completed)
        })
    })
    .await;
    // Room is now idle and goal is Paused. Resume MUST immediately enqueue an Admin check!
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {"kind": "goal", "op": "pause"}
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Check ran after resume", "verified": true, "verification": "ok"}
    })));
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
                .is_some_and(|g| g.status == BotGoalStatus::Paused)
        })
    })
    .await;

    // Part B: While another room job is already running, resuming MUST NOT enqueue a duplicate check.
    ports.hold_request("@Coder active task");
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Active done", "verified": true, "verification": "ok"}
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "complete",
                "summary": "Completed on post-active check",
                "evidence": "Verified"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Done", "verified": true, "verification": "ok"}
    })));
    rt.send(&c, msg(&room_conv, "@Coder active task"))
        .await
        .unwrap();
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
    let snap_mid = rt.snapshot(&c.owner, 0).await.unwrap();
    let active_in_room = snap_mid
        .tasks
        .iter()
        .filter(|t| t.conversation_id == room_conv && !t.state.terminal())
        .count();
    assert_eq!(
        active_in_room, 1,
        "resuming while a room job is active must not enqueue a duplicate Admin check"
    );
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

    runner.abort();
}

#[tokio::test]
async fn main_bot_cross_room_goal_start_and_resume_schedule_idle_target_room_admin_check() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let chief = define_bot(&rt, &c, "Chief", true).await;
    let lead = define_bot(&rt, &c, "Lead", false).await;
    let coder = define_bot(&rt, &c, "Coder", false).await;
    let room = create_room(
        &rt,
        &c,
        "CrossRoomGoal",
        &lead.id,
        vec![lead.id.clone(), coder.id.clone()],
    )
    .await;
    let chief_dm = format!("bot:{}", chief.id);

    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // Part A: Main Bot drafts & starts a goal in an idle target room from its DM.
    // Once Chief's DM turn finishes, target room's Admin must automatically receive a goal check.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "draft",
                "room_id": room.id,
                "title": "Cross-room Delivery",
                "objective": "Ship feature from DM command"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "start",
                "room_id": room.id,
                "acceptance": "Tests pass",
                "stages": [{"title": "Build", "acceptance": "Green"}]
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Goal started in CrossRoomGoal", "verified": true, "verification": "ok"}
    })));
    // Admin's automatically scheduled check pauses the goal to prove it ran without any room message.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {"kind": "goal", "op": "pause"}
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Paused for checkpoint", "verified": true, "verification": "ok"}
    })));

    let dm_start = rt
        .send(&c, msg(&chief_dm, "Start delivery goal in CrossRoomGoal"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &dm_start.task_id, BotState::Completed).await;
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
                .is_some_and(|g| g.status == BotGoalStatus::Paused)
        })
    })
    .await;

    // Part B: Main Bot resumes the paused goal from its DM -> idle target room Admin check runs and completes it.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {"kind": "goal", "op": "resume", "room_id": room.id}
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Goal resumed in CrossRoomGoal", "verified": true, "verification": "ok"}
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "complete",
                "summary": "Delivered via cross-room resume",
                "evidence": "All checks verified"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Goal completed", "verified": true, "verification": "ok"}
    })));

    let dm_resume = rt
        .send(&c, msg(&chief_dm, "Resume delivery goal in CrossRoomGoal"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &dm_resume.task_id, BotState::Completed).await;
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
async fn cross_room_main_bot_revise_on_waiting_goal_schedules_admin_check() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();
    let chief = define_bot(&rt, &c, "Chief", true).await;
    let lead = define_bot(&rt, &c, "Lead", false).await;
    let room = create_room(&rt, &c, "ReviseTarget", &lead.id, vec![lead.id.clone()]).await;
    let chief_dm = format!("bot:{}", chief.id);

    // Start goal via user, then let the scheduled Admin check return [PASS] so the goal enters waiting_user.
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "[PASS]", "verified": true, "verification": "waiting"}
    })));
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Revise Target".into()),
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
            acceptance: Some("Ready".into()),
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
    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });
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
                .is_some_and(|g| g.waiting_user)
        })
    })
    .await;

    // Outside Main Bot revises the waiting_user active goal from DM -> once Chief finishes,
    // idle target room automatically schedules Lead's check and completes the goal.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "revise",
                "room_id": room.id,
                "constraints": ["Use revised spec v2"]
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Revised goal constraints", "verified": true, "verification": "ok"}
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "complete",
                "summary": "Completed after cross-room revise",
                "evidence": "Spec v2 verified"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Done", "verified": true, "verification": "ok"}
    })));

    let dm_revise = rt
        .send(&c, msg(&chief_dm, "Revise ReviseTarget goal constraints"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &dm_revise.task_id, BotState::Completed).await;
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
