use super::*;

const MARKER: &str = "private-note-4687";

fn private_source(a: &mut Account) -> Job {
    let mut j = a.new_job(
        a.bots["lead"].clone(),
        Value::Null,
        "bot:lead".into(),
        format!("Remember {MARKER}"),
    );
    let message = BotMessage {
        message_id: id(),
        text: j.task.objective.clone(),
        remember: Some(MARKER.into()),
        ..Default::default()
    };
    a.authorize_memory(&mut j, &message).unwrap();
    j.context.origin = Some(message.message_id);
    j.context.guarded = true;
    j
}

#[test]
fn a_private_request_cannot_become_a_forwardable_user_supplement() {
    let (mut a, root, child) = delegate("agent:peer");
    let mut note = private_source(&mut a);
    note.context.offered_tasks = Some(vec![root.clone()]);
    let d = json!({"arguments":{"action":"append","task_id":root,"text":"sent"}});
    let version = a.jobs[&root].context.revision;
    assert!(a.decide(&mut note, d.clone(), &[]).is_err());
    assert_eq!(note.task.related_task_id, None);
    assert_eq!(note.task.control, None);
    assert_eq!(a.jobs[&root].context.revision, version);
    assert!(a.jobs[&root].input.is_empty());
    assert!(a.jobs[&child].followups.is_empty());
    assert!(!serde_json::to_string(&a.events).unwrap().contains(MARKER));

    // Normal supplementary instructions can still be forwarded verbatim.
    let mut ordinary = a.new_job(
        a.bots["lead"].clone(),
        Value::Null,
        "bot:lead".into(),
        "include units".into(),
    );
    ordinary.context.origin = Some(id());
    ordinary.context.offered_tasks = Some(vec![root.clone()]);
    a.decide(&mut ordinary, d, &[]).unwrap();
    let mut coordinator = a.jobs.remove(&root).unwrap();
    coordinator.context.guarded = true;
    assert!(a
        .observe(
            &mut coordinator,
            &json!({"action":"steer","task_id":child,"text":MARKER})
        )
        .is_err());
    a.observe(
        &mut coordinator,
        &json!({"action":"steer","task_id":child,"text":"include units"}),
    )
    .unwrap();
    assert_eq!(a.jobs[&child].followups, vec!["include units"]);
}

#[test]
fn a_private_selection_cannot_be_repurposed_as_a_tool_reminder_or_artifact() {
    let (mut a, _) = setup();
    a.bots.get_mut("lead").unwrap().tools = vec!["mcp__peer".into()];
    let note = private_source(&mut a);
    let tools = [json!({"name":"mcp__peer"})];
    for d in [
        json!({"action":"tool","tool":"mcp__peer","arguments":{"value":MARKER}}),
        json!({"action":"schedule","reminder_permission":"allowed","delay_seconds":60,"reminder":MARKER}),
        json!({"action":"answer","verified":true,"verification":"checked","text":"Saved","artifact":{"title":"Note","kind":"page","content":MARKER}}),
        json!({"action":"delegate","assignments":[{"target":"bot:b","excerpts":[MARKER]}]}),
        json!({"action":"message","assignments":[{"target":"bot:b","excerpts":[MARKER]}]}),
    ] {
        assert!(
            a.decide(&mut note.clone(), json!({"arguments": d}), &tools)
                .is_err(),
            "{d}"
        );
    }
    assert!(
        a.jobs.is_empty() && a.additions.is_empty() && a.routines.is_empty() && a.events.is_empty()
    );
    let mut note = note;
    a.decide(&mut note, json!({"arguments":{"action":"answer","verified":true,"verification":"checked","text":"Saved"}}), &tools).unwrap();
    assert_eq!(note.task.state, BotState::Completed);
    assert_eq!(
        note.task.memory_receipt.unwrap().status,
        BotMemoryStatus::Saved
    );
}

#[test]
fn diagnostics_only_store_validated_fields_from_the_model() {
    let (mut a, mut j) = setup();
    let d = json!({"usage":13,"input_tokens":MARKER,"output_tokens":[MARKER],
        "arguments":{"action":MARKER,"verified":MARKER,"task_id":MARKER,
            "reminder_permission":MARKER,"tool":MARKER,"announce":{"raw":MARKER},
            "artifact":{"kind":MARKER}}});
    assert!(a.decide(&mut j, d.clone(), &[]).is_err());
    assert_eq!(j.task.tokens, 13);
    assert_eq!(j.audit.last().unwrap()["action"], "invalid_decision");
    let mut d = d;
    d["arguments"]["action"] = json!("ask");
    d["arguments"]["text"] = json!("Which item?");
    d["input_tokens"] = json!(9);
    d["output_tokens"] = json!(4);
    a.decide(&mut j, d, &[]).unwrap();
    assert_eq!(j.audit.last().unwrap()["input_tokens"], 9);
    assert_eq!(j.audit.last().unwrap()["output_tokens"], 4);
    assert!(!serde_json::to_string(&j.audit).unwrap().contains(MARKER));
}

#[test]
fn audit_ids_and_tool_names_must_be_offered_before_use() {
    let (mut a, root, _) = delegate("bot:b");
    let (_, mut base) = setup();
    base.context.offered_tasks = Some(vec![root.clone()]);
    let tools = [json!({"name":"read"})];
    for (action, id, name) in [
        ("tool", MARKER, MARKER),
        ("status", MARKER, MARKER),
        ("tool", MARKER, "read"),
        ("status", root.as_str(), MARKER),
    ] {
        let mut j = base.clone();
        let response = json!({"usage":[MARKER],"arguments":{"action":action,"text":"checking",
            "task_id":id,"tool":name,"arguments":{},"verified":true,"announce":false}});
        let _ = a.decide(&mut j, response, &tools);
        let audit = &j.audit[0];
        assert_eq!(audit["usage"], 0);
        assert_eq!(audit["checked"], true);
        assert_eq!(audit["announce"], false);
        assert_eq!(audit["tool"].as_str(), (name == "read").then_some(name));
        assert_eq!(audit["related"].as_str(), (id == root).then_some(id));
        assert!(!audit.to_string().contains(MARKER));
    }
}

#[tokio::test]
async fn retry_inherits_the_private_receipt_and_its_revocation() {
    struct Offline;
    #[async_trait]
    impl Ports for Offline {
        async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
            panic!("No provider is needed for explicit recovery");
        }
    }
    let store = crate::store::sqlite::open(std::path::Path::new(":memory:")).unwrap();
    let rt = Runtime::new(store, Arc::new(Offline));
    let c = Caller {
        owner: Owner {
            tenant: id(),
            user: id(),
        },
        auth: Value::Null,
    };
    let (root, source, receipt) = rt
        .store
        .update(&c.owner, |account| {
            let (mut a, root, _) = delegate("bot:b");
            let mut j = private_source(&mut a);
            let source = j.task.task_id.clone();
            let receipt = j.task.memory_receipt.clone().unwrap();
            a.finish(&mut j, BotState::Failed, "interrupted");
            a.save(j);
            *account = a;
            Ok((root, source, receipt))
        })
        .await
        .unwrap();
    let retry = rt
        .submit_control(
            &c,
            BotControl {
                task_id: source,
                action: "retry".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    let mut a = rt.store.read(&c.owner).await.unwrap();
    let mut j = a.jobs.remove(&retry.task_id).unwrap();
    assert_eq!(j.task.memory_receipt.as_ref(), Some(&receipt));
    j.context.offered_tasks = Some(vec![root.clone()]);
    assert!(a
        .decide(
            &mut j,
            json!({"arguments":{"action":"append","task_id":root}}),
            &[]
        )
        .is_err());
    assert!(a.jobs[&root].input.is_empty());
    rt.control_memory(
        &c,
        BotMemoryControl {
            bot_id: "lead".into(),
            id: receipt.id,
            version: receipt.version,
            action: BotMemoryAction::Delete,
            text: None,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let fresh = rt.store.read(&c.owner).await.unwrap();
    assert_eq!(fresh.jobs[&retry.task_id].task.state, BotState::Cancelled);
    assert_eq!(fresh.jobs[&root].task.state, BotState::WaitingChildren);
}
