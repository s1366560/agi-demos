use super::*;

#[tokio::test]
async fn stagnation_guard_pauses_room_after_three_no_progress_relays_and_resumes_on_control() {
    let ports = Arc::new(GroupPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();
    let admin = new_bot(&rt, &c, "Admin").await;
    let worker = new_bot(&rt, &c, "Worker").await;
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "LoopRoom".into(),
                host_id: admin.id.clone(),
                members: vec![admin.id.clone(), worker.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let conv = format!("room:{}", room.id);

    let worker_target = format!("bot:{}", worker.id);
    let admin_delegations = Arc::new(AtomicUsize::new(0));
    let admin_delegations_cb = admin_delegations.clone();
    let verdict_calls = Arc::new(AtomicUsize::new(0));
    let verdict_calls_cb = verdict_calls.clone();
    ports.set_handler(move |prompt, tool| {
        if prompt["mode"] == "room_stagnation_review" {
            assert_eq!(tool["name"], "bot_stagnation_verdict");
            verdict_calls_cb.fetch_add(1, Ordering::SeqCst);
            return Ok(json!({
                "tool": "bot_stagnation_verdict",
                "arguments": {
                    "verdict": "pause_room",
                    "reason": "Three identical relays produced no workspace or analysis progress."
                }
            }));
        }
        let name = prompt["identity"]["name"].as_str().unwrap_or_default();
        let req = prompt["request"].as_str().unwrap_or_default();
        if req == "Keep relaying" && name == "Admin" {
            admin_delegations_cb.fetch_add(1, Ordering::SeqCst);
            return Ok(json!({
                "arguments": {
                    "action": "delegate",
                    "text": "",
                    "announce": false,
                    "report_first": "off",
                    "assignments": [
                        {"target": worker_target, "objective": "Try step"}
                    ]
                }
            }));
        }
        if name == "Worker" && req == "Try step" {
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": "still blocked with no changes",
                    "verified": true,
                    "verification": "checked"
                }
            }));
        }
        Ok(json!({
            "arguments": {
                "action": "answer",
                "text": "resumed and done",
                "verified": true,
                "verification": "ok"
            }
        }))
    });

    let runner = serve(&rt);
    let _req = rt.send(&c, msg(&conv, "Keep relaying")).await.unwrap();

    // Wait for stagnation guard to obtain an audited agent verdict and pause the room.
    wait_until(&rt, &c.owner, |s| {
        s.rooms
            .iter()
            .any(|r| r.id == room.id && r.idle_paused == Some(true))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();

    assert_eq!(
        admin_delegations.load(Ordering::SeqCst),
        3,
        "Room must halt automatic relays after 3 stagnant Bot-to-Bot delegations"
    );
    assert_eq!(
        verdict_calls.load(Ordering::SeqCst),
        1,
        "Stagnation pause must be decided by an audited bot_stagnation_verdict call"
    );
    let paused_room = snap.rooms.iter().find(|r| r.id == room.id).unwrap();
    assert_eq!(paused_room.idle_paused, Some(true));
    assert!(paused_room
        .idle_pause_reason
        .as_deref()
        .is_some_and(|r| r.contains("Three identical relays")));
    assert!(
        snap.messages.iter().any(|e| {
            e.conversation_id == conv
                && e.kind == BotKind::Progress
                && e.payload.text.contains("Stagnation verdict (pause_room)")
        }),
        "Audited stagnation verdict progress event must be recorded"
    );

    // Inbox must surface RoomPaused under Fix.
    let inbox = snap.inbox.as_ref().expect("inbox");
    assert!(
        inbox.items.iter().any(|item| {
            item.kind == BotInboxKind::RoomPaused
                && item.group == BotInboxGroup::Fix
                && item.room_id.as_deref() == Some(room.id.as_str())
        }),
        "Inbox must surface RoomPaused under Fix: {:?}",
        inbox.items
    );

    // Visible pause notice emitted in room timeline.
    assert!(
        snap.messages.iter().any(|e| {
            e.conversation_id == conv
                && e.in_chat()
                && e.room_mode == Some(BotRoomMessageKind::Visible)
                && e.payload.text.to_ascii_lowercase().contains("paused")
        }),
        "Visible system pause notice expected in room timeline"
    );

    // Automatic request relays targeting the paused room are blocked until resumed.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "post_to_group",
            "text": "Try posting while paused",
            "post_to_group": {
                "group_id": room.id,
                "intent": "request",
                "text": "Try posting while paused"
            }
        }
    })));
    let blocked_post = rt
        .send(&c, msg(&format!("bot:{}", admin.id), "Relay to paused"))
        .await
        .unwrap();
    let snap_blocked = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == blocked_post.task_id && t.state == BotState::Failed)
    })
    .await;
    assert!(snap_blocked
        .tasks
        .iter()
        .find(|t| t.task_id == blocked_post.task_id)
        .unwrap()
        .result
        .to_ascii_lowercase()
        .contains("paused"));

    // Resume via BotControl action="resume_room".
    rt.control(
        &c,
        BotControl {
            task_id: room.id.clone(),
            action: "resume_room".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let resumed = rt.snapshot(&c.owner, 0).await.unwrap();
    let r = resumed.rooms.iter().find(|r| r.id == room.id).unwrap();
    assert_ne!(r.idle_paused, Some(true));
    assert!(
        !resumed
            .inbox
            .unwrap()
            .items
            .iter()
            .any(|item| item.kind == BotInboxKind::RoomPaused),
        "RoomPaused must clear from Inbox after resume_room"
    );

    // Trigger pause again, then verify a new user message automatically resumes the room!
    let _req2 = rt.send(&c, msg(&conv, "Keep relaying")).await.unwrap();
    wait_until(&rt, &c.owner, |s| {
        s.rooms
            .iter()
            .any(|r| r.id == room.id && r.idle_paused == Some(true))
    })
    .await;
    let user_resume = rt.send(&c, msg(&conv, "Fresh user prompt")).await.unwrap();
    let snap_user_resume = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == user_resume.task_id && t.state == BotState::Completed)
    })
    .await;
    let r_after = snap_user_resume
        .rooms
        .iter()
        .find(|r| r.id == room.id)
        .unwrap();
    assert_ne!(r_after.idle_paused, Some(true));

    runner.abort();
}

#[tokio::test]
async fn stop_room_halts_all_or_single_member_with_visible_stopped_rows_without_touching_dm() {
    let ports = Arc::new(GroupPorts::default());
    ports.hold_request("HOLD_DM_A");
    ports.hold_request("HOLD_DM_B");
    ports.hold_request("HOLD_R2_A");
    ports.hold_request("@all HOLD_R1");
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();
    let alpha = new_bot(&rt, &c, "Alpha").await;
    let beta = new_bot(&rt, &c, "Beta").await;
    let r1 = rt
        .save_room(
            &c,
            BotRoom {
                name: "Room1".into(),
                host_id: alpha.id.clone(),
                members: vec![alpha.id.clone(), beta.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let r2 = rt
        .save_room(
            &c,
            BotRoom {
                name: "Room2".into(),
                host_id: alpha.id.clone(),
                members: vec![alpha.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let r1_conv = format!("room:{}", r1.id);
    let r2_conv = format!("room:{}", r2.id);

    let dm_a = rt
        .send(&c, msg(&format!("bot:{}", alpha.id), "HOLD_DM_A"))
        .await
        .unwrap();
    let dm_b = rt
        .send(&c, msg(&format!("bot:{}", beta.id), "HOLD_DM_B"))
        .await
        .unwrap();
    let r2_a = rt.send(&c, msg(&r2_conv, "HOLD_R2_A")).await.unwrap();
    let _r1_all = rt.send(&c, msg(&r1_conv, "@all HOLD_R1")).await.unwrap();

    // Stop ONLY Beta in Room1.
    let stopped_beta = rt
        .stop_room(
            &c,
            BotRoomStopCommand {
                room_id: r1.id.clone(),
                member_id: Some(beta.id.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(stopped_beta, 1);

    let snap1 = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(snap1.tasks.iter().any(|t| {
        t.conversation_id == r1_conv && t.bot_id == beta.id && t.state == BotState::Cancelled
    }));
    assert!(snap1
        .tasks
        .iter()
        .any(|t| { t.conversation_id == r1_conv && t.bot_id == alpha.id && !t.state.terminal() }));
    assert!(!snap1
        .tasks
        .iter()
        .find(|t| t.task_id == dm_a.task_id)
        .unwrap()
        .state
        .terminal());
    assert!(!snap1
        .tasks
        .iter()
        .find(|t| t.task_id == dm_b.task_id)
        .unwrap()
        .state
        .terminal());
    assert!(!snap1
        .tasks
        .iter()
        .find(|t| t.task_id == r2_a.task_id)
        .unwrap()
        .state
        .terminal());
    assert!(snap1.messages.iter().any(|e| {
        e.conversation_id == r1_conv
            && e.from == format!("bot:{}", beta.id)
            && e.in_chat()
            && e.room_mode == Some(BotRoomMessageKind::Visible)
            && e.payload.text == "Stopped"
    }));

    // Stop ALL remaining active tasks in Room1 (Alpha).
    let stopped_all = rt
        .stop_room(
            &c,
            BotRoomStopCommand {
                room_id: r1.id.clone(),
                member_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(stopped_all, 1);

    let snap2 = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(snap2
        .tasks
        .iter()
        .filter(|t| t.conversation_id == r1_conv)
        .all(|t| t.state == BotState::Cancelled));
    assert!(snap2.messages.iter().any(|e| {
        e.conversation_id == r1_conv
            && e.from == format!("bot:{}", alpha.id)
            && e.in_chat()
            && e.room_mode == Some(BotRoomMessageKind::Visible)
            && e.payload.text == "Stopped"
    }));
    for tid in [&dm_a.task_id, &dm_b.task_id, &r2_a.task_id] {
        assert!(
            !snap2
                .tasks
                .iter()
                .find(|t| t.task_id == *tid)
                .unwrap()
                .state
                .terminal(),
            "Task {tid} outside Room1 must remain active"
        );
    }
}

#[tokio::test]
async fn removing_room_member_cancels_its_room_tasks_without_affecting_its_private_dm() {
    let ports = Arc::new(GroupPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();
    let chief = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Chief".into(),
                is_main: Some(true),
                autonomous: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let bob = new_bot(&rt, &c, "Bob").await;

    let mut r1 = rt
        .save_room(
            &c,
            BotRoom {
                name: "Room1".into(),
                host_id: chief.id.clone(),
                members: vec![chief.id.clone(), bob.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let r2 = rt
        .save_room(
            &c,
            BotRoom {
                name: "Room2".into(),
                host_id: chief.id.clone(),
                members: vec![chief.id.clone(), bob.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let r1_conv = format!("room:{}", r1.id);
    let r2_conv = format!("room:{}", r2.id);

    // Queue active tasks for Bob in Room1, Room2, and private DM bot:Bob.
    let dm_bob = rt
        .send(&c, msg(&format!("bot:{}", bob.id), "Private work"))
        .await
        .unwrap();
    let r1_bob = rt.send(&c, msg(&r1_conv, "@Bob room1 task")).await.unwrap();
    let r2_bob = rt.send(&c, msg(&r2_conv, "@Bob room2 task")).await.unwrap();

    // 1) User removes Bob from Room1 via save_room -> cancels ONLY r1_bob!
    r1.members.retain(|m| m != &bob.id);
    rt.save_room(&c, r1, false).await.unwrap();

    let snap1 = rt.snapshot(&c.owner, 0).await.unwrap();
    assert_eq!(
        snap1
            .tasks
            .iter()
            .find(|t| t.task_id == r1_bob.task_id)
            .unwrap()
            .state,
        BotState::Cancelled,
        "Removed member's task in Room1 must be cancelled immediately"
    );
    assert!(
        !snap1
            .tasks
            .iter()
            .find(|t| t.task_id == r2_bob.task_id)
            .unwrap()
            .state
            .terminal(),
        "Member's task in Room2 must remain untouched"
    );
    assert!(
        !snap1
            .tasks
            .iter()
            .find(|t| t.task_id == dm_bob.task_id)
            .unwrap()
            .state
            .terminal(),
        "Member's private DM task must remain untouched"
    );

    // 2) Model removes Bob from Room2 via team_action(update_group) -> cancels ONLY r2_bob, DM untouched!
    ports.hold_request("Private work");
    ports.hold_request("@Bob room2 task");
    let r2_id = r2.id.clone();
    let chief_id = chief.id.clone();
    ports.set_handler(move |prompt, _| {
        if prompt["identity"]["name"] == "Chief" && prompt["request"] == "Remove Bob from Room2" {
            let has_tool = prompt["updates"]
                .as_array()
                .is_some_and(|u| u.iter().any(|row| row["source"] == "tool"));
            if !has_tool {
                return Ok(json!({
                    "arguments": {
                        "action": "team_action",
                        "text": "Removing Bob",
                        "team_action": {
                            "op": "update_group",
                            "room_id": r2_id,
                            "members": [chief_id]
                        }
                    }
                }));
            }
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": "Removed Bob from Room2",
                    "verified": true,
                    "verification": "updated"
                }
            }));
        }
        Ok(json!({
            "arguments": {
                "action": "answer",
                "text": "ok",
                "verified": true,
                "verification": "ok"
            }
        }))
    });

    let runner = serve(&rt);
    let remove_req = rt
        .send(
            &c,
            msg(&format!("bot:{}", chief.id), "Remove Bob from Room2"),
        )
        .await
        .unwrap();
    let snap2 = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == remove_req.task_id && t.state == BotState::Completed)
    })
    .await;
    assert_eq!(
        snap2
            .tasks
            .iter()
            .find(|t| t.task_id == r2_bob.task_id)
            .unwrap()
            .state,
        BotState::Cancelled,
        "Model update_group member removal must cancel Bob's Room2 task"
    );
    assert!(
        !snap2
            .tasks
            .iter()
            .find(|t| t.task_id == dm_bob.task_id)
            .unwrap()
            .state
            .terminal(),
        "Model update_group member removal must NOT affect Bob's private DM"
    );

    ports.hold_release.notify_waiters();
    runner.abort();
}

#[tokio::test]
async fn stagnation_agent_verdict_continue_keeps_room_and_concurrent_work_running() {
    let ports = Arc::new(GroupPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();
    let admin = new_bot(&rt, &c, "Admin").await;
    let worker = new_bot(&rt, &c, "Worker").await;
    let helper = new_bot(&rt, &c, "Helper").await;
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "ContinueRoom".into(),
                host_id: admin.id.clone(),
                members: vec![admin.id.clone(), worker.id.clone(), helper.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let conv = format!("room:{}", room.id);

    // Hold Helper's concurrent active room job so we verify it is NOT cancelled.
    ports.hold_request("@Helper long analysis");
    let worker_target = format!("bot:{}", worker.id);
    let delegations = Arc::new(AtomicUsize::new(0));
    let delegations_cb = delegations.clone();
    let saw_active_helper = Arc::new(AtomicUsize::new(0));
    let saw_active_helper_cb = saw_active_helper.clone();
    let helper_id = helper.id.clone();

    ports.set_handler(move |prompt, tool| {
        if prompt["mode"] == "room_stagnation_review" {
            assert_eq!(tool["name"], "bot_stagnation_verdict");
            if prompt["active_jobs"]
                .as_array()
                .is_some_and(|jobs| jobs.iter().any(|j| j["bot_id"] == helper_id))
            {
                saw_active_helper_cb.fetch_add(1, Ordering::SeqCst);
            }
            return Ok(json!({
                "tool": "bot_stagnation_verdict",
                "arguments": {
                    "verdict": "continue",
                    "reason": "Helper is actively running a separate analysis task in the room."
                }
            }));
        }
        let name = prompt["identity"]["name"].as_str().unwrap_or_default();
        let req = prompt["request"].as_str().unwrap_or_default();
        if name == "Admin" && req == "Coordinate checks" {
            let n = delegations_cb.fetch_add(1, Ordering::SeqCst);
            if n < 3 {
                return Ok(json!({
                    "arguments": {
                        "action": "delegate",
                        "text": "",
                        "announce": false,
                        "report_first": "off",
                        "assignments": [
                            {"target": worker_target, "objective": "Poll status"}
                        ]
                    }
                }));
            }
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": "Continued and completed after verdict",
                    "verified": true,
                    "verification": "all polls finished"
                }
            }));
        }
        if name == "Worker" && req == "Poll status" {
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": "waiting for upstream check",
                    "verified": true,
                    "verification": "checked"
                }
            }));
        }
        Ok(json!({
            "arguments": {
                "action": "answer",
                "text": "helper analysis finished",
                "verified": true,
                "verification": "analyzed"
            }
        }))
    });

    let runner = serve(&rt);
    let helper_req = rt
        .send(&c, msg(&conv, "@Helper long analysis"))
        .await
        .unwrap();
    wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == helper_req.task_id && t.state == BotState::Planning)
    })
    .await;

    let admin_req = rt.send(&c, msg(&conv, "Coordinate checks")).await.unwrap();
    let snap = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == admin_req.task_id && t.state == BotState::Completed)
    })
    .await;

    assert_eq!(
        saw_active_helper.load(Ordering::SeqCst),
        1,
        "Stagnation review prompt must include concurrent active Helper job"
    );
    let room_after = snap.rooms.iter().find(|r| r.id == room.id).unwrap();
    assert_ne!(
        room_after.idle_paused,
        Some(true),
        "Room must stay active when agent verdict is continue"
    );
    assert!(
        snap.messages.iter().any(|e| {
            e.conversation_id == conv
                && e.kind == BotKind::Progress
                && e.payload.text.contains("Stagnation verdict (continue)")
        }),
        "Audited continue verdict must be recorded"
    );
    let helper_task = snap
        .tasks
        .iter()
        .find(|t| t.task_id == helper_req.task_id)
        .unwrap();
    assert!(
        !helper_task.state.terminal(),
        "Concurrent Helper task must NOT be cancelled when agent verdict is continue; got {:?}",
        helper_task.state
    );

    ports.hold_release.notify_waiters();
    let snap_done = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == helper_req.task_id && t.state == BotState::Completed)
    })
    .await;
    assert_eq!(
        snap_done
            .tasks
            .iter()
            .find(|t| t.task_id == helper_req.task_id)
            .unwrap()
            .result,
        "helper analysis finished"
    );
    runner.abort();
}
