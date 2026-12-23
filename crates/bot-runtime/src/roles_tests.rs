use super::*;

fn role_account() -> Account {
    let mut a = Account::default();
    let chief = BotDefinition {
        id: "chief".into(),
        name: "Chief".into(),
        is_main: Some(true),
        ..Default::default()
    };
    let admin = BotDefinition {
        id: "admin".into(),
        name: "Admin".into(),
        ..Default::default()
    };
    let worker = BotDefinition {
        id: "worker".into(),
        name: "Worker".into(),
        ..Default::default()
    };
    a.bots.insert(chief.id.clone(), chief);
    a.bots.insert(admin.id.clone(), admin);
    a.bots.insert(worker.id.clone(), worker);
    a.rooms.insert(
        "team".into(),
        BotRoom {
            id: "team".into(),
            name: "Core".into(),
            host_id: "admin".into(),
            members: vec!["admin".into(), "worker".into()],
            version: 1,
            ..Default::default()
        },
    );
    a
}

#[test]
fn team_action_schema_is_offered_and_narrowed_per_role_including_dm_and_regular_bots() {
    let a = role_account();

    // Main Bot in DM (with no targets/tools -> direct=true) still gets all 7 ops.
    let main_job = a.new_job(
        a.bots["chief"].clone(),
        Value::Null,
        "bot:chief".into(),
        "list bots".into(),
    );
    let main_prompt = a.prompt(&main_job, &[], "");
    let main_props = &main_prompt["tool"]["parameters"]["properties"];
    assert!(main_props["action"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("team_action")));
    assert_eq!(
        main_props["team_action"]["properties"]["op"]["enum"],
        json!([
            "create_bot",
            "update_bot",
            "create_group",
            "update_group",
            "delete_group",
            "stop_bot",
            "list_bots"
        ])
    );

    // Group Admin in BOTH DM (bot:admin) and Room (room:team) gets Group Admin ops.
    for conv in ["bot:admin", "room:team"] {
        let admin_job = a.new_job(
            a.bots["admin"].clone(),
            Value::Null,
            conv.into(),
            "update group".into(),
        );
        let prompt = a.prompt(&admin_job, &[], "");
        let props = &prompt["tool"]["parameters"]["properties"];
        assert!(
            props["action"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("team_action")),
            "expected team_action for Group Admin in {conv}"
        );
        let ta_props = props["team_action"]["properties"].as_object().unwrap();
        assert_eq!(
            ta_props["op"]["enum"],
            json!(["update_bot", "update_group", "list_bots"])
        );
        assert!(ta_props.contains_key("room_id"));
        assert!(ta_props.contains_key("members"));
        assert!(!ta_props.contains_key("bot_id"));
        assert!(!ta_props.contains_key("section_id"));
    }

    // Regular Bot in DM gets narrowed self-update + list_bots ops.
    let worker_job = a.new_job(
        a.bots["worker"].clone(),
        Value::Null,
        "bot:worker".into(),
        "update my greeting".into(),
    );
    let worker_prompt = a.prompt(&worker_job, &[], "");
    let worker_props = &worker_prompt["tool"]["parameters"]["properties"];
    assert!(worker_props["action"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("team_action")));
    let worker_ta_props = worker_props["team_action"]["properties"]
        .as_object()
        .unwrap();
    assert_eq!(
        worker_ta_props["op"]["enum"],
        json!(["update_bot", "list_bots"])
    );
    assert!(worker_ta_props.contains_key("name"));
    assert!(worker_ta_props.contains_key("greeting"));
    assert!(!worker_ta_props.contains_key("bot_id"));
    assert!(!worker_ta_props.contains_key("room_id"));
    assert!(!worker_ta_props.contains_key("members"));
}

#[test]
fn delegated_control_and_routine_turns_cannot_execute_or_receive_team_action() {
    let mut a = role_account();
    for variant in ["delegated", "control", "routine", "report"] {
        let mut j = a.new_job(
            a.bots["chief"].clone(),
            Value::Null,
            "bot:chief".into(),
            "subtask".into(),
        );
        match variant {
            "delegated" => j.depth = 1,
            "control" => j.task.control = Some(true),
            "routine" => j.task.routine_id = Some("r1".into()),
            _ => j.context.report = true,
        }
        let prompt = a.prompt(&j, &[], "");
        let props = &prompt["tool"]["parameters"]["properties"];
        assert!(
            !props["action"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("team_action")),
            "variant {variant} must not offer team_action"
        );
        assert!(props.get("team_action").is_none());

        let err = a
            .decide(
                &mut j,
                json!({
                    "arguments": {
                        "action": "team_action",
                        "text": "",
                        "team_action": {"op": "create_bot", "name": "Unauthorized"}
                    }
                }),
                &[],
            )
            .unwrap_err();
        assert!(
            err.contains("not available"),
            "variant {variant} expected phase rejection, got: {err}"
        );
    }
    assert!(!a.bots.values().any(|b| b.name == "Unauthorized"));
}

#[test]
fn malformed_team_action_bot_id_and_members_fail_closed() {
    let mut a = role_account();
    let mut chief_job = a.new_job(
        a.bots["chief"].clone(),
        Value::Null,
        "bot:chief".into(),
        "manage team".into(),
    );

    // Non-string bot_id in update_bot must fail closed without mutating Chief (self).
    for bad_bot_id in [json!(123), json!({}), json!(["worker"]), json!(true)] {
        let err = a
            .team_action(
                &mut chief_job,
                &json!({
                    "action": "team_action",
                    "text": "",
                    "team_action": {
                        "op": "update_bot",
                        "bot_id": bad_bot_id,
                        "name": "HijackedSelf"
                    }
                }),
            )
            .unwrap_err();
        assert!(
            err.contains("invalid bot_id"),
            "expected invalid bot_id, got: {err}"
        );
        assert_eq!(a.bots["chief"].name, "Chief");
    }

    // Non-array or non-string members in create_group and update_group must fail closed.
    let room_count_before = a.rooms.len();
    for bad_members in [
        json!("worker"),
        json!(123),
        json!({"id": "worker"}),
        json!(["worker", 123]),
        json!(["worker", null]),
        json!(["worker", ""]),
    ] {
        let create_err = a
            .team_action(
                &mut chief_job,
                &json!({
                    "action": "team_action",
                    "text": "",
                    "team_action": {
                        "op": "create_group",
                        "name": "BadGroup",
                        "members": bad_members
                    }
                }),
            )
            .unwrap_err();
        assert_eq!(create_err, "invalid members");
        assert_eq!(a.rooms.len(), room_count_before);

        let update_err = a
            .team_action(
                &mut chief_job,
                &json!({
                    "action": "team_action",
                    "text": "",
                    "team_action": {
                        "op": "update_group",
                        "room_id": "team",
                        "members": bad_members
                    }
                }),
            )
            .unwrap_err();
        assert_eq!(update_err, "invalid members");
        assert_eq!(a.rooms["team"].members, vec!["admin", "worker"]);
    }
}
