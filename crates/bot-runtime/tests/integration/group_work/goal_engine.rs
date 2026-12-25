use super::*;

fn two_stages(coder_id: &str, reviewer_id: &str) -> Vec<BotGoalStage> {
    vec![
        BotGoalStage {
            title: "Build".into(),
            acceptance: "Unit tests green".into(),
            status: BotGoalStageStatus::Pending,
            evidence: None,
            rework_note: None,
            tasks: vec![
                BotGoalTask {
                    id: "gt-1".into(),
                    member_id: coder_id.into(),
                    title: "Write engine".into(),
                    status: BotGoalTaskStatus::Pending,
                    report: None,
                },
                BotGoalTask {
                    id: "gt-2".into(),
                    member_id: reviewer_id.into(),
                    title: "Audit edge cases".into(),
                    status: BotGoalTaskStatus::Pending,
                    report: None,
                },
            ],
        },
        BotGoalStage {
            title: "Verify".into(),
            acceptance: "Integration tests green".into(),
            status: BotGoalStageStatus::Pending,
            evidence: None,
            rework_note: None,
            tasks: vec![],
        },
    ]
}

#[tokio::test]
async fn group_goal_state_machine_roles_evidence_caps_and_malformed_room_action_fail_closed() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();

    let chief = define_bot(&rt, &c, "Chief", true).await;
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let coder = define_bot(&rt, &c, "Coder", false).await;
    let reviewer = define_bot(&rt, &c, "Reviewer", false).await;
    let room = create_room(
        &rt,
        &c,
        "Launch",
        &admin.id,
        vec![admin.id.clone(), coder.id.clone(), reviewer.id.clone()],
    )
    .await;
    let room_conv = format!("room:{}", room.id);

    // 1) Text caps and unknown/empty action rejected fail-closed.
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "".into(),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "draft".into(),
                title: Some("t".repeat(121)),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "draft".into(),
                title: Some("Ship".into()),
                objective: Some("o".repeat(2001)),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "draft".into(),
                title: Some("Ship".into()),
                acceptance: Some("a".repeat(2001)),
                ..Default::default()
            },
        )
        .await
        .is_err());
    // Cannot start before drafting.
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "start".into(),
                acceptance: Some("All green".into()),
                stages: Some(two_stages(&coder.id, &reviewer.id)),
                ..Default::default()
            },
        )
        .await
        .is_err());

    // 2) Draft -> Start -> Active.
    let drafted = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "draft".into(),
                title: Some("Release v2".into()),
                objective: Some("Deliver staged goal engine".into()),
                constraints: Some(vec!["No regressions".into()]),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .expect("drafted goal");
    assert_eq!(drafted.status, BotGoalStatus::Drafting);

    let active = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "start".into(),
                acceptance: Some("All checks green".into()),
                stages: Some(two_stages(&coder.id, &reviewer.id)),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .expect("active goal");
    assert_eq!(active.status, BotGoalStatus::Active);
    assert_eq!(active.current_stage, 0);
    assert_eq!(active.stages[0].status, BotGoalStageStatus::Active);
    assert_eq!(active.stages[1].status, BotGoalStageStatus::Pending);

    // 3) Review Focus #3: Empty/whitespace evidence on pass or complete fails with ZERO state mutation!
    for bad_ev in [None, Some("".into()), Some("   \t\n  ".into())] {
        assert!(rt
            .mutate_room_goal(
                &c,
                BotGroupGoalCommand {
                    room_id: room.id.clone(),
                    action: "pass".into(),
                    evidence: bad_ev.clone(),
                    ..Default::default()
                },
            )
            .await
            .is_err());
        assert!(rt
            .mutate_room_goal(
                &c,
                BotGroupGoalCommand {
                    room_id: room.id.clone(),
                    action: "complete".into(),
                    summary: Some("Done".into()),
                    evidence: bad_ev,
                    ..Default::default()
                },
            )
            .await
            .is_err());
    }
    let unchanged = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "show".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.current_stage, 0);
    assert_eq!(unchanged.status, BotGoalStatus::Active);
    assert_eq!(unchanged.stages[0].status, BotGoalStageStatus::Active);

    // Cannot clear while Active.
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "clear".into(),
                ..Default::default()
            },
        )
        .await
        .is_err());

    // 4) Rework, Pause, Resume, Pass stage 0 -> advances to stage 1, Complete -> past_goals + Main Bot DM.
    let reworked = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "rework".into(),
                rework_note: Some("Cover malformed payload cases".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reworked.stages[0].rework_note.as_deref(),
        Some("Cover malformed payload cases")
    );

    let paused = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "pause".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(paused.status, BotGoalStatus::Paused);
    // Cannot pass while Paused.
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "pass".into(),
                evidence: Some("passed".into()),
                ..Default::default()
            },
        )
        .await
        .is_err());

    let resumed = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "resume".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.status, BotGoalStatus::Active);

    // Cannot complete before reaching the final stage.
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "complete".into(),
                summary: Some("Early".into()),
                evidence: Some("Only stage 0".into()),
                ..Default::default()
            },
        )
        .await
        .is_err());

    let passed = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "pass".into(),
                evidence: Some("cargo test passed: 42/42".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(passed.current_stage, 1);
    assert_eq!(passed.stages[0].status, BotGoalStageStatus::Passed);
    assert_eq!(
        passed.stages[0].evidence.as_deref(),
        Some("cargo test passed: 42/42")
    );
    assert_eq!(passed.stages[1].status, BotGoalStageStatus::Active);

    // 5) Bot role & malformed room_action checks (pause goal first so auto-advance won't race).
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

    // Regular member CAN show goal, CANNOT mutate goal.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {"kind": "goal", "op": "show"}
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Saw goal",
            "verified": true,
            "verification": "goal show"
        }
    })));
    let r_show = rt
        .send(&c, msg(&room_conv, "@Coder show goal"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_show.task_id, BotState::Completed).await;

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {"kind": "goal", "op": "resume"}
        }
    })));
    let r_deny = rt
        .send(&c, msg(&room_conv, "@Coder resume goal"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_deny.task_id, BotState::Failed).await;

    // Malformed room_action payloads fail closed with zero state mutation.
    let malformed_payloads = vec![
        json!("not-an-object"),
        json!(42),
        json!([1, 2]),
        json!({"kind": "unknown", "op": "show"}),
        json!({"kind": "goal", "op": "nonexistent"}),
        json!({"kind": "goal", "op": "pass", "evidence": 123}),
        json!({"kind": "goal", "op": "pass", "evidence": "   "}),
        json!({"kind": "todo", "op": "check", "todo_id": "x", "done": "yes"}),
        json!({"kind": "board_task", "op": "open", "objective": 999}),
    ];
    for bad in malformed_payloads {
        ports.push_llm(Ok(json!({
            "arguments": {
                "action": "room_action",
                "text": "",
                "room_action": bad
            }
        })));
        let r_bad = rt
            .send(&c, msg(&room_conv, "@Lead try bad room_action"))
            .await
            .unwrap();
        wait_task(&rt, &c.owner, &r_bad.task_id, BotState::Failed).await;
    }

    // Main Bot resumes & completes goal from its DM via room_action.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {"kind": "goal", "op": "resume", "room_id": room.id}
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "goal",
                "op": "complete",
                "room_id": room.id,
                "summary": "Shipped v2",
                "evidence": "All stages verified"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Goal completed",
            "verified": true,
            "verification": "goal complete"
        }
    })));
    let r_chief = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "Finish Launch goal"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_chief.task_id, BotState::Completed).await;

    // Verify completed goal + past_goals + Main Bot DM summary.
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let r_state = snap.rooms.iter().find(|r| r.id == room.id).unwrap();
    assert_eq!(
        r_state.goal.as_ref().map(|g| g.status),
        Some(BotGoalStatus::Complete)
    );
    assert_eq!(
        r_state.past_goals.as_ref().map(Vec::len),
        Some(1),
        "completed goal should be archived in past_goals"
    );
    let chief_dm = format!("bot:{}", chief.id);
    assert!(
        snap.messages.iter().any(|m| {
            m.conversation_id == chief_dm
                && m.visible == Some(true)
                && m.payload.text.contains("Release v2")
                && m.payload.text.contains("Shipped v2")
        }),
        "Main Bot DM must receive concise completion summary"
    );

    // Clear removes room.goal without duplicating past_goals.
    let cleared = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "clear".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(cleared.is_none());
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let r_state = snap.rooms.iter().find(|r| r.id == room.id).unwrap();
    assert!(r_state.goal.is_none());
    assert_eq!(r_state.past_goals.as_ref().map(Vec::len), Some(1));

    // 6) Archive 5 more goals -> past_goals stays strictly capped at 5 (oldest evicted).
    for idx in 2..=6 {
        rt.mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "draft".into(),
                title: Some(format!("Goal-{idx}")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        rt.mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "stop".into(),
                reason: Some(format!("Done-{idx}")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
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
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let past = snap
        .rooms
        .iter()
        .find(|r| r.id == room.id)
        .unwrap()
        .past_goals
        .as_ref()
        .unwrap();
    assert_eq!(past.len(), 5, "past_goals must be capped at 5");
    let titles: Vec<&str> = past.iter().map(|g| g.title.as_str()).collect();
    assert_eq!(
        titles,
        vec!["Goal-2", "Goal-3", "Goal-4", "Goal-5", "Goal-6"]
    );

    // 7) Disabling the Group Admin rejects goal mutations ("requires an active admin").
    let mut disabled_admin = snap.bots.into_iter().find(|b| b.id == admin.id).unwrap();
    disabled_admin.disabled = true;
    rt.define(&c.owner, disabled_admin).await.unwrap();
    assert!(rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "draft".into(),
                title: Some("No admin".into()),
                ..Default::default()
            },
        )
        .await
        .is_err());

    runner.abort();
}

#[tokio::test]
async fn group_goal_prompt_injection_full_for_admin_scoped_for_member_and_stripped_outside_rooms() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();

    let admin = define_bot(&rt, &c, "Lead", false).await;
    let coder = define_bot(&rt, &c, "Coder", false).await;
    let reviewer = define_bot(&rt, &c, "Reviewer", false).await;
    let room = create_room(
        &rt,
        &c,
        "Studio",
        &admin.id,
        vec![admin.id.clone(), coder.id.clone(), reviewer.id.clone()],
    )
    .await;
    let room_conv = format!("room:{}", room.id);

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Portal Redesign".into()),
            objective: Some("Modernize layout".into()),
            constraints: Some(vec!["Keep bundle under 500KB".into()]),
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
            acceptance: Some("Visual QA green".into()),
            stages: Some(two_stages(&coder.id, &reviewer.id)),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Pause first only after we test Active! Keep Active and use [PASS] on auto-advance.
    ports.set_handler(|prompt, _tool, _sys| {
        if prompt["request"]
            .as_str()
            .unwrap_or_default()
            .contains("Goal auto-advance check")
        {
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": "[PASS]",
                    "verified": true,
                    "verification": "pause check"
                }
            }));
        }
        Ok(json!({
            "arguments": {
                "action": "answer",
                "text": "Ack",
                "verified": true,
                "verification": "ack"
            }
        }))
    });

    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // 1) Admin turn sees FULL stages ledger in prompt["group_goal"] and room_action in tool schema.
    let r_admin = rt
        .send(&c, msg(&room_conv, "@Lead check goal"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_admin.task_id, BotState::Completed).await;

    // 2) Regular member (Coder) turn sees ONLY current stage + OWN tasks + constraints.
    let r_coder = rt
        .send(&c, msg(&room_conv, "@Coder check your tasks"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_coder.task_id, BotState::Completed).await;

    // 3) Outside room (DM turn to Coder): tool schema strips room_action and no group_goal in prompt.
    let r_dm = rt
        .send(&c, msg(&format!("bot:{}", coder.id), "Hello in DM"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_dm.task_id, BotState::Completed).await;

    let prompts = ports.seen_prompts.lock().unwrap().clone();
    let tools = ports.seen_tools.lock().unwrap().clone();

    let (admin_idx, admin_prompt) = prompts
        .iter()
        .enumerate()
        .find(|(_, p)| p["request"] == "@Lead check goal")
        .expect("admin prompt captured");
    assert_eq!(admin_prompt["group_goal"]["title"], "Portal Redesign");
    assert_eq!(
        admin_prompt["group_goal"]["stages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        tools[admin_idx]["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("room_action"))
    );

    let (coder_idx, coder_prompt) = prompts
        .iter()
        .enumerate()
        .find(|(_, p)| p["request"] == "@Coder check your tasks")
        .expect("coder prompt captured");
    assert_eq!(coder_prompt["group_goal"]["title"], "Portal Redesign");
    assert!(
        coder_prompt["group_goal"].get("stages").is_none(),
        "regular member must NOT receive full stages ledger"
    );
    assert_eq!(coder_prompt["group_goal"]["stage"]["title"], "Build");
    assert_eq!(
        coder_prompt["group_goal"]["constraints"],
        json!(["Keep bundle under 500KB"])
    );
    let own_tasks = coder_prompt["group_goal"]["stage"]["tasks"]
        .as_array()
        .unwrap();
    assert_eq!(own_tasks.len(), 1);
    assert_eq!(own_tasks[0]["member_id"], coder.id);
    assert!(
        tools[coder_idx]["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("room_action"))
    );

    let (dm_idx, dm_prompt) = prompts
        .iter()
        .enumerate()
        .find(|(_, p)| p["request"] == "Hello in DM")
        .expect("dm prompt captured");
    assert!(dm_prompt.get("group_goal").is_none());
    let dm_actions = tools[dm_idx]["parameters"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    assert!(
        !dm_actions.contains(&json!("room_action")),
        "room_action must be stripped outside rooms"
    );
    assert!(tools[dm_idx]["parameters"]["properties"]
        .get("room_action")
        .is_none());

    runner.abort();
}
