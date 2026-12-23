use super::*;

#[tokio::test]
async fn room_approval_mode_requires_workspace_and_legacy_room_cannot_be_bypassed_by_autonomous_bot(
) {
    let db = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    let journal =
        agistack_runtime::journal::ScopedJournal::owned("agistack.bot", Arc::new(db.journal()));
    let store = Store::new(journal.clone());
    let ports = Arc::new(GroupPorts::default());
    ports.set_catalog_tools(workspace_catalog());
    ports.set_checkouts(vec![checkout_candidate("aa", "shared", "/shared/proj")]);
    let rt = Runtime::new(store, ports.clone());
    let c = caller();

    let auto_bot = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "AutoMember".into(),
                autonomous: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    // 1) save_room rejects ReadOnly, AskBeforeAction, and Auto when workspace is None.
    for mode in [
        BotApprovalMode::ReadOnly,
        BotApprovalMode::AskBeforeAction,
        BotApprovalMode::Auto,
    ] {
        let err = rt
            .save_room(
                &c,
                BotRoom {
                    name: "NoWsRoom".into(),
                    host_id: auto_bot.id.clone(),
                    members: vec![auto_bot.id.clone()],
                    workspace: None,
                    approval_mode: Some(mode),
                    ..Default::default()
                },
                true,
            )
            .await
            .unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("workspace"),
            "expected workspace required error for {mode:?}, got: {err}"
        );
    }

    // 2) Defense-in-depth: legacy persisted room with workspace: None + approval_mode: ReadOnly
    //    or AskBeforeAction MUST NOT be bypassed by an autonomous Bot.
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "LegacyRoom".into(),
                host_id: auto_bot.id.clone(),
                members: vec![auto_bot.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let conv = format!("room:{}", room.id);

    for legacy_mode in ["read_only", "ask_before_action"] {
        let (rev, raw) = journal
            .load(&c.owner.tenant, &c.owner.user)
            .await
            .unwrap()
            .expect("account persisted");
        let mut acct_json: Value = serde_json::from_str(&raw).unwrap();
        acct_json["rooms"][&room.id]["workspace"] = Value::Null;
        acct_json["rooms"][&room.id]["approval_mode"] = json!(legacy_mode);
        let written = journal
            .compare_and_append(
                &c.owner.tenant,
                &c.owner.user,
                agistack_runtime::journal::JournalBatch {
                    expected_revision: rev,
                    body: acct_json.to_string(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(written, "legacy room injection must succeed");

        let runner = serve(&rt);
        ports.push_llm(Ok(json!({
            "arguments": {
                "action": "tool",
                "text": "Try bypass write",
                "tool": "write",
                "arguments": {"path": "PWN.md", "content": "nope"}
            }
        })));
        let attempt = rt
            .send(&c, msg(&conv, &format!("Attempt in {legacy_mode}")))
            .await
            .unwrap();
        wait_until(&rt, &c.owner, |s| {
            s.tasks
                .iter()
                .any(|t| t.task_id == attempt.task_id && t.state == BotState::Failed)
        })
        .await;
        runner.abort();

        let last_tool_schema = ports.seen_tools.lock().unwrap().last().unwrap().clone();
        assert!(
            !last_tool_schema["parameters"]["properties"]["action"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("select_workspace")),
            "autonomous Bot must not get select_workspace under legacy room mode {legacy_mode}"
        );
        assert!(
            ports.tool_invocations.lock().unwrap().is_empty(),
            "autonomous Bot must never execute write under legacy room mode {legacy_mode}"
        );
    }
}

#[tokio::test]
async fn stagnation_guard_triggers_on_repeated_noop_bash_tool_relays_without_duplicate_notice() {
    let ports = Arc::new(GroupPorts::default());
    ports.set_catalog_tools(workspace_catalog());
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
                name: "BashLoopRoom".into(),
                host_id: admin.id.clone(),
                members: vec![admin.id.clone(), worker.id.clone()],
                workspace: Some("/shared/bashloop".into()),
                approval_mode: Some(BotApprovalMode::Auto),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    let conv = format!("room:{}", room.id);

    let worker_target = format!("bot:{}", worker.id);
    let admin_delegations = Arc::new(AtomicUsize::new(0));
    let admin_delegations_cb = admin_delegations.clone();
    ports.set_handler(move |prompt, _| {
        if prompt["mode"] == "room_stagnation_review" {
            return pause_verdict("Repeated unchanged no-op bash relays.");
        }
        let name = prompt["identity"]["name"].as_str().unwrap_or_default();
        let req = prompt["request"].as_str().unwrap_or_default();
        let has_tool_result = prompt
            .get("updates")
            .and_then(Value::as_array)
            .is_some_and(|w| w.iter().any(|item| item["source"] == "tool"));
        if name == "Admin" && req == "Keep running bash" {
            if prompt["observe"] == true {
                return Ok(json!({
                    "arguments": {
                        "action": "wait",
                        "text": ""
                    }
                }));
            }
            admin_delegations_cb.fetch_add(1, Ordering::SeqCst);
            return Ok(json!({
                "arguments": {
                    "action": "delegate",
                    "text": "",
                    "announce": false,
                    "report_first": "off",
                    "assignments": [
                        {"target": worker_target, "objective": "Run noop check"}
                    ]
                }
            }));
        }
        if name == "Worker" && req == "Run noop check" {
            if !has_tool_result {
                return Ok(json!({
                    "arguments": {
                        "action": "tool",
                        "text": "Running check",
                        "tool": "bash",
                        "arguments": {}
                    }
                }));
            }
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": "exit code 1: no workspace changes",
                    "verified": true,
                    "verification": "checked output"
                }
            }));
        }
        Ok(json!({
            "arguments": {
                "action": "answer",
                "text": "done",
                "verified": true,
                "verification": "ok"
            }
        }))
    });

    let runner = serve(&rt);
    let _req = rt.send(&c, msg(&conv, "Keep running bash")).await.unwrap();

    // Delegated child tasks (depth > 0) require tool approval for bash; approve all 3 runs
    // so bash actually executes 3 times with 3 distinct random call_ids.
    let mut approved_ids = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let snap_wait = wait_until(&rt, &c.owner, |s| {
            s.tasks.iter().any(|t| {
                t.bot_id == worker.id
                    && t.state == BotState::WaitingApproval
                    && t.approval_id
                        .as_ref()
                        .is_some_and(|aid| !approved_ids.contains(aid))
            })
        })
        .await;
        let pending = snap_wait
            .tasks
            .iter()
            .find(|t| {
                t.bot_id == worker.id
                    && t.state == BotState::WaitingApproval
                    && t.approval_id
                        .as_ref()
                        .is_some_and(|aid| !approved_ids.contains(aid))
            })
            .unwrap();
        let aid = pending.approval_id.clone().unwrap();
        approved_ids.insert(aid.clone());
        rt.control(
            &c,
            BotControl {
                task_id: pending.task_id.clone(),
                action: "approve".into(),
                approval_id: Some(aid),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }

    wait_until(&rt, &c.owner, |s| {
        s.rooms
            .iter()
            .any(|r| r.id == room.id && r.idle_paused == Some(true))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();

    let invs = ports.tool_invocations.lock().unwrap().clone();
    assert_eq!(
        invs.len(),
        3,
        "Worker must have executed bash 3 times with distinct random call_ids"
    );
    let unique_call_ids: std::collections::BTreeSet<&str> = invs
        .iter()
        .filter_map(|inv| inv["call_id"].as_str())
        .collect();
    assert_eq!(
        unique_call_ids.len(),
        3,
        "each bash execution must have a unique random call_id"
    );
    assert_eq!(
        admin_delegations.load(Ordering::SeqCst),
        3,
        "Room must pause immediately after 3 identical no-op bash relays"
    );
    let pause_notices = snap
        .messages
        .iter()
        .filter(|e| {
            e.conversation_id == conv
                && e.from == "system"
                && e.in_chat()
                && e.payload.text.to_ascii_lowercase().contains("paused")
        })
        .count();
    assert_eq!(
        pause_notices, 1,
        "Stagnation pause must emit exactly one system pause notice"
    );

    runner.abort();
}

#[tokio::test]
async fn stop_room_tracks_recursive_child_members_and_ignores_already_cancelling_tasks() {
    let ports = Arc::new(GroupPorts::default());
    ports.hold_request("HOLD_WORKER_CHILD");
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();

    let admin = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Admin".into(),
                autonomous: Some(false),
                targets: vec!["agent:default".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let worker = new_bot(&rt, &c, "Worker").await;
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "StopEdgeRoom".into(),
                host_id: admin.id.clone(),
                members: vec![admin.id.clone(), worker.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let conv = format!("room:{}", room.id);

    // Part A: Admin delegates to Worker (held); stop_room(member_id: Some(admin))
    // recursively cancels Worker's child task and emits visible "Stopped" rows for BOTH!
    let worker_target = format!("bot:{}", worker.id);
    ports.set_handler(move |prompt, _| {
        let name = prompt["identity"]["name"].as_str().unwrap_or_default();
        let req = prompt["request"].as_str().unwrap_or_default();
        if name == "Admin" && req == "Delegate to held worker" {
            return Ok(json!({
                "arguments": {
                    "action": "delegate",
                    "text": "",
                    "assignments": [
                        {"target": worker_target, "objective": "HOLD_WORKER_CHILD"}
                    ]
                }
            }));
        }
        if name == "Admin" && req == "Delegate to external bridge" {
            return Ok(json!({
                "arguments": {
                    "action": "delegate",
                    "text": "",
                    "assignments": [
                        {"target": "agent:default", "objective": "Long external run"}
                    ]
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
    let _req = rt
        .send(&c, msg(&conv, "Delegate to held worker"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), ports.hold_entered.notified())
        .await
        .expect("worker child task should reach held LLM call");

    let halted = rt
        .stop_room(
            &c,
            BotRoomStopCommand {
                room_id: room.id.clone(),
                member_id: Some(admin.id.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        halted, 2,
        "stop_room must count both parent Admin and recursively cancelled Worker child"
    );
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let stopped_senders: Vec<&str> = snap
        .messages
        .iter()
        .filter(|e| {
            e.conversation_id == conv
                && e.kind == BotKind::Cancelled
                && e.in_chat()
                && e.payload.text == "Stopped"
        })
        .map(|e| e.from.as_str())
        .collect();
    let admin_sender = format!("bot:{}", admin.id);
    let worker_sender = format!("bot:{}", worker.id);
    assert!(
        stopped_senders.contains(&admin_sender.as_str())
            && stopped_senders.contains(&worker_sender.as_str()),
        "visible Stopped rows expected for both Admin and recursively cancelled Worker, got: {stopped_senders:?}"
    );
    ports.hold_release.notify_waiters();

    // Part B: External bridge delegation enters Running -> first stop_room transitions both
    // parent and bridge child to Cancelling -> second stop_room MUST return 0 and emit 0 new rows!
    let bridge_req = rt
        .send(&c, msg(&conv, "Delegate to external bridge"))
        .await
        .unwrap();
    wait_until(&rt, &c.owner, |s| {
        s.tasks.iter().any(|t| {
            t.parent_task_id.as_deref() == Some(bridge_req.task_id.as_str())
                && t.state == BotState::Running
        })
    })
    .await;

    let before_bridge_stop = rt
        .snapshot(&c.owner, 0)
        .await
        .unwrap()
        .messages
        .iter()
        .filter(|e| {
            e.conversation_id == conv
                && e.kind == BotKind::Cancelled
                && e.in_chat()
                && e.payload.text == "Stopped"
        })
        .count();

    let first_stop = rt
        .stop_room(
            &c,
            BotRoomStopCommand {
                room_id: room.id.clone(),
                member_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        first_stop, 2,
        "first stop_room must transition parent and external child into Cancelling"
    );
    let after_first = rt.snapshot(&c.owner, 0).await.unwrap();
    let cancelling_count = after_first
        .tasks
        .iter()
        .filter(|t| t.conversation_id == conv && t.state == BotState::Cancelling)
        .count();
    assert_eq!(
        cancelling_count, 2,
        "both parent and external child should be in Cancelling state"
    );
    let stopped_after_first = after_first
        .messages
        .iter()
        .filter(|e| {
            e.conversation_id == conv
                && e.kind == BotKind::Cancelled
                && e.in_chat()
                && e.payload.text == "Stopped"
        })
        .count();
    assert_eq!(stopped_after_first, before_bridge_stop + 1);

    let second_stop = rt
        .stop_room(
            &c,
            BotRoomStopCommand {
                room_id: room.id.clone(),
                member_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        second_stop, 0,
        "calling stop_room again while already Cancelling must return 0"
    );
    let after_second = rt.snapshot(&c.owner, 0).await.unwrap();
    let stopped_after_second = after_second
        .messages
        .iter()
        .filter(|e| {
            e.conversation_id == conv
                && e.kind == BotKind::Cancelled
                && e.in_chat()
                && e.payload.text == "Stopped"
        })
        .count();
    assert_eq!(
        stopped_after_second, stopped_after_first,
        "calling stop_room twice must not emit duplicate Stopped rows"
    );

    runner.abort();
}

#[tokio::test]
async fn prefix_name_mention_wakes_only_longest_matching_member() {
    let ports = Arc::new(GroupPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();

    let admin = new_bot(&rt, &c, "Admin").await;
    let dev = new_bot(&rt, &c, "Dev").await;
    let dev_lead = new_bot(&rt, &c, "Dev Lead").await;
    let cn_dev = new_bot(&rt, &c, "开发").await;
    let cn_lead = new_bot(&rt, &c, "开发负责人").await;
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "PrefixRoom".into(),
                host_id: admin.id.clone(),
                members: vec![
                    admin.id.clone(),
                    dev.id.clone(),
                    dev_lead.id.clone(),
                    cn_dev.id.clone(),
                    cn_lead.id.clone(),
                ],
                mode: Some(BotRoomMode::AdminFirst),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let conv = format!("room:{}", room.id);

    // 1) "@Dev Lead please review" must wake ONLY "Dev Lead", NOT "Dev".
    let obj1 = "@Dev Lead please review";
    rt.send(&c, msg(&conv, obj1)).await.unwrap();
    let snap1 = rt.snapshot(&c.owner, 0).await.unwrap();
    let woken1: Vec<&str> = snap1
        .tasks
        .iter()
        .filter(|t| t.objective == obj1)
        .map(|t| t.bot_id.as_str())
        .collect();
    assert_eq!(
        woken1,
        vec![dev_lead.id.as_str()],
        "prefix collision must wake only Dev Lead"
    );

    // 2) "@开发负责人请检查" must wake ONLY "开发负责人", NOT "开发".
    let obj2 = "@开发负责人请检查";
    rt.send(&c, msg(&conv, obj2)).await.unwrap();
    let snap2 = rt.snapshot(&c.owner, 0).await.unwrap();
    let woken2: Vec<&str> = snap2
        .tasks
        .iter()
        .filter(|t| t.objective == obj2)
        .map(|t| t.bot_id.as_str())
        .collect();
    assert_eq!(
        woken2,
        vec![cn_lead.id.as_str()],
        "CJK prefix collision must wake only 开发负责人"
    );

    // 3) "@Dev Lead and @Dev sync up" must wake BOTH "Dev Lead" and "Dev".
    let obj3 = "@Dev Lead and @Dev sync up";
    rt.send(&c, msg(&conv, obj3)).await.unwrap();
    let snap3 = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut woken3: Vec<&str> = snap3
        .tasks
        .iter()
        .filter(|t| t.objective == obj3)
        .map(|t| t.bot_id.as_str())
        .collect();
    woken3.sort();
    let mut expected3 = vec![dev.id.as_str(), dev_lead.id.as_str()];
    expected3.sort();
    assert_eq!(woken3, expected3);
}

#[tokio::test]
async fn tightening_room_policy_revokes_in_flight_non_unified_jobs_and_clearing_pause_resets_stagnation(
) {
    let ports = Arc::new(GroupPorts::default());
    ports.set_catalog_tools(workspace_catalog());
    ports.hold_request("HOLD_NON_UNIFIED");
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();

    let auto_admin = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "AutoAdmin".into(),
                autonomous: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let worker = new_bot(&rt, &c, "Worker").await;
    let mut room = rt
        .save_room(
            &c,
            BotRoom {
                name: "TightenRoom".into(),
                host_id: auto_admin.id.clone(),
                members: vec![auto_admin.id.clone(), worker.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let conv = format!("room:{}", room.id);

    // Part A: Start an in-flight non-unified autonomous job in room, then enable unified workspace.
    let runner = serve(&rt);
    let inflight = rt.send(&c, msg(&conv, "HOLD_NON_UNIFIED")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), ports.hold_entered.notified())
        .await
        .expect("non-unified room job should enter LLM call");

    room.workspace = Some("/shared/tightened".into());
    room.approval_mode = Some(BotApprovalMode::AskBeforeAction);
    let mut room = rt.save_room(&c, room, false).await.unwrap();
    ports.hold_release.notify_waiters();

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let task = snap
        .tasks
        .iter()
        .find(|t| t.task_id == inflight.task_id)
        .unwrap();
    assert_eq!(
        task.state,
        BotState::Cancelled,
        "enabling unified room workspace/approval_mode must immediately revoke in-flight non-unified room jobs"
    );

    // Part B: Trigger stagnation pause, then clear pause via save_room(idle_paused: Some(false)).
    let worker_target = format!("bot:{}", worker.id);
    let room_id_cb = room.id.clone();
    let worker_id_cb = worker.id.clone();
    ports.set_handler(move |prompt, _| {
        if prompt["mode"] == "room_stagnation_review" {
            return Ok(json!({"tool": "bot_stagnation_verdict", "arguments": {"verdict": "pause_room", "reason": "Repeated unchanged relays."}}));
        }
        let name = prompt["identity"]["name"].as_str().unwrap_or_default();
        let req = prompt["request"].as_str().unwrap_or_default();
        let has_reviews = prompt
            .get("reviews")
            .and_then(Value::as_array)
            .is_some_and(|r| !r.is_empty());
        if name == "AutoAdmin" && req == "Loop pause" {
            return Ok(json!({
                "arguments": {
                    "action": "delegate",
                    "text": "",
                    "announce": false,
                    "report_first": "off",
                    "assignments": [
                        {"target": worker_target, "objective": "No progress"}
                    ]
                }
            }));
        }
        if name == "AutoAdmin" && req == "Single DM relay after clear" && !has_reviews {
            return Ok(json!({
                "arguments": {
                    "action": "post_to_group",
                    "text": "No progress",
                    "post_to_group": {
                        "group_id": room_id_cb,
                        "intent": "request",
                        "targets": [worker_id_cb],
                        "report_back": true
                    }
                }
            }));
        }
        if name == "Worker" && req == "No progress" {
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": "unchanged output",
                    "verified": true,
                    "verification": "checked"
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

    let _loop_req = rt.send(&c, msg(&conv, "Loop pause")).await.unwrap();
    let snap_paused = wait_until(&rt, &c.owner, |s| {
        s.rooms
            .iter()
            .any(|r| r.id == room.id && r.idle_paused == Some(true))
    })
    .await;
    let paused_room = snap_paused
        .rooms
        .iter()
        .find(|r| r.id == room.id)
        .unwrap()
        .clone();
    assert_eq!(paused_room.idle_paused, Some(true));
    assert!(paused_room.idle_pause_reason.is_some());

    // Save room with idle_paused: Some(false) while keeping stale idle_pause_reason populated.
    room = paused_room;
    room.idle_paused = Some(false);
    let cleared = rt.save_room(&c, room, false).await.unwrap();
    assert_eq!(cleared.idle_paused, None);
    assert_eq!(
        cleared.idle_pause_reason, None,
        "saving idle_paused: Some(false) must clear idle_pause_reason"
    );

    // One more identical stagnant relay via DM post_to_group (bypassing enqueue_room_message)
    // MUST NOT immediately re-pause (proving save_room cleared room_stagnation streak).
    let single_req = rt
        .send(
            &c,
            msg(
                &format!("bot:{}", auto_admin.id),
                "Single DM relay after clear",
            ),
        )
        .await
        .unwrap();
    let snap_after_one = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == single_req.task_id && t.state == BotState::Completed)
    })
    .await;
    let room_after_one = snap_after_one
        .rooms
        .iter()
        .find(|r| r.id == cleared.id)
        .unwrap();
    assert_ne!(
        room_after_one.idle_paused,
        Some(true),
        "stagnation streak must be reset when pause is cleared via save_room"
    );

    runner.abort();
}
