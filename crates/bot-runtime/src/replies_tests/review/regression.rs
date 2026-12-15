use super::*;

#[tokio::test]
async fn required_review_failure_still_blocks_retry_after_reload() {
    struct Offline;
    #[async_trait]
    impl Ports for Offline {
        async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
            panic!("Unexpected provider request during deterministic recovery");
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("review.db");
    let open = || {
        Runtime::new(
            crate::store::sqlite::open(&file).unwrap(),
            Arc::new(Offline),
        )
    };
    let c = Caller {
        owner: Owner {
            tenant: id(),
            user: id(),
        },
        auth: Value::Null,
    };
    let rt = open();
    let (root, revision) = rt
        .store
        .update(&c.owner, |account| {
            let (mut a, root, bot, peer) = team(true);
            end(&mut a, &bot, BotState::Completed, "partial");
            end(&mut a, &peer, BotState::Failed, "unavailable");
            assert_eq!(a.jobs[&root].phase, Phase::Review);
            accept(&mut a, &root);
            let original = &a.jobs[&root];
            assert_eq!(original.task.state, BotState::Failed);
            assert_eq!(
                original.task.failure.as_ref().unwrap().code,
                "REQUIRED_REVIEW_MISSING"
            );
            let revision = original.task.revision;
            assert_eq!(original.task.required_reviews, Some(2));
            assert_eq!(original.task.satisfied_reviews, Some(1));
            *account = a;
            Ok((root, revision))
        })
        .await
        .unwrap();
    drop(rt);

    let rt = open();
    let op = "manual-retry";
    rt.control(
        &c,
        BotControl {
            action: "retry".into(),
            operation_id: Some(op.into()),
            task_id: root.clone(),
            expected_revision: revision,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let successor = rt.operation(&c.owner, op).await.unwrap().task_id.unwrap();
    assert_ne!(successor, root);
    drop(rt);

    let rt = open();
    rt.store
        .update(&c.owner, |a| {
            let next = &a.jobs[&successor];
            assert_eq!(next.task.retry_of.as_ref(), Some(&root));
            let children = a
                .jobs
                .values()
                .filter(|j| j.task.parent_task_id.as_ref() == Some(&successor))
                .count();
            assert_eq!(children, 0);
            assert_eq!(next.task.state, BotState::WaitingInput);
            assert_eq!(next.task.required_reviews, Some(2));
            assert_eq!(next.task.satisfied_reviews, Some(0));
            assert_eq!(next.task.pending_reviews.as_ref().unwrap().len(), 1);
            assert_eq!(next.reviews.values().filter(|r| r.required).count(), 2);
            assert!(next
                .reviews
                .keys()
                .all(|key| !a.jobs[&root].reviews.contains_key(key)));
            accept(a, &successor);
            Ok(())
        })
        .await
        .unwrap();
    drop(rt);

    let rt = open();
    let a = rt.store.read(&c.owner).await.unwrap();
    let receipt = rt.operation(&c.owner, op).await.unwrap();
    assert_eq!(receipt.task_id.as_ref(), Some(&successor));
    let next = &a.jobs[&successor];
    assert_eq!(
        receipt.status,
        agistack_contracts::recovery::OperationStatus::AwaitingUser
    );
    assert_ne!(
        next.task.state,
        BotState::Completed,
        "A retry without the missing mandatory review must not complete"
    );
    let pending = &next.task.pending_reviews.as_ref().unwrap()[0];
    assert_eq!(pending.target, "acp:peer");
    let cmd = BotControl {
        operation_id: Some("restore-review".into()),
        task_id: successor.clone(),
        action: "retry_review".into(),
        review_id: Some(pending.review_id.clone()),
        expected_revision: next.task.revision,
        ..Default::default()
    };
    let mut stale = cmd.clone();
    stale.expected_revision = Some(0);
    assert!(rt.control(&c, stale).await.is_err());
    let (r1, r2) = tokio::join!(rt.control(&c, cmd.clone()), rt.control(&c, cmd.clone()));
    r1.unwrap();
    r2.unwrap();
    drop(rt);
    let rt = open();
    rt.control(&c, cmd).await.unwrap();
    rt.store.update(&c.owner,|a|{
        let children:Vec<_>=a.jobs.values().filter(|j|j.task.parent_task_id.as_ref()==Some(&successor)).collect();
        assert_eq!(children.len(),1);
        let child=children[0];
        assert_eq!(child.task.target,"acp:peer");
        assert_eq!(child.task.objective,"verify");
        let child=child.task.task_id.clone();
        end(a,&child,BotState::Completed,"independent result");
        let mut owner=a.jobs.remove(&successor).unwrap();
        assert_eq!(owner.phase, Phase::Review);
        let prior=a.review_context(&owner).into_iter().find(|r|r["historical"]==true).unwrap();
        assert_eq!(prior["evidence"],"partial");
        assert_eq!(prior["needs_recheck"],true);
        let d=json!({"arguments":{"action":"answer","verified":true,"text":"both checked",
          "verification":"compared both","review_applicability":[{"task_id":prior["task_id"],"applies":true}]}});
        a.decide(&mut owner,d,&[])?;
        a.save(owner);
        Ok(())
    }).await.unwrap();
    drop(rt);
    let a = open().store.read(&c.owner).await.unwrap();
    let task = &a.jobs[&successor].task;
    assert_eq!(task.state, BotState::Completed);
    assert_eq!(task.required_reviews, Some(2));
    assert_eq!(task.satisfied_reviews, Some(2));
    assert!(task.pending_reviews.is_none());
}

#[tokio::test]
async fn status_contract_after_real_history_selection() {
    use agistack_runtime::validate_json_schema;
    struct Offline;
    #[async_trait]
    impl Ports for Offline {
        async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
            panic!("No external requests in this test");
        }
    }
    let rt = Runtime::new(
        crate::store::sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        Arc::new(Offline),
    );
    let c = Caller {
        owner: Owner {
            tenant: id(),
            user: id(),
        },
        auth: Value::Null,
    };
    rt.store
        .update(&c.owner, |account| {
            *account = setup().0;
            Ok(())
        })
        .await
        .unwrap();
    let send = |text: &str| {
        rt.send(
            &c,
            BotMessage {
                message_id: id(),
                conversation_id: "bot:lead".into(),
                text: text.into(),
                ..Default::default()
            },
        )
    };
    let target = send("Verify the estimate").await.unwrap().task_id;
    let check = send("What is the progress?").await.unwrap().task_id;
    let status = json!({"arguments":{"action":"status","text":"Checking","task_id":target}});
    let missing = json!({"arguments":{"action":"status","text":"Checking"}});
    let prepare = |a: &Account, j: &mut Job, h: Vec<Value>| {
        let p = a.prepare_context(j, &[], String::new(), h).unwrap();
        let prompt: Value = serde_json::from_str(p.payload["prompt"].as_str().unwrap()).unwrap();
        let offered: Vec<String> = prompt["active_tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|task| task["task_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(offered, vec![target.clone()]);
        j.context.offered_tasks = Some(offered);
        j.context.guarded = p.guarded;
        p.payload
    };
    let mut a = rt.store.read(&c.owner).await.unwrap();
    let mut j = a.jobs.remove(&check).unwrap();
    let h = rt.history_context(&c.owner, &a, &j).await.unwrap();
    let p = prepare(&a, &mut j, h);
    let schema = &p["tool"]["parameters"];
    let mut bad = j.clone();
    if validate_json_schema(schema, &missing["arguments"], "$").is_ok() {
        a.decide(&mut bad, missing, &[]).unwrap();
        assert_eq!(bad.task.state, BotState::WaitingInput);
        assert_eq!(bad.task.pending_control.as_deref(), Some("status"));
        assert_eq!(
            bad.task.related_candidates.as_ref().unwrap(),
            std::slice::from_ref(&target)
        );
        assert_eq!(a.jobs[&target].task.state, BotState::Accepted);
    }

    let mut good = j.clone();
    validate_json_schema(schema, &status["arguments"], "$").unwrap();
    a.decide(&mut good, status.clone(), &[]).unwrap();
    assert_eq!(good.task.related_task_id.as_ref(), Some(&target));
    assert_eq!(good.task.state, BotState::Completed);
    let mut read = json!({"arguments":{"action":"read_history","text":"","task_id":target}});
    validate_json_schema(schema, &read["arguments"], "$").unwrap();
    crate::history::offered(&p).validate(&mut read).unwrap();
    a.decide(&mut j, read, &[]).unwrap();
    assert_eq!(j.steps, 1);
    assert_eq!(j.phase, Phase::Review);
    let h = rt.history_context(&c.owner, &a, &j).await.unwrap();
    assert!(h
        .iter()
        .any(|v| v["source"] == "selected_history" && v["task_id"] == target));
    let next = prepare(&a, &mut j, h);
    validate_json_schema(&next["tool"]["parameters"], &status["arguments"], "$").unwrap();
    a.decide(&mut j, status, &[]).unwrap();
    assert_eq!(j.steps, 2);
    assert_eq!(j.task.state, BotState::Completed);
    assert_eq!(j.task.related_task_id, Some(target));
}
