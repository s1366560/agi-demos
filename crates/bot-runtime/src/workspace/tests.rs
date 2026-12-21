use super::*;

fn offer() -> Candidate {
    Candidate {
        managed: None,
        id: "ab".repeat(32),
        name: "Demo".into(),
        current: false,
        binding: SessionWorkspaceBindingDto {
            workspace_id: "project".into(),
            revision: 1,
            folders: vec![SessionWorkspaceFolderDto {
                source_root: "/private/secret/demo".into(),
                path: "/private/secret/feature".into(),
                branch: Some("branch-a".into()),
                head: Some("123456789".into()),
            }],
        },
    }
}

fn fixture() -> (Account, Job) {
    let mut a = Account::default();
    let config = BotDefinition {
        id: "host".into(),
        autonomous: Some(true),
        targets: vec!["agent:default".into(), "acp:peer".into()],
        tools: vec!["list".into()],
        max_depth: 3,
        context_tokens: 16000,
        ..Default::default()
    };
    a.bots.insert(config.id.clone(), config.clone());
    let mut j = Job::new(
        config,
        Value::Null,
        "bot:host".into(),
        "test branch-a".into(),
    );
    j.workspace_offers = vec![offer()];
    (a, j)
}

#[test]
fn no_collaborators_offers_workspace_choice_without_delegation() {
    let (a, mut j) = fixture();
    j.config.targets.clear();
    for tools in [vec![], vec![json!({"name":"list"})]] {
        if !tools.is_empty() {
            j.select_offered_workspace(&offer().choice().id, false)
                .unwrap();
        }
        let ctx = a
            .prepare_context(&j, &tools, String::new(), vec![])
            .unwrap();
        let props = &ctx.payload["tool"]["parameters"]["properties"];
        let actions = props["action"]["enum"].as_array().unwrap();
        assert_eq!(
            actions.iter().any(|s| s == "select_workspace"),
            tools.is_empty()
        );
        assert_eq!(actions.iter().any(|s| s == "tool"), !tools.is_empty());
        assert!(!actions.iter().any(|s| s == "delegate" || s == "message"));
        assert!(props.get("assignments").is_none());
    }
}

#[test]
fn workspace_model_selects_only_offered_handles_and_never_gets_private_paths() {
    let (mut a, mut j) = fixture();
    let ctx = a.prepare_context(&j, &[], String::new(), vec![]).unwrap();
    let prompt: Value = serde_json::from_str(ctx.payload["prompt"].as_str().unwrap()).unwrap();
    assert!(!prompt.to_string().contains("/private/secret"));
    assert!(prompt["workspaces"][0]["label"]
        .as_str()
        .unwrap()
        .contains("branch-a"));
    let key = prompt["workspaces"][0]["id"].clone();
    a.decide(
        &mut j,
        json!({"arguments":{"action":"select_workspace","text":"","workspace_id":key}}),
        &[],
    )
    .unwrap();
    assert_eq!(j.task.workspace.as_deref(), Some("/private/secret/feature"));
    assert_eq!(j.config.workspace, "/private/secret/feature");
    assert!(j.workspace_matches(&a.bots["host"]));
    assert!(j.workspace_offers.is_empty());
    let saved: Job = serde_json::from_value(json!(j)).unwrap();
    assert_eq!(saved.workspace_scope.unwrap().binding, offer().binding);
    for target in ["agent:default", "acp:peer"] {
        let child = a.prepare_child(&j, target, "review".into()).unwrap();
        assert_eq!(child.workspace_scope.unwrap().binding, offer().binding);
        assert_eq!(child.task.workspace, j.task.workspace);
    }
}

#[test]
fn file_review_guidance_only_consumes_context_when_file_changes_are_possible() {
    let (a, mut j) = fixture();
    j.select_offered_workspace(&offer().choice().id, false)
        .unwrap();
    for (name, expected) in [
        ("list", false),
        ("write", true),
        ("edit", true),
        ("patch", true),
    ] {
        let ctx = a
            .prepare_context(&j, &[json!({"name":name})], String::new(), vec![])
            .unwrap();
        assert_eq!(
            ctx.payload["system"]
                .as_str()
                .unwrap()
                .contains("Never delegate a completed write for verification"),
            expected
        );
    }
}

#[test]
fn an_answer_cannot_certify_a_workspace_selection_that_never_ran() {
    let (mut a, mut j) = fixture();
    let proposed = offer().choice().id;
    a.decide(
        &mut j,
        json!({"arguments":{"action":"answer","text":"done",
        "workspace_id":proposed,"verified":true,"verification":"done"}}),
        &[],
    )
    .unwrap();
    assert_eq!(j.task.state, BotState::WaitingInput);
    assert!(j.workspace_scope.is_none());
    assert_eq!(j.task.workspace_choices.as_ref().unwrap()[0].id, proposed);
}

#[test]
fn workspace_unresolved_or_forged_handle_parks_without_an_effect() {
    let (mut a, mut j) = fixture();
    a.decide(&mut j,json!({"arguments":{"action":"select_workspace","text":"which checkout?", "workspace_id":"/private/other"}}),&[]).unwrap();
    assert_eq!(j.task.state, BotState::WaitingInput);
    assert!(j.workspace_scope.is_none());
    let id = j.task.workspace_choices.as_ref().unwrap()[0].id.clone();
    assert!(j.select_offered_workspace("forged", true).is_err());
    j.select_offered_workspace(&id, true).unwrap();
    assert_eq!(j.task.state, BotState::Planning);
    assert!(j.select_offered_workspace(&id, true).is_err());
}

#[test]
fn workspace_child_can_select_another_project_without_retargeting_the_parent() {
    let (mut a, mut j) = fixture();
    let mut peer = j.config.clone();
    peer.id = "peer".into();
    a.bots.insert(peer.id.clone(), peer);
    j.config.targets.push("bot:peer".into());
    j.select_offered_workspace(&offer().choice().id, false)
        .unwrap();
    let inherited = a
        .prepare_child(&j, "bot:peer", "same project".into())
        .unwrap();
    assert_eq!(inherited.task.workspace, j.task.workspace);
    a.decide(&mut j,json!({"arguments":{"action":"delegate","assignments":[{"target":"bot:peer","objective":"another project","choose_workspace":true}]}}),&[]).unwrap();
    let child = a.jobs.values_mut().next().unwrap();
    assert!(child.choosing_workspace());
    let mut another = offer();
    another.id = "ff".repeat(32);
    another.binding.workspace_id = "other".into();
    another.binding.folders[0].path = "/private/secret/other".into();
    let key = another.choice().id;
    child.workspace_offers.push(another);
    child.select_offered_workspace(&key, false).unwrap();
    assert_eq!(child.config.workspace, "/private/secret/other");
    let delegated = child.clone();
    let retry = a
        .replacement_child(&j, &delegated, "bot:peer", "check again".into())
        .unwrap();
    assert_eq!(retry.task.workspace, delegated.task.workspace);
    assert_eq!(j.config.workspace, "/private/secret/feature");
}

#[test]
fn workspace_checkout_identity_not_global_revision_controls_resumption() {
    let before = offer();
    let mut after = before.clone();
    after.binding.revision += 1;
    after.binding.folders[0].head = Some("123abc".into());
    assert!(before.same_checkout(&json!(after)).is_some());
    let mut detached = after.clone();
    detached.binding.folders[0].branch = None;
    let initial = detached.clone();
    detached.binding.folders[0].head = Some("0987654".into());
    assert!(initial.same_checkout(&json!(detached)).is_none());
    for replacement in [
        json!({"id":"changed","binding":before.binding}),
        {
            let mut x = after.clone();
            x.binding.folders[0].path = "/elsewhere".into();
            json!(x)
        },
        {
            let mut x = after.clone();
            x.binding.folders[0].branch = Some("other".into());
            json!(x)
        },
        {
            let mut x = after.clone();
            x.binding.workspace_id = "other".into();
            json!(x)
        },
    ] {
        assert!(before.same_checkout(&replacement).is_none())
    }
}

struct Catalog(std::sync::Mutex<Value>);
#[async_trait]
impl Ports for Catalog {
    async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
        match topic {
            "workspace.snapshot" => Err("No desktop registry".into()),
            "tools.catalog" => {
                assert_eq!(input["workspace"], ".");
                Ok(self.0.lock().unwrap().clone())
            }
            _ => panic!("unexpected dispatch {topic}"),
        }
    }
}
fn caller() -> Caller {
    Caller {
        owner: Owner {
            tenant: id(),
            user: id(),
        },
        auth: Value::Null,
    }
}

#[tokio::test]
async fn managed_workspace_is_rechecked_for_private_agent_without_switching_to_a_default() {
    let c = caller();
    let dir = tempfile::tempdir().unwrap();
    let ports = Arc::new(Catalog(std::sync::Mutex::new(
        json!({"root":"/assigned/project","system_folders":false,
        "tools":[{"name":"list","binding":"a0".repeat(32)}]}),
    )));
    let rt = Runtime::new(
        store::sqlite::open(&dir.path().join("test")).unwrap(),
        ports.clone(),
    );
    let (a, mut j) = fixture();
    j.workspace_offers = rt.workspace_choices(&c, &a, &j).await;
    assert_eq!(j.workspace_offers.len(), 1);
    let key = j.workspace_offers[0].choice().id;
    j.select_offered_workspace(&key, false).unwrap();
    assert_eq!(j.config.workspace, ".");
    let child = a.prepare_child(&j, "agent:default", "work".into()).unwrap();
    assert_eq!(
        rt.check_workspace(&c, &child).await.unwrap(),
        Some(json!({"managed_root":"/assigned/project"}))
    );
    ports.0.lock().unwrap()["tools"][0]["binding"] = json!("f1".repeat(32));
    assert_eq!(rt.check_workspace(&c, &child).await.unwrap_err(), CHANGED);
    ports.0.lock().unwrap()["root"] = json!("/different/project");
    assert_eq!(rt.check_workspace(&c, &child).await.unwrap_err(), CHANGED);
    let (_, new) = fixture();
    ports.0.lock().unwrap()["system_folders"] = json!(true);
    assert!(rt.workspace_choices(&c, &a, &new).await.is_empty());
}

#[tokio::test]
async fn workspace_resolution_is_revision_fenced_persisted_and_idempotent() {
    let c = caller();
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        Runtime::new(
            store::sqlite::open(&dir.path().join("test")).unwrap(),
            Arc::new(Catalog(std::sync::Mutex::new(Value::Null))),
        )
    };
    let task = open()
        .store
        .update(&c.owner, |state| {
            let (mut a, mut j) = fixture();
            a.select_workspace(&mut j, &json!({"workspace_id":"ask"}))?;
            let id = j.task.task_id.clone();
            a.save(j);
            *state = a;
            Ok(state.jobs[&id].task.clone())
        })
        .await
        .unwrap();
    let cmd = BotControl {
        action: "select_workspace".into(),
        task_id: task.task_id.clone(),
        text: Some(offer().choice().id),
        expected_revision: task.revision,
        operation_id: Some(id()),
        ..Default::default()
    };
    let rt = open();
    for wrong in [
        BotControl {
            expected_revision: Some(0),
            ..cmd.clone()
        },
        BotControl {
            operation_id: None,
            ..cmd.clone()
        },
        BotControl {
            text: Some("/forged/path".into()),
            ..cmd.clone()
        },
    ] {
        assert!(rt.control(&c, wrong).await.is_err());
    }
    let receipt = rt.submit_control(&c, cmd.clone()).await.unwrap();
    assert_eq!(
        receipt,
        open().submit_control(&c, cmd.clone()).await.unwrap()
    );
    let a = rt.store.read(&c.owner).await.unwrap();
    let bound = &a.jobs[&task.task_id];
    assert_eq!(
        bound.task.workspace.as_deref(),
        Some("/private/secret/feature")
    );
    assert!(bound.task.workspace_choices.is_none());
    assert!(bound.workspace_offers.is_empty());
    assert!(rt
        .control(
            &c,
            BotControl {
                operation_id: Some(id()),
                ..cmd
            }
        )
        .await
        .is_err());
}

#[test]
fn workspace_duplicate_labels_are_distinguishable_to_the_user_and_paths_stay_out_of_the_prompt() {
    let (mut account, mut job) = fixture();
    let mut second = offer();
    second.id = "f0".repeat(32);
    second.binding.folders[0].path = "/private/other/feature".into();
    second.binding.folders[0].source_root = "/private/other/demo".into();
    job.workspace_offers.push(second);
    let ctx = account
        .prepare_context(&job, &[], String::new(), vec![])
        .unwrap();
    assert!(!ctx.payload["prompt"]
        .as_str()
        .unwrap()
        .contains("/private/"));
    account
        .select_workspace(&mut job, &json!({"workspace_id":"ask"}))
        .unwrap();
    let choices = job.task.workspace_choices.as_ref().unwrap();
    assert_ne!(choices[0].label, choices[1].label);
}

#[test]
fn workspace_preflight_failure_keeps_the_original_scope_and_no_effect_receipt() {
    let (mut a, mut j) = fixture();
    j.select_offered_workspace(&offer().choice().id, false)
        .unwrap();
    j.config.concurrency = 1;
    a.bots.get_mut("host").unwrap().concurrency = 1;
    a.save(j);
    let claim = a.claim().unwrap().unwrap();
    a.complete(&claim, &Err(CHANGED.into())).unwrap();
    let failed = &a.jobs[&claim.task.task_id].task;
    assert_eq!(failed.state, BotState::Failed);
    assert_eq!(failed.workspace, claim.task.workspace);
    let failure = failed.failure.as_ref().unwrap();
    assert_eq!(failure.code, CHANGED);
    assert_eq!(failure.effect, EffectStatus::None);
}

#[tokio::test]
async fn workspace_file_grant_for_acp_cannot_move_to_a_different_project() {
    let dir = tempfile::tempdir().unwrap();
    let ports = Arc::new(Catalog(std::sync::Mutex::new(
        json!({"root":"/private/secret/feature",
        "tools":[{"name":"read","binding":"pinned-read"}]}),
    )));
    let rt = Runtime::new(
        store::sqlite::open(&dir.path().join("test")).unwrap(),
        ports.clone(),
    );
    let (mut a, mut j) = fixture();
    let grant = BotEndpoint {
        target: "acp:peer".into(),
        workspace: "read".into(),
        ..Default::default()
    };
    let live = a.bots.get_mut("host").unwrap();
    live.workspace = ".".into();
    live.tools.push("read".into());
    live.acp_grants = Some(vec![grant.clone()]);
    j.config.acp_grants = live.acp_grants.clone();
    j.config.tools = vec!["read".into(), "mcp__peer__other".into()];
    j.approval_bindings = Some(BTreeMap::from([("read".into(), "pinned-read".into())]));
    j.workspace_pinned = true;
    j.select_offered_workspace(&offer().choice().id, false)
        .unwrap();
    let delegated = a.prepare_child(&j, "acp:peer", "read".into()).unwrap();
    assert_eq!(delegated.config.tools, ["read"]);
    let c = caller();
    assert!(rt
        .check_acp_workspace(&c, &a, &delegated, &grant)
        .await
        .is_ok());
    ports.0.lock().unwrap()["root"] = json!("/private/separate");
    assert_eq!(
        rt.check_acp_workspace(&c, &a, &delegated, &grant)
            .await
            .unwrap_err(),
        CHANGED
    );
}
