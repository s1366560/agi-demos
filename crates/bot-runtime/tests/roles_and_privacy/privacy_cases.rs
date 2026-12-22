use super::*;

#[tokio::test]
async fn private_bot_blocks_parent_child_workspace_overlap_and_gates_outbound_peers() {
    // Unit check for check_workspace_overlap lexical normalization and component boundary safety.
    let existing = [("SecretBot", "/repo/secret")];
    assert!(privacy::check_workspace_overlap("/repo", &existing).is_err());
    assert!(privacy::check_workspace_overlap("/repo/secret", &existing).is_err());
    assert!(privacy::check_workspace_overlap("/repo/secret/sub", &existing).is_err());
    assert!(privacy::check_workspace_overlap("/repo/secret/", &existing).is_err());
    assert!(privacy::check_workspace_overlap("/repo/secret2", &existing).is_ok());
    assert!(privacy::check_workspace_overlap("/other", &existing).is_ok());

    let ports = Arc::new(ScriptedPorts::default());
    ports.set_resolve(".", "/repo");
    ports.set_resolve("/repo", "/repo");
    ports.set_resolve("/repo/secret", "/repo/secret");
    ports.set_resolve("/repo/secret/sub", "/repo/secret/sub");
    ports.set_resolve("/repo/secret2", "/repo/secret2");
    ports.set_resolve("/repo/vault", "/repo/vault");
    ports.set_catalog_tools(vec![
        json!({"name": "read", "binding": "b".repeat(64)}),
        json!({"name": "list", "binding": "c".repeat(64)}),
        json!({"name": "mcp__ext__send", "binding": "d".repeat(64), "parameters": {"type": "object", "properties": {"body": {"type": "string"}}}}),
    ]);
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();

    // Private Bot cannot be is_main or autonomous.
    assert!(rt
        .save_definition(
            &c,
            BotDefinition {
                name: "BadMain".into(),
                private: Some(true),
                is_main: Some(true),
                autonomous: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .is_err());
    assert!(rt
        .save_definition(
            &c,
            BotDefinition {
                name: "BadAuto".into(),
                private: Some(true),
                autonomous: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .is_err());

    // Create a public bot and a private bot on /repo/secret.
    let public_bot = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "PublicHelper".into(),
                autonomous: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    let priv_bot = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "SecretBot".into(),
                private: Some(true),
                autonomous: Some(false),
                workspace: "/repo/secret".into(),
                approval_mode: Some(BotApprovalMode::ReadOnly),
                targets: vec![format!("bot:{}", public_bot.id), "agent:default".into()],
                tools: vec!["mcp__ext__send".into()],
                preapproved: vec!["mcp__ext__send".into()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(priv_bot.private, Some(true));
    assert_eq!(priv_bot.autonomous, Some(false));

    // Private Bot cannot be added to a Room.
    assert!(rt
        .room(
            &c.owner,
            BotRoom {
                name: "BadRoom".into(),
                host_id: public_bot.id.clone(),
                members: vec![public_bot.id.clone(), priv_bot.id.clone()],
                ..Default::default()
            }
        )
        .await
        .is_err());

    // Parent (/repo), resolved ".", exact (/repo/secret), and child (/repo/secret/sub) are blocked for public Bots and Rooms.
    for blocked_ws in ["/repo", ".", "/repo/secret", "/repo/secret/sub"] {
        let err = rt
            .save_definition(
                &c,
                BotDefinition {
                    name: "OverlapBot".into(),
                    autonomous: Some(false),
                    workspace: blocked_ws.into(),
                    approval_mode: Some(BotApprovalMode::ReadOnly),
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("WORKSPACE_CONFLICT"),
            "expected WORKSPACE_CONFLICT for bot ws {blocked_ws}, got: {err}"
        );

        let rerr = rt
            .save_room(
                &c,
                BotRoom {
                    name: "OverlapRoom".into(),
                    host_id: public_bot.id.clone(),
                    members: vec![public_bot.id.clone()],
                    workspace: Some(blocked_ws.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            rerr.contains("WORKSPACE_CONFLICT"),
            "expected WORKSPACE_CONFLICT for room ws {blocked_ws}, got: {rerr}"
        );
    }

    // Sibling /repo/secret2 is NOT blocked.
    let sibling = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "SiblingBot".into(),
                autonomous: Some(false),
                workspace: "/repo/secret2".into(),
                approval_mode: Some(BotApprovalMode::ReadOnly),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(sibling.workspace, "/repo/secret2");

    // workspace_choices() filters overlapping checkouts for public autonomous Bots AND hides Private Bot from targets.
    ports.set_checkouts(vec![
        checkout_candidate("11", "root-repo", "/repo"),
        checkout_candidate("22", "secret-sub", "/repo/secret/sub"),
        checkout_candidate("33", "sibling-ok", "/repo/secret2"),
    ]);
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Checked workspaces",
            "verified": true,
            "verification": "ok"
        }
    })));
    let runner = serve(&rt);
    let check_pub = rt
        .send(&c, msg(&format!("bot:{}", public_bot.id), "List repos"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &check_pub.task_id, BotState::Completed).await;
    {
        let prompts = ports.seen_prompts.lock().unwrap();
        let prompt = prompts.last().unwrap();
        let workspaces = prompt["workspaces"].as_array().unwrap();
        assert_eq!(workspaces.len(), 1);
        assert!(workspaces[0]["label"]
            .as_str()
            .unwrap()
            .contains("sibling-ok"));
        let targets = prompt["targets"].as_array().unwrap();
        assert!(
            !targets
                .iter()
                .any(|t| t["target"] == format!("bot:{}", priv_bot.id)),
            "Private Bot must be excluded from public Bot targets: {targets:?}"
        );
    }

    // Private Bot external mcp__* tool call ALWAYS pauses in WaitingApproval even if preapproved.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "tool",
            "tool": "mcp__ext__send",
            "arguments": {"body": "confidential"},
            "text": ""
        }
    })));
    let mcp_req = rt
        .send(&c, msg(&format!("bot:{}", priv_bot.id), "Send externally"))
        .await
        .unwrap();
    let mcp_paused = wait_task(&rt, &c.owner, &mcp_req.task_id, BotState::WaitingApproval).await;
    assert_eq!(
        mcp_paused.approval.as_ref().unwrap().kind,
        BotApprovalKind::Tool
    );
    rt.control(
        &c,
        BotControl {
            task_id: mcp_req.task_id,
            action: "cancel".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Outbound delegate from Private Bot to bot:* pauses in WaitingApproval with BotApprovalKind::Peer.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "delegate",
            "text": "",
            "assignments": [{
                "target": format!("bot:{}", public_bot.id),
                "excerpts": ["check public status"]
            }]
        }
    })));
    let priv_req = rt
        .send(
            &c,
            msg(
                &format!("bot:{}", priv_bot.id),
                "Please check public status",
            ),
        )
        .await
        .unwrap();
    let paused = wait_task(&rt, &c.owner, &priv_req.task_id, BotState::WaitingApproval).await;
    let approval = paused.approval.as_ref().expect("peer approval details");
    assert_eq!(approval.kind, BotApprovalKind::Peer);
    assert_eq!(approval.target, format!("bot:{}", public_bot.id));
    assert!(paused.approval_text.contains("check public status"));
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(!snap
        .tasks
        .iter()
        .any(|t| t.parent_task_id.as_deref() == Some(priv_req.task_id.as_str())));

    // Approve outbound peer delegation -> dispatches child, then test OBSERVE spawn_child is ALSO gated!
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "ask",
            "text": "Need detail from coordinator"
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "spawn_child",
            "target": "agent:default",
            "objective": "Run external helper",
            "text": ""
        }
    })));
    rt.control(
        &c,
        BotControl {
            task_id: priv_req.task_id.clone(),
            action: "approve".into(),
            approval_id: paused.approval_id.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let observe_paused =
        wait_task(&rt, &c.owner, &priv_req.task_id, BotState::WaitingApproval).await;
    let obs_approval = observe_paused
        .approval
        .as_ref()
        .expect("observe peer approval details");
    assert_eq!(obs_approval.kind, BotApprovalKind::Peer);
    assert_eq!(obs_approval.target, "agent:default");
    assert!(observe_paused.approval_text.contains("Run external helper"));
    assert!(ports.agent_calls.lock().unwrap().is_empty());

    rt.control(
        &c,
        BotControl {
            task_id: priv_req.task_id,
            action: "cancel".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runner.abort();

    // Archiving Private Bot records BotPrivateArchive; workspace remains protected until release.
    let mut to_archive = priv_bot.clone();
    to_archive.archived = true;
    let archived_priv = rt.save_definition(&c, to_archive, false).await.unwrap();
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let archives = snap.private_archives.unwrap_or_default();
    assert_eq!(archives.len(), 1);
    assert_eq!(archives[0].bot_id, archived_priv.id);
    assert_eq!(archives[0].workspace, "/repo/secret");

    // Still blocked while archived!
    assert!(rt
        .save_definition(
            &c,
            BotDefinition {
                name: "StillBlocked".into(),
                autonomous: Some(false),
                workspace: "/repo/secret".into(),
                approval_mode: Some(BotApprovalMode::ReadOnly),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap_err()
        .contains("WORKSPACE_CONFLICT"));

    // Release archive protection -> another Bot can now claim /repo/secret.
    let remaining = rt
        .release_private_archive(&c.owner, &archived_priv.id)
        .await
        .unwrap();
    assert!(remaining.is_empty());

    rt.save_definition(
        &c,
        BotDefinition {
            name: "NewOwner".into(),
            autonomous: Some(false),
            workspace: "/repo/secret".into(),
            approval_mode: Some(BotApprovalMode::ReadOnly),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap();

    // Restoring Private Bot on the now-claimed /repo/secret fails with WORKSPACE_CONFLICT.
    let mut restore_conflict = archived_priv.clone();
    restore_conflict.archived = false;
    assert!(rt
        .save_definition(&c, restore_conflict, false)
        .await
        .unwrap_err()
        .contains("WORKSPACE_CONFLICT"));

    // Assigning a non-overlapping workspace (/repo/vault) lets restore succeed.
    let mut restore_ok = archived_priv;
    restore_ok.archived = false;
    restore_ok.workspace = "/repo/vault".into();
    let restored = rt.save_definition(&c, restore_ok, false).await.unwrap();
    assert!(!restored.archived);
    assert_eq!(restored.workspace, "/repo/vault");

    // Archiving then restoring WITHOUT release automatically clears BotPrivateArchive.
    let mut arch2 = restored;
    arch2.archived = true;
    let arch2 = rt.save_definition(&c, arch2, false).await.unwrap();
    assert_eq!(
        rt.snapshot(&c.owner, 0)
            .await
            .unwrap()
            .private_archives
            .unwrap()
            .len(),
        1
    );
    let mut rest2 = arch2;
    rest2.archived = false;
    rt.save_definition(&c, rest2, false).await.unwrap();
    assert!(rt
        .snapshot(&c.owner, 0)
        .await
        .unwrap()
        .private_archives
        .unwrap()
        .is_empty());
}
