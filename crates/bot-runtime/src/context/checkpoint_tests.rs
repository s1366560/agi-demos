use super::*;

fn team() -> (Account, Job) {
    let cfg = BotDefinition {
        id: "lead".into(),
        name: "A".into(),
        timeout_seconds: 600,
        token_budget: 40000,
        max_depth: 3,
        concurrency: 1,
        targets: vec!["bot:b".into()],
        ..Default::default()
    };
    let mut a = Account::default();
    a.bots.insert("lead".into(), cfg.clone());
    a.bots.insert(
        "b".into(),
        BotDefinition {
            id: "b".into(),
            ..cfg.clone()
        },
    );
    let mut j = Job::new(
        cfg,
        Value::Null,
        "bot:lead".into(),
        "original user request".into(),
    );
    j.set(BotState::Planning, Phase::Decide);
    (a, j)
}

fn rendered(p: &Prepared) -> Value {
    serde_json::from_str(p.payload["prompt"].as_str().unwrap()).unwrap()
}

#[test]
fn required_review_pages_keep_supplements_and_only_allow_offered_cursor() {
    let (mut a, mut j) = team();
    let root = j.task.task_id.clone();
    a.decide(
        &mut j,
        json!({"arguments":{"action":"delegate","text":"checking",
        "assignments":[{"target":"bot:b","objective":"verify","required":true}]}}),
        &[],
    )
    .unwrap();
    let key = a.jobs.keys().next().unwrap().clone();
    a.save(j);
    let mut child = a.jobs.remove(&key).unwrap();
    let body = (0..3000)
        .map(|i| format!("第{i}项复核\n"))
        .collect::<String>();
    a.finish(&mut child, BotState::Completed, &body);
    a.save(child);
    let mut j = a.jobs.remove(&root).unwrap();
    let extra = "Additional instructions: precision 0.01";
    j.record(Kind::User, None, extra.into());
    let first = a.prepare_context(&j, &[], String::new(), vec![]).unwrap();
    let current = rendered(&first);
    let r = &current["reviews"][0];
    assert_eq!(r["task_id"], key);
    assert_eq!(r["required"], true);
    assert_eq!(r["needs_recheck"], true);
    assert_eq!(r["truncated"], true);
    assert!(!first.diagnostic.to_string().contains("复核"));
    let next = r["next_offset"].as_u64().unwrap();
    assert_eq!(
        next as usize,
        r["evidence"].as_str().unwrap().chars().count()
    );
    assert!(next > 0);
    j.context.presentation = first.presentation;
    for (key, offset) in [
        (json!("not-offered"), next),
        (r["evidence_id"].clone(), next + 1),
    ] {
        assert!(j
            .select_evidence(&json!({"evidence_id":key,"evidence_offset":offset}))
            .is_err());
    }
    j.select_evidence(&json!({"evidence_id":r["evidence_id"],"evidence_offset":next}))
        .unwrap();
    let mut j: Job = serde_json::from_slice(&serde_json::to_vec(&j).unwrap()).unwrap();
    let mut reconstructed = r["evidence"].as_str().unwrap().to_owned();
    for _ in 0..20 {
        let prepared = a.prepare_context(&j, &[], String::new(), vec![]).unwrap();
        let follow = rendered(&prepared);
        assert_eq!(follow["requirements"][0]["text"], extra);
        assert_eq!(follow["request"], "original user request");
        let proof = &follow["reviews"][0];
        assert_eq!(proof["offset"], reconstructed.chars().count());
        assert_eq!(proof["needs_recheck"], true);
        let page = proof["evidence"].as_str().unwrap();
        assert!(!page.is_empty());
        reconstructed.push_str(page);
        j.context.presentation = prepared.presentation;
        j.confirm_lines();
        let Some(offset) = proof["next_offset"].as_u64() else {
            break;
        };
        a.decide(
            &mut j,
            json!({"arguments":{"action":"read_evidence",
            "evidence_id":r["evidence_id"], "evidence_offset":offset}}),
            &[],
        )
        .unwrap();
    }
    assert_eq!(reconstructed, body);
    assert_eq!(a.jobs[&key].task.result, body);
}

#[test]
fn resumed_mid_line_cannot_claim_a_matching_prefix_as_a_full_line() {
    let (_, mut j) = team();
    j.context.selected = Some(("call".into(), 5));
    let mut ctx = json!({"updates":[{"source":"tool","reference":"call",
        "text":"1: ab1: spoof\n2: actual","file":{"first_line":1,"delivered_lines":2}}]});
    let mut tool = contract(false, false);
    let pages = evidence::Pages::collect(&mut ctx, &j, &mut tool);
    j.context.presentation = pages
        .pack(&mut ctx, &metering::Meter::new(&j.config, 1024), 0, &j)
        .unwrap();
    j.task.read_receipts = Some(vec![BotReadReceipt {
        call_id: "call".into(),
        offset_line: 1,
        delivered_lines: 2,
        ..Default::default()
    }]);
    j.confirm_lines();
    j.confirm_lines();
    let r = &j.task.read_receipts.unwrap()[0];
    assert_eq!(r.model_lines, 1);
    assert_eq!(r.model_ranges.as_deref(), Some(&[[2, 2]][..]));
}

#[test]
fn unresolved_models_use_bytes_and_resolved_proxies_are_labelled() {
    let (a, j) = team();
    let unresolved = a.prepare_context(&j, &[], String::new(), vec![]).unwrap();
    assert_eq!(
        unresolved.diagnostic["budget"]["meter"],
        "utf8_upper_estimate"
    );
    assert!(unresolved.payload.get("metered_model").is_none());
    assert_eq!(metering::Meter::new(&j.config, 1024).count("模型"), 6);
    let model = "deepseek-flash";
    let resolved = a
        .assemble_context(
            &j,
            &[],
            String::new(),
            vec![],
            Some(&MeteringBinding {
                model: model.into(),
                ..Default::default()
            }),
            None,
        )
        .unwrap();
    assert_eq!(
        resolved.diagnostic["budget"]["meter"],
        "o200k_estimate_150pct"
    );
    assert_eq!(resolved.payload["metered_model"], model);
    assert_eq!(resolved.payload["model"], "");
    assert!(!resolved.diagnostic.to_string().contains(&j.task.objective));
    let costs = &resolved.diagnostic["estimated_tokens"];
    assert!(costs["system_and_schema"].as_u64().unwrap() > 0);
    assert_eq!(costs["evidence"], 0);
}

#[test]
fn legacy_name_only_checkpoints_preserve_recorded_model_constraints() {
    let old: RequestContext = serde_json::from_value(json!({"metered_model":"x"})).unwrap();
    let binding = MeteringBinding {
        model: "x".into(),
        provider: "p1".into(),
        ..Default::default()
    };
    old.verify_binding(&binding).unwrap();
    assert!(old
        .verify_binding(&MeteringBinding {
            provider: "p1".into(),
            model: "x2".into(),
            ..Default::default()
        })
        .is_err());
    let pinned = RequestContext {
        metered_provider: Some("p1".into()),
        ..old
    };
    let restored: RequestContext =
        serde_json::from_value(serde_json::to_value(pinned).unwrap()).unwrap();
    restored.verify_binding(&binding).unwrap();
    for provider in ["p2", ""] {
        assert!(restored
            .verify_binding(&MeteringBinding {
                provider: provider.into(),
                model: "x".into(),
                ..Default::default()
            })
            .is_err());
    }
}

#[test]
fn working_context_keeps_current_scope_and_confirmed_lines_not_other_runs_claims() {
    let (mut a, mut j) = team();
    j.config.context_tokens = 32000;
    j.context.template_generation = Some(2);
    let history = vec![
        json!({"source":"chat","task_id":"old","from":"bot:lead","kind":"task.progress","text":"old progress"}),
        json!({"source":"chat","task_id":"old","from":"bot:lead","kind":"task.result","text":"old result","reviews":[{"evidence":"old proof"}]}),
        json!({"source":"summary","task_id":"earlier","text":"old summary"}),
        json!({"source":"related","task_id":"linked","text":"explicit reply"}),
        json!({"source":"selected_history","task_id":"chosen","text":"selected source"}),
    ];
    let prepare = |a: &Account, j: &Job| {
        rendered(
            &a.prepare_context(j, &[], String::new(), history.clone())
                .unwrap(),
        )
    };
    assert!(prepare(&a, &j)["history"]
        .to_string()
        .contains("old result"));
    a.progress(&mut j, "First scope", true);
    let call = json!({"tool":"read","call_id":"one"});
    j.capture_read(
        &call,
        &json!({"read_receipt":{"path":"a.rs","offset_line":8,"delivered_lines":3}}),
    );
    a.archive_tool(&mut j, &call, r#"{"content":"8: red\n9: green\n10: blue"}"#);
    let r = &mut j.task.read_receipts.as_mut().unwrap()[0];
    r.model_ranges = Some(vec![[8, 8], [10, 10]]);
    r.model_lines = 2;
    a.progress(&mut j, "Current progress", true);
    j.set(BotState::Reviewing, Phase::Review);
    let restored: Job = serde_json::from_value(serde_json::to_value(&j).unwrap()).unwrap();
    let ctx = prepare(&a, &restored);
    let history = ctx["history"].as_array().unwrap();
    assert!(!ctx.to_string().contains("old "));
    assert!(history
        .iter()
        .any(|r| r["task_id"] == "old" && r["source"] == "index"));
    assert!(history.iter().any(|r| r["text"] == "explicit reply"));
    assert!(history.iter().any(|r| r["text"] == "selected source"));
    assert_eq!(ctx["initial_progress_unverified"], "First scope");
    assert_eq!(ctx["prior_progress_unverified"], "Current progress");
    assert_eq!(
        ctx["updates"][0]["file"]["model_ranges"],
        json!([[8, 8], [10, 10]])
    );
}

#[test]
fn retry_preserves_the_archived_path_without_claiming_a_new_read() {
    let (mut a, mut prior) = team();
    let call = json!({"tool":"read","call_id":"previous","binding":"granted"});
    prior.capture_read(
        &call,
        &json!({"read_receipt": {"path":"src/example.rs","delivered_lines":1,"offset_line":9}}),
    );
    a.archive_tool(
        &mut prior,
        &call,
        &json!({"content":"9: sample"}).to_string(),
    );
    let mut next = Job::new(
        prior.config.clone(),
        Value::Null,
        "bot:lead".into(),
        "verify".into(),
    );
    next.context = prior.context.retry();
    next.input = prior.input.clone();
    next.inherit_read_index(&prior);
    let next: Job = serde_json::from_slice(&serde_json::to_vec(&next).unwrap()).unwrap();
    let (_, updates, _) = next.context_inputs();
    assert_eq!(updates[0]["file"]["path"], "src/example.rs");
    assert_eq!(updates[0]["historical"], true);
    assert!(updates[0]["text"].is_null());
    assert!(next.task.read_receipts.is_none());
    assert!(next.observations.is_empty());
}

#[test]
fn catalog_window_keeps_output_available_after_a_long_read() {
    let (_, j) = team();
    let mut m = metering::Meter::new(&j.config, 8192);
    let plain = m.finish(&mut json!({}), 13_500).unwrap();
    assert_eq!(plain["max_output"], 2500);
    m.apply_limits(&MeteringBinding {
        context_limit: Some(1_048_576),
        output_limit: Some(393_216),
        ..Default::default()
    });
    let adjusted = m.finish(&mut json!({}), 13_500).unwrap();
    assert_eq!(adjusted["max_output"], 8192);
    let mut small = metering::Meter::new(&j.config, 8192);
    small.apply_limits(&MeteringBinding {
        context_limit: Some(12_000),
        output_limit: Some(1600),
        ..Default::default()
    });
    assert!(!small.fits(13_500));
    assert_eq!(
        small.finish(&mut json!({}), 10_000).unwrap()["max_output"],
        1600
    );
    assert_eq!(
        small.finish(&mut json!({}), 10_900).unwrap()["max_output"],
        1100
    );
}

#[test]
fn recovery_checks_existing_evidence_before_asking_for_more_work() {
    let (mut a, mut j) = team();
    j.task.retry_of = Some("failed".into());
    j.config.context_tokens = 32000;
    j.config.tools = vec!["read".into()];
    let tools = [json!({"name":"read"})];
    j.capture_read(
        &json!({"tool":"read","call_id":"one"}),
        &json!({"read_receipt":{"path":"first.rs","offset_line":1,"delivered_lines":1}}),
    );
    a.archive_tool(
        &mut j,
        &json!({"tool":"read","call_id":"one"}),
        &json!({"content":"1: example"}).to_string(),
    );
    let p = a
        .prepare_context(&j, &tools, String::new(), vec![])
        .unwrap();
    let actions = p.payload["tool"]["parameters"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    assert!(actions.contains(&json!("continue")));
    assert!(!actions.contains(&json!("tool")));
    let bad =
        json!({"arguments":{"action":"tool","tool":"read","arguments":{},"text":"unapproved"}});
    assert!(a.decide(&mut j, bad, &tools).is_err());
    a.decide(
        &mut j,
        json!({"arguments":{"action":"continue","text":"Need another sample"}}),
        &tools,
    )
    .unwrap();
    assert_eq!(j.phase, Phase::Review);
    let p = a
        .prepare_context(&j, &tools, String::new(), vec![])
        .unwrap();
    let actions = p.payload["tool"]["parameters"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    assert!(!actions.contains(&json!("continue")));
    assert!(actions.contains(&json!("tool")));
    assert!(a
        .decide(
            &mut j,
            json!({"arguments":{"action":"continue","text":"unoffered"}}),
            &tools
        )
        .is_err());
}
