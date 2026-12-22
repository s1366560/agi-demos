use super::*;

#[tokio::test]
async fn main_bot_dm_keeps_room_action_while_regular_and_private_dm_strip_it() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();

    let chief = define_bot(&rt, &c, "Chief", true).await;
    let coder = define_bot(&rt, &c, "Coder", false).await;
    let vault = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Vault".into(),
                role: "Private".into(),
                private: Some(true),
                autonomous: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let room = create_room(&rt, &c, "Ops", &coder.id, vec![coder.id.clone()]).await;

    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // 1) Main Bot in DM when a non-archived room exists MUST expose room_action with valid op enum.
    let r_chief = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "Chief DM with room"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_chief.task_id, BotState::Completed).await;

    // 2) Regular Bot in DM MUST strip room_action.
    let r_coder = rt
        .send(&c, msg(&format!("bot:{}", coder.id), "Coder DM"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_coder.task_id, BotState::Completed).await;

    // 3) Private Bot in DM MUST strip room_action.
    let r_vault = rt
        .send(&c, msg(&format!("bot:{}", vault.id), "Vault DM"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_vault.task_id, BotState::Completed).await;

    // 4) Archive the only room -> Main Bot in DM strips room_action when no active rooms exist.
    let mut archived_room = room;
    archived_room.archived = true;
    rt.save_room(&c, archived_room, false).await.unwrap();
    let r_chief_none = rt
        .send(
            &c,
            msg(&format!("bot:{}", chief.id), "Chief DM no active rooms"),
        )
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_chief_none.task_id, BotState::Completed).await;

    let prompts = ports.seen_prompts.lock().unwrap().clone();
    let tools = ports.seen_tools.lock().unwrap().clone();

    let tool_for = |req: &str| -> Value {
        let idx = prompts
            .iter()
            .position(|p| p["request"] == req)
            .unwrap_or_else(|| panic!("missing prompt for {req}"));
        tools[idx].clone()
    };

    let chief_tool = tool_for("Chief DM with room");
    let chief_actions = chief_tool["parameters"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    assert!(
        chief_actions.contains(&json!("room_action")),
        "Main Bot in DM with active rooms must expose room_action"
    );
    let room_ops = chief_tool["parameters"]["properties"]["room_action"]["properties"]["op"]
        ["enum"]
        .as_array()
        .expect("room_action op enum");
    assert!(room_ops.contains(&json!("pass")));
    assert!(room_ops.contains(&json!("complete")));
    assert!(!room_ops.contains(&json!("note")));

    for req in ["Coder DM", "Vault DM", "Chief DM no active rooms"] {
        let t = tool_for(req);
        let actions = t["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(
            !actions.contains(&json!("room_action")),
            "room_action must be stripped for {req}"
        );
        assert!(t["parameters"]["properties"].get("room_action").is_none());
    }

    runner.abort();
}

#[tokio::test]
async fn goal_revise_rejects_blank_or_oversized_stage_evidence_and_strips_invalid_stage_fields() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports);
    let c = caller();

    let admin = define_bot(&rt, &c, "Lead", false).await;
    let room = create_room(&rt, &c, "ReviseRoom", &admin.id, vec![admin.id.clone()]).await;

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Three Stage Goal".into()),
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
            acceptance: Some("All three stages pass".into()),
            stages: Some(vec![
                BotGoalStage {
                    title: "S0".into(),
                    acceptance: "A0".into(),
                    ..Default::default()
                },
                BotGoalStage {
                    title: "S1".into(),
                    acceptance: "A1".into(),
                    ..Default::default()
                },
                BotGoalStage {
                    title: "S2".into(),
                    acceptance: "A2".into(),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Pass stage 0 with verified evidence and add a rework note on stage 1 (now Active).
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "pass".into(),
            evidence: Some("stage-0-verified".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "rework".into(),
            rework_note: Some("old-note".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // 1) Reject blank/whitespace or oversized stage evidence and oversized rework_note with zero mutation.
    let bad_revisions = vec![
        vec![
            BotGoalStage {
                title: "S0".into(),
                acceptance: "A0".into(),
                evidence: Some("   ".into()),
                ..Default::default()
            },
            BotGoalStage {
                title: "S1".into(),
                acceptance: "A1".into(),
                ..Default::default()
            },
        ],
        vec![
            BotGoalStage {
                title: "S0".into(),
                acceptance: "A0".into(),
                evidence: Some("e".repeat(2001)),
                ..Default::default()
            },
            BotGoalStage {
                title: "S1".into(),
                acceptance: "A1".into(),
                ..Default::default()
            },
        ],
        vec![
            BotGoalStage {
                title: "S0".into(),
                acceptance: "A0".into(),
                ..Default::default()
            },
            BotGoalStage {
                title: "S1".into(),
                acceptance: "A1".into(),
                rework_note: Some("r".repeat(501)),
                ..Default::default()
            },
        ],
    ];
    for bad_stages in bad_revisions {
        assert!(rt
            .mutate_room_goal(
                &c,
                BotGroupGoalCommand {
                    room_id: room.id.clone(),
                    action: "revise".into(),
                    stages: Some(bad_stages),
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
    assert_eq!(
        unchanged.stages[0].evidence.as_deref(),
        Some("stage-0-verified")
    );
    assert_eq!(unchanged.stages[1].rework_note.as_deref(), Some("old-note"));

    // 2) Valid revise strips smuggled evidence on active/pending stages, clears rework_note on
    // passed/pending stages, preserves passed stage evidence when omitted, and preserves active rework_note when omitted.
    let revised = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "revise".into(),
                stages: Some(vec![
                    BotGoalStage {
                        title: "S0-revised".into(),
                        acceptance: "A0".into(),
                        evidence: None,
                        rework_note: Some("stale-passed-note".into()),
                        ..Default::default()
                    },
                    BotGoalStage {
                        title: "S1-revised".into(),
                        acceptance: "A1".into(),
                        evidence: Some("smuggled-active-evidence".into()),
                        rework_note: None,
                        ..Default::default()
                    },
                    BotGoalStage {
                        title: "S2-revised".into(),
                        acceptance: "A2".into(),
                        evidence: Some("smuggled-pending-evidence".into()),
                        rework_note: Some("smuggled-pending-note".into()),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(revised.stages[0].status, BotGoalStageStatus::Passed);
    assert_eq!(
        revised.stages[0].evidence.as_deref(),
        Some("stage-0-verified")
    );
    assert_eq!(revised.stages[0].rework_note, None);

    assert_eq!(revised.stages[1].status, BotGoalStageStatus::Active);
    assert_eq!(revised.stages[1].evidence, None);
    assert_eq!(revised.stages[1].rework_note.as_deref(), Some("old-note"));

    assert_eq!(revised.stages[2].status, BotGoalStageStatus::Pending);
    assert_eq!(revised.stages[2].evidence, None);
    assert_eq!(revised.stages[2].rework_note, None);

    // 3) Explicit valid evidence override on passed stage + trimming blank rework_note on active stage.
    let revised2 = rt
        .mutate_room_goal(
            &c,
            BotGroupGoalCommand {
                room_id: room.id.clone(),
                action: "revise".into(),
                stages: Some(vec![
                    BotGoalStage {
                        title: "S0-revised".into(),
                        acceptance: "A0".into(),
                        evidence: Some("  stage-0-override  ".into()),
                        ..Default::default()
                    },
                    BotGoalStage {
                        title: "S1-revised".into(),
                        acceptance: "A1".into(),
                        rework_note: Some("   ".into()),
                        ..Default::default()
                    },
                    BotGoalStage {
                        title: "S2-revised".into(),
                        acceptance: "A2".into(),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        revised2.stages[0].evidence.as_deref(),
        Some("stage-0-override")
    );
    assert_eq!(revised2.stages[1].rework_note, None);
}

#[tokio::test]
async fn unknown_room_tool_outcome_and_idle_paused_job_completion_do_not_spawn_goal_check() {
    // Part A: Interrupted effectful room tool ending in BotState::Unknown MUST NOT spawn an Admin check turn.
    let ports = Arc::new(GroupWorkPorts::default());
    ports.set_catalog_tools(vec![json!({
        "name": "write",
        "description": "Write a file",
        "available": true,
        "binding": "b-write",
        "parameters": {
            "type": "object",
            "required": ["path", "content"],
            "properties": {
                "path": {"type": "string"},
                "content": {"type": "string"}
            }
        }
    })]);
    ports.set_tool_invoke_err(Some("transport dropped mid-write".into()));
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();

    let admin = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "Lead".into(),
                role: "Lead".into(),
                workspace: ".".into(),
                tools: vec!["write".into()],
                preapproved: vec!["write".into()],
                autonomous: Some(false),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    let room = create_room(&rt, &c, "UnknownRoom", &admin.id, vec![admin.id.clone()]).await;
    let room_conv = format!("room:{}", room.id);

    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Write Goal".into()),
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
            acceptance: Some("File written".into()),
            stages: Some(vec![BotGoalStage {
                title: "Write".into(),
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

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "tool",
            "text": "Writing output",
            "tool": "write",
            "arguments": {"path": "out.txt", "content": "hello"}
        }
    })));
    let r_unknown = rt
        .send(&c, msg(&room_conv, "Write out.txt now"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_unknown.task_id, BotState::Unknown).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        ports.llm_calls.load(Ordering::SeqCst),
        1,
        "BotState::Unknown MUST NOT spawn an Admin goal auto-advance check turn"
    );
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let goal = snap
        .rooms
        .iter()
        .find(|r| r.id == room.id)
        .unwrap()
        .goal
        .as_ref()
        .unwrap();
    assert!(!goal.waiting_user);
    runner.abort();

    // Part B: Finish an ACTUAL room job while room.idle_paused == Some(true) (exercising
    // on_room_goal_job_finished) and confirm ZERO Admin check turn is spawned.
    let ports2 = Arc::new(GroupWorkPorts::default());
    let (_dir2, rt2) = new_runtime(ports2.clone());
    let c2 = caller();
    let admin2 = define_bot(&rt2, &c2, "Lead", false).await;
    let coder2 = define_bot(&rt2, &c2, "Coder", false).await;
    let room2 = create_room(
        &rt2,
        &c2,
        "PausedJobRoom",
        &admin2.id,
        vec![admin2.id.clone(), coder2.id.clone()],
    )
    .await;
    let conv2 = format!("room:{}", room2.id);

    rt2.mutate_room_goal(
        &c2,
        BotGroupGoalCommand {
            room_id: room2.id.clone(),
            action: "draft".into(),
            title: Some("Paused Goal".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    rt2.mutate_room_goal(
        &c2,
        BotGroupGoalCommand {
            room_id: room2.id.clone(),
            action: "start".into(),
            acceptance: Some("Done".into()),
            stages: Some(vec![BotGoalStage {
                title: "S1".into(),
                acceptance: "A1".into(),
                ..Default::default()
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let runner2 = tokio::spawn({
        let rt2 = rt2.clone();
        async move { rt2.serve().await }
    });

    let held_text = "@Coder work before pause";
    ports2.hold_request(held_text);
    ports2.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Finished while room paused",
            "verified": true,
            "verification": "done"
        }
    })));
    let r_job = rt2.send(&c2, msg(&conv2, held_text)).await.unwrap();
    ports2.hold_entered.notified().await;

    // Pause the room while Coder's job is actively running, then release Coder to complete!
    let snap2 = rt2.snapshot(&c2.owner, 0).await.unwrap();
    let mut paused = snap2.rooms.into_iter().find(|r| r.id == room2.id).unwrap();
    paused.idle_paused = Some(true);
    paused.idle_pause_reason = Some("Paused mid-flight".into());
    rt2.save_room(&c2, paused, false).await.unwrap();
    ports2.hold_release.notify_waiters();

    wait_task(&rt2, &c2.owner, &r_job.task_id, BotState::Completed).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        ports2.llm_calls.load(Ordering::SeqCst),
        1,
        "Completing a room job while idle_paused == Some(true) must spawn zero Admin check turns"
    );

    runner2.abort();
}

#[tokio::test]
async fn revoked_membership_mid_flight_removed_board_owner_and_demoted_admin_fail_closed() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();

    let lead = define_bot(&rt, &c, "Lead", false).await;
    let coder = define_bot(&rt, &c, "Coder", false).await;
    let reviewer = define_bot(&rt, &c, "Reviewer", false).await;
    let room = create_room(
        &rt,
        &c,
        "RevokeRoom",
        &lead.id,
        vec![lead.id.clone(), coder.id.clone(), reviewer.id.clone()],
    )
    .await;
    let room_conv = format!("room:{}", room.id);

    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // (a) Mid-flight room membership revocation invalidates active turn before room_action mutates state.
    let held_text = "@Coder add midflight todo";
    ports.hold_request(held_text);
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "todo",
                "op": "add",
                "text": "midflight-sneak"
            }
        }
    })));
    let r_mid = rt.send(&c, msg(&room_conv, held_text)).await.unwrap();
    ports.hold_entered.notified().await;

    // Remove Coder from room while its LLM call is in flight!
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut r_without_coder = snap.rooms.into_iter().find(|r| r.id == room.id).unwrap();
    r_without_coder.members = vec![lead.id.clone(), reviewer.id.clone()];
    rt.save_room(&c, r_without_coder, false).await.unwrap();
    ports.hold_release.notify_waiters();

    wait_until(|| {
        let rt = rt.clone();
        let key = c.owner.clone();
        let tid = r_mid.task_id.clone();
        Box::pin(async move {
            let snap = rt.snapshot(&key, 0).await.unwrap();
            snap.tasks
                .into_iter()
                .find(|t| t.task_id == tid)
                .is_some_and(|t| matches!(t.state, BotState::Cancelled | BotState::Failed))
        })
    })
    .await;
    let todos_after = rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "list".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        todos_after.is_empty(),
        "Mid-flight removed member must never mutate room todos"
    );

    // (b) Removed task owner cannot update, complete, or cancel their prior board_task.
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut r_with_coder = snap.rooms.into_iter().find(|r| r.id == room.id).unwrap();
    r_with_coder.members = vec![lead.id.clone(), coder.id.clone(), reviewer.id.clone()];
    rt.save_room(&c, r_with_coder, false).await.unwrap();

    let board = rt
        .mutate_room_board_task(
            &c,
            BotBoardTaskCommand {
                room_id: room.id.clone(),
                action: "open".into(),
                member_id: Some(coder.id.clone()),
                objective: Some("Coder task".into()),
                progress: Some("Initial".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let btask_id = board[0].id.clone();

    // Remove Coder again, then attempt update, complete, and cancel from Coder's DM.
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut r_removed = snap.rooms.into_iter().find(|r| r.id == room.id).unwrap();
    r_removed.members = vec![lead.id.clone(), reviewer.id.clone()];
    rt.save_room(&c, r_removed, false).await.unwrap();

    for (op, extra) in [
        ("update", json!({"progress": "post-removal"})),
        ("complete", json!({"result": "post-removal"})),
        ("cancel", json!({"reason": "post-removal"})),
    ] {
        let mut ra = json!({
            "kind": "board_task",
            "op": op,
            "room_id": room.id,
            "task_id": btask_id
        });
        for (k, v) in extra.as_object().unwrap() {
            ra[k] = v.clone();
        }
        ports.push_llm(Ok(json!({
            "arguments": {"action": "room_action", "text": "", "room_action": ra}
        })));
        let r_try = rt
            .send(
                &c,
                msg(
                    &format!("bot:{}", coder.id),
                    &format!("Try {op} after removal"),
                ),
            )
            .await
            .unwrap();
        wait_task(&rt, &c.owner, &r_try.task_id, BotState::Failed).await;
    }
    let board_after = rt
        .mutate_room_board_task(
            &c,
            BotBoardTaskCommand {
                room_id: room.id.clone(),
                action: "show".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(board_after[0].status, BotBoardTaskStatus::Active);
    assert_eq!(board_after[0].progress, "Initial");
    assert!(board_after[0].result.is_empty());

    // (c) Demoted / removed Group Admin cannot mutate group_goal.
    rt.mutate_room_goal(
        &c,
        BotGroupGoalCommand {
            room_id: room.id.clone(),
            action: "draft".into(),
            title: Some("Admin Guard Goal".into()),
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
                title: "S1".into(),
                acceptance: "A1".into(),
                ..Default::default()
            }]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // Pause first so auto-advance doesn't race, then transfer host_id to Reviewer (demoting Lead).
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

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut r_demoted = snap.rooms.into_iter().find(|r| r.id == room.id).unwrap();
    r_demoted.host_id = reviewer.id.clone();
    rt.save_room(&c, r_demoted, false).await.unwrap();

    // Demoted Lead (still regular member) cannot resume/stop goal.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {"kind": "goal", "op": "resume"}
        }
    })));
    let r_demoted_try = rt
        .send(&c, msg(&room_conv, "@Lead resume goal after demotion"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_demoted_try.task_id, BotState::Failed).await;

    // Remove Lead from room completely -> Lead cannot even show or mutate goal from DM.
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut r_no_lead = snap.rooms.into_iter().find(|r| r.id == room.id).unwrap();
    r_no_lead.members = vec![reviewer.id.clone()];
    rt.save_room(&c, r_no_lead, false).await.unwrap();

    for op in ["show", "resume", "stop"] {
        ports.push_llm(Ok(json!({
            "arguments": {
                "action": "room_action",
                "text": "",
                "room_action": {"kind": "goal", "op": op, "room_id": room.id}
            }
        })));
        let r_removed_lead = rt
            .send(
                &c,
                msg(&format!("bot:{}", lead.id), &format!("Removed Lead {op}")),
            )
            .await
            .unwrap();
        wait_task(&rt, &c.owner, &r_removed_lead.task_id, BotState::Failed).await;
    }

    let goal_final = rt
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
    assert_eq!(goal_final.status, BotGoalStatus::Paused);

    runner.abort();
}
