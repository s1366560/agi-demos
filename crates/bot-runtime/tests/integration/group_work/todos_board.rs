use super::*;

#[tokio::test]
async fn group_todos_enforce_100_item_cap_and_reject_non_members() {
    let ports = Arc::new(GroupWorkPorts::default());
    let (_dir, rt) = new_runtime(ports.clone());
    let c = caller();

    let chief = define_bot(&rt, &c, "Chief", true).await;
    let admin = define_bot(&rt, &c, "Lead", false).await;
    let coder = define_bot(&rt, &c, "Coder", false).await;
    let outsider = define_bot(&rt, &c, "Outsider", false).await;
    let room = create_room(
        &rt,
        &c,
        "Delivery",
        &admin.id,
        vec![admin.id.clone(), coder.id.clone()],
    )
    .await;
    let room_conv = format!("room:{}", room.id);

    // 1) Unknown / empty action and oversized text (> 200 chars) fail closed.
    assert!(rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "".into(),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "explode".into(),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "add".into(),
                text: Some("a".repeat(201)),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "add".into(),
                text: Some("   ".into()),
                ..Default::default()
            },
        )
        .await
        .is_err());

    // 2) Add up to 100 items, including exact 200-char boundary; 101st fails closed.
    let exact_200 = "x".repeat(200);
    let list = rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "add".into(),
                text: Some(exact_200.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].text, exact_200);
    assert_eq!(list[0].created_by, "user");
    let first_id = list[0].id.clone();

    for i in 1..100 {
        rt.mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "add".into(),
                text: Some(format!("todo-{i}")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let full_err = rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "add".into(),
                text: Some("overflow-101".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        full_err.contains("100"),
        "expected actionable cap error, got: {full_err}"
    );

    // 3) Check, uncheck, remove, clear completed.
    let checked = rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "check".into(),
                todo_id: Some(first_id.clone()),
                done: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let item0 = checked.iter().find(|t| t.id == first_id).unwrap();
    assert!(item0.done);
    assert_eq!(item0.done_by.as_deref(), Some("user"));
    assert!(item0.done_at.is_some());

    let cleared = rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "clear".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(cleared.len(), 99);
    let second_id = cleared[0].id.clone();
    let removed = rt
        .mutate_room_todos(
            &c,
            BotGroupTodoCommand {
                room_id: room.id.clone(),
                action: "remove".into(),
                todo_id: Some(second_id),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(removed.len(), 98);

    // 4) Bot room_action: live member can add; Main Bot can add even if not a member;
    // non-member and removed member fail closed with zero state mutation.
    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // Live member Coder adds a todo.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "todo",
                "op": "add",
                "text": "from-coder"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Added todo",
            "verified": true,
            "verification": "room_action todo add succeeded"
        }
    })));
    let r1 = rt
        .send(&c, msg(&room_conv, "@Coder add a todo"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r1.task_id, BotState::Completed).await;

    let listed = rt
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
    assert_eq!(listed.len(), 99);
    assert!(listed
        .iter()
        .any(|t| t.text == "from-coder" && t.created_by == coder.id));

    // Main Bot (not in room.members) can still add todo to any group per Role Matrix.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "todo",
                "op": "add",
                "room_id": room.id,
                "text": "from-chief"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Added for Delivery",
            "verified": true,
            "verification": "main bot todo add"
        }
    })));
    let r_chief = rt
        .send(
            &c,
            msg(&format!("bot:{}", chief.id), "Add todo to Delivery"),
        )
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_chief.task_id, BotState::Completed).await;
    let listed = rt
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
    assert_eq!(listed.len(), 100);
    assert!(listed
        .iter()
        .any(|t| t.text == "from-chief" && t.created_by == chief.id));

    // Outsider regular Bot attempting room_action(todo) on Delivery fails closed with zero mutation.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "todo",
                "op": "remove",
                "room_id": room.id,
                "todo_id": listed[0].id
            }
        }
    })));
    let r_out = rt
        .send(
            &c,
            msg(&format!("bot:{}", outsider.id), "Remove Delivery todo"),
        )
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_out.task_id, BotState::Failed).await;
    let still = rt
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
    assert_eq!(still.len(), 100);

    // Remove Coder from the room; Coder attempting room_action(todo) now fails closed.
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut cur_room = snap.rooms.into_iter().find(|r| r.id == room.id).unwrap();
    cur_room.members = vec![admin.id.clone()];
    rt.save_room(&c, cur_room, false).await.unwrap();

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "todo",
                "op": "remove",
                "room_id": room.id,
                "todo_id": still[0].id
            }
        }
    })));
    let r_removed = rt
        .send(
            &c,
            msg(&format!("bot:{}", coder.id), "Remove old room todo"),
        )
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_removed.task_id, BotState::Failed).await;
    let unchanged = rt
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
    assert_eq!(unchanged.len(), 100);

    runner.abort();
}

#[tokio::test]
async fn group_task_board_enforces_owner_updates_admin_cancel_and_user_note_posts_mention() {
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
        "Engineering",
        &admin.id,
        vec![admin.id.clone(), coder.id.clone(), reviewer.id.clone()],
    )
    .await;
    let room_conv = format!("room:{}", room.id);

    let runner = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // 1) Coder opens a board task for itself and updates progress.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "board_task",
                "op": "open",
                "objective": "Implement auth middleware",
                "progress": "Starting"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Opened task",
            "verified": true,
            "verification": "board_task open"
        }
    })));
    let r_open = rt
        .send(&c, msg(&room_conv, "@Coder open auth task"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_open.task_id, BotState::Completed).await;

    let tasks = rt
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
    assert_eq!(tasks.len(), 1);
    let task_id = tasks[0].id.clone();
    assert_eq!(tasks[0].member_id, coder.id);
    assert_eq!(tasks[0].status, BotBoardTaskStatus::Active);

    // 2) Non-owner (Reviewer) and even Group Admin CANNOT update or complete Coder's task!
    for (mention, op) in [
        ("@Reviewer", "update"),
        ("@Lead", "update"),
        ("@Lead", "complete"),
    ] {
        ports.push_llm(Ok(json!({
            "arguments": {
                "action": "room_action",
                "text": "",
                "room_action": {
                    "kind": "board_task",
                    "op": op,
                    "task_id": task_id,
                    "progress": "hijacked",
                    "result": "hijacked"
                }
            }
        })));
        let r = rt
            .send(&c, msg(&room_conv, &format!("{mention} try {op}")))
            .await
            .unwrap();
        wait_task(&rt, &c.owner, &r.task_id, BotState::Failed).await;
    }
    let after_denied = rt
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
    assert_eq!(after_denied[0].progress, "Starting");
    assert_eq!(after_denied[0].status, BotBoardTaskStatus::Active);

    // 3) Regular non-owner (Reviewer) CANNOT cancel Coder's task.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "board_task",
                "op": "cancel",
                "task_id": task_id,
                "reason": "unauthorized"
            }
        }
    })));
    let r_cancel_deny = rt
        .send(&c, msg(&room_conv, "@Reviewer try cancel"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_cancel_deny.task_id, BotState::Failed).await;

    // 4) User adds a note -> persists user_note AND posts a real "@Coder <note>" user Invite message waking Coder!
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "board_task",
                "op": "update",
                "task_id": task_id,
                "status": "review",
                "progress": "Added unit tests"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Noted and updated",
            "verified": true,
            "verification": "board_task update"
        }
    })));
    let noted = rt
        .mutate_room_board_task(
            &c,
            BotBoardTaskCommand {
                room_id: room.id.clone(),
                action: "note".into(),
                task_id: Some(task_id.clone()),
                note: Some("Please add edge-case tests".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        noted[0].user_note.as_deref(),
        Some("Please add edge-case tests")
    );

    // Wait for Coder's invited job spawned by the user note to complete.
    wait_until(|| {
        let rt = rt.clone();
        let key = c.owner.clone();
        let tid = task_id.clone();
        let rid = room.id.clone();
        Box::pin(async move {
            let snap = rt.snapshot(&key, 0).await.unwrap();
            snap.rooms
                .iter()
                .find(|r| r.id == rid)
                .and_then(|r| r.board_tasks.as_ref())
                .and_then(|ts| ts.iter().find(|t| t.id == tid))
                .is_some_and(|t| t.status == BotBoardTaskStatus::Review)
        })
    })
    .await;

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let user_note_msg = snap
        .messages
        .iter()
        .find(|m| {
            m.conversation_id == room_conv
                && m.from == "user"
                && m.payload.text == "@Coder Please add edge-case tests"
        })
        .expect("user note must post a real @Member user message in the room");
    assert_eq!(user_note_msg.room_mode, Some(BotRoomMessageKind::Invite));

    // 5) Owner (Coder) completes own task.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "board_task",
                "op": "complete",
                "task_id": task_id,
                "result": "Auth middleware merged and tested"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Done",
            "verified": true,
            "verification": "board_task complete"
        }
    })));
    let r_done = rt
        .send(&c, msg(&room_conv, "@Coder finish auth task"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_done.task_id, BotState::Completed).await;

    let done_tasks = rt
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
    assert_eq!(done_tasks[0].status, BotBoardTaskStatus::Done);
    assert_eq!(done_tasks[0].result, "Auth middleware merged and tested");

    // 6) Group Admin cancels a second task; Main Bot cancels a third task.
    let opened2 = rt
        .mutate_room_board_task(
            &c,
            BotBoardTaskCommand {
                room_id: room.id.clone(),
                action: "open".into(),
                member_id: Some(coder.id.clone()),
                objective: Some("Task 2".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let t2_id = opened2.last().unwrap().id.clone();

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "board_task",
                "op": "cancel",
                "task_id": t2_id,
                "reason": "Superseded by new plan"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Cancelled Task 2",
            "verified": true,
            "verification": "admin cancel"
        }
    })));
    let r_admin_cancel = rt
        .send(&c, msg(&room_conv, "@Lead cancel task 2"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_admin_cancel.task_id, BotState::Completed).await;

    let opened3 = rt
        .mutate_room_board_task(
            &c,
            BotBoardTaskCommand {
                room_id: room.id.clone(),
                action: "open".into(),
                member_id: Some(coder.id.clone()),
                objective: Some("Task 3".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let t3_id = opened3.last().unwrap().id.clone();

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "room_action",
            "text": "",
            "room_action": {
                "kind": "board_task",
                "op": "cancel",
                "room_id": room.id,
                "task_id": t3_id,
                "reason": "Main bot reprioritized"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Cancelled Task 3",
            "verified": true,
            "verification": "main bot cancel"
        }
    })));
    let r_chief_cancel = rt
        .send(
            &c,
            msg(&format!("bot:{}", chief.id), "Cancel Task 3 in Engineering"),
        )
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &r_chief_cancel.task_id, BotState::Completed).await;

    let final_tasks = rt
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
    let t2 = final_tasks.iter().find(|t| t.id == t2_id).unwrap();
    assert_eq!(t2.status, BotBoardTaskStatus::Cancelled);
    assert_eq!(t2.cancel_reason.as_deref(), Some("Superseded by new plan"));
    let t3 = final_tasks.iter().find(|t| t.id == t3_id).unwrap();
    assert_eq!(t3.status, BotBoardTaskStatus::Cancelled);
    assert_eq!(t3.cancel_reason.as_deref(), Some("Main bot reprioritized"));

    // Text caps enforced fail-closed.
    assert!(rt
        .mutate_room_board_task(
            &c,
            BotBoardTaskCommand {
                room_id: room.id.clone(),
                action: "open".into(),
                member_id: Some(coder.id.clone()),
                objective: Some("o".repeat(201)),
                ..Default::default()
            },
        )
        .await
        .is_err());
    assert!(rt
        .mutate_room_board_task(
            &c,
            BotBoardTaskCommand {
                room_id: room.id.clone(),
                action: "note".into(),
                task_id: Some(task_id),
                note: Some("n".repeat(501)),
                ..Default::default()
            },
        )
        .await
        .is_err());

    runner.abort();
}
