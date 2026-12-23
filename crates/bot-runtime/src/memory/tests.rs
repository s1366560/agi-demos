use super::*;

fn account(note: &str) -> Account {
    let mut a = Account::default();
    a.bots.insert(
        "lead".into(),
        BotDefinition {
            id: "lead".into(),
            version: 1,
            name: "Lead".into(),
            memory: note.into(),
            ..Default::default()
        },
    );
    a
}

fn request(a: &Account) -> Job {
    let mut j = a.new_job(
        a.bots["lead"].clone(),
        Value::Null,
        "bot:lead".into(),
        "Please remember short summaries".into(),
    );
    j.context.origin = Some("user-origin".into());
    j
}

#[test]
fn legacy_message_without_consent_has_unchanged_hash_input() {
    let raw = r#"{"message_id":"legacy","conversation_id":"bot:lead","text":"Hello","reply_to":null,"mentions":null}"#;
    let message: BotMessage = serde_json::from_str(raw).unwrap();
    assert_eq!(serde_json::to_string(&message).unwrap(), raw);
}

#[test]
fn edited_note_fences_the_source_even_before_its_first_model_call() {
    let mut a = account("keep this");
    let mut source = request(&a);
    let message = BotMessage {
        message_id: "remember".into(),
        text: source.task.objective.clone(),
        remember: Some("short summaries".into()),
        ..Default::default()
    };
    a.authorize_memory(&mut source, &message).unwrap();
    let ack = source.task.memory_receipt.clone().unwrap();
    assert_eq!(
        source.memory_pins.as_ref().unwrap().get(&ack.id),
        Some(&ack.version)
    );
    assert_eq!(
        a.memory_for(&source).len(),
        1,
        "the excerpt is already in the objective"
    );
    // Rows saved before the source grant was pinned still have their receipt.
    source.memory_pins.as_mut().unwrap().remove(&ack.id);
    let mut active = source.clone();
    active.task.task_id = id();
    active.fence = "old-call".into();
    let mut unrelated = request(&a);
    unrelated.task.objective = "Other request".into();
    for job in [&source, &active, &unrelated] {
        a.save(job.clone());
    }
    let cmd = BotMemoryControl {
        bot_id: "lead".into(),
        id: ack.id,
        version: ack.version,
        action: BotMemoryAction::Edit,
        text: Some("new preference".into()),
        ..Default::default()
    };
    a.revise_memory(&cmd).unwrap();
    for job in [&source, &active] {
        assert_eq!(a.jobs[&job.task.task_id].task.state, BotState::Cancelled);
    }
    assert!(a.jobs[&active.task.task_id].fence.is_empty());
    assert_eq!(
        a.jobs[&unrelated.task.task_id].task.state,
        BotState::Accepted
    );
    assert_eq!(a.memory_for(&unrelated)[0].text, "keep this");
    assert_eq!(a.memory_for(&unrelated).len(), 1);
    let cutoff = a.memory_cutoff("lead");
    assert!(a.revise_memory(&cmd).is_err());
    assert_eq!(a.memory_cutoff("lead"), cutoff);
    // A queued request pinned v1 but started after the edit. It cannot read
    // v2 and a subsequent delete of v2 must not cancel its unrelated work.
    unrelated.fence = "new-call".into();
    a.save(unrelated.clone());
    a.revise_memory(&BotMemoryControl {
        action: BotMemoryAction::Delete,
        version: cmd.version + 1,
        text: None,
        ..cmd
    })
    .unwrap();
    assert_eq!(a.jobs[&unrelated.task.task_id].fence, "new-call");
}

#[test]
fn proposals_need_a_user_excerpt_and_verified_revision_before_injection() {
    let mut a = account("");
    let mut forged = request(&a);
    a.propose_memory(&mut forged, &json!({"memory":"based on private file"}));
    assert_eq!(
        forged.task.memory_receipt.unwrap().status,
        BotMemoryStatus::Invalid
    );
    assert!(a.memory_rows(&a.bots["lead"]).is_empty());

    let mut j = request(&a);
    a.propose_memory(&mut j, &json!({"memory":"short summaries"}));
    let ack = j.task.memory_receipt.as_ref().unwrap();
    assert_eq!(ack.status, BotMemoryStatus::Pending);
    assert!(a.memory_for(&request(&a)).is_empty());
    let mut cmd = BotMemoryControl {
        bot_id: "lead".into(),
        id: ack.id.clone(),
        version: ack.version,
        action: BotMemoryAction::Confirm,
        text: Some("different".into()),
        ..Default::default()
    };
    assert!(a.revise_memory(&cmd).is_err());
    cmd.text = None;
    let saved = a.revise_memory(&cmd).unwrap();
    assert_eq!(saved.status, BotMemoryStatus::Saved);
    assert!(a.revise_memory(&cmd).is_err());
    assert!(
        a.memory_for(&j).is_empty(),
        "older jobs cannot inherit new permissions"
    );
    let mut current = request(&a);
    let visible = a.memory_for(&current);
    assert_eq!(visible[0].message_id.as_deref(), Some("user-origin"));
    assert_eq!(visible[0].text, "short summaries");
    let serialized = serde_json::to_value(&current).unwrap();
    assert_eq!(serialized["config"]["memory"], "");
    current.fence = "in-flight".into();
    let task = current.task.task_id.clone();
    a.save(current.clone());
    cmd.version = saved.version;
    cmd.action = BotMemoryAction::Delete;
    a.revise_memory(&cmd).unwrap();
    assert!(a.memory_for(&current).is_empty());
    assert!(a.memory_for(&request(&a)).is_empty());
    assert_eq!(a.jobs[&task].task.state, BotState::Cancelled);
    assert!(a.memory_cutoff("lead") > 0);
}

#[test]
fn memory_excludes_automation_children_observation_and_shared_chats() {
    let mut a = account("private preference");
    let j = request(&a);
    assert_eq!(a.memory_for(&j).len(), 1);
    assert!(j.config.memory.is_empty());
    for scenario in 0..7 {
        let mut other = j.clone();
        match scenario {
            0 => other.task.routine_id = Some("scheduled".into()),
            1 => other.task.conversation_id = "room:group".into(),
            2 => other.depth = 1,
            3 => other.phase = Phase::Observe,
            4 => other.task.control = Some(true),
            5 => other.task.target = "acp:peer".into(),
            _ => other.task.parent_task_id = Some("lead-task".into()),
        }
        assert!(a.memory_for(&other).is_empty());
        a.propose_memory(&mut other, &json!({"memory":"short summaries"}));
        assert!(other.task.memory_receipt.is_none());
    }
    assert_eq!(a.memory_rows(&a.bots["lead"]).len(), 1);
}

#[test]
fn full_legacy_note_and_revoked_settings_never_truncate_or_restore() {
    let mut a = account(&"甲".repeat(MAX_CHARS));
    let mut j = request(&a);
    a.propose_memory(&mut j, &json!({"memory":"short summaries"}));
    assert_eq!(
        j.task.memory_receipt.as_ref().unwrap().status,
        BotMemoryStatus::Full
    );
    let mut def = a.bots["lead"].clone();
    def.version += 1;
    def.name = "Changed".into();
    a.sync_definition_memory(&mut def).unwrap();
    a.bots.insert("lead".into(), def.clone());
    assert_eq!(a.memory_for(&j)[0].text.chars().count(), MAX_CHARS);
    def.memory.clear();
    a.sync_definition_memory(&mut def).unwrap();
    a.bots.insert("lead".into(), def.clone());
    assert!(a.memory_for(&j).is_empty());
    def.memory = "second".into();
    a.sync_definition_memory(&mut def).unwrap();
    a.bots.insert("lead".into(), def);
    assert!(a.memory_for(&j).is_empty());
    assert_eq!(a.memory_for(&request(&a))[0].text, "second");
}

#[test]
fn a_memory_only_proposal_waits_for_the_exact_user_decision() {
    for confirm in [true, false] {
        let mut a = account("");
        let mut j = request(&a);
        j.config.token_budget = 16000;
        j.context.origin = Some(id());
        let d = json!({"arguments":{"action":"propose_memory","memory":"short summaries","locale":"en",
            "text":"Do not record this as saved", "verified":true,"verification":"literal preference"}});
        a.decide(&mut j, d, &[]).unwrap();
        let key = j.task.task_id.clone();
        let ack = j.task.memory_receipt.clone().unwrap();
        assert_eq!(j.task.state, BotState::WaitingInput);
        assert_eq!(ack.status, BotMemoryStatus::Pending);
        assert!(!a
            .events
            .last()
            .unwrap()
            .payload
            .text
            .contains("Do not record"));
        assert!(a.append(&mut j, "yes").is_err());
        a.save(j);
        assert!(a.memory_for(&request(&a)).is_empty());
        let cmd = BotMemoryControl {
            bot_id: "lead".into(),
            id: ack.id,
            version: ack.version,
            action: if confirm {
                BotMemoryAction::Confirm
            } else {
                BotMemoryAction::Delete
            },
            text: None,
            ..Default::default()
        };
        a.revise_memory(&cmd).unwrap();
        assert!(a.revise_memory(&cmd).is_err());
        assert_eq!(
            a.jobs[&key].task.state,
            if confirm {
                BotState::Completed
            } else {
                BotState::Cancelled
            }
        );
        assert_eq!(a.memory_for(&request(&a)).len(), usize::from(confirm));
    }
}

#[test]
fn legacy_account_json_without_multi_scope_memory_fields_deserializes_cleanly() {
    let raw = r#"{"seq":3,"bots":{},"rooms":{},"jobs":{},"events":[],"receipts":{},"read":{}}"#;
    let decoded: Account = serde_json::from_str(raw).unwrap();
    assert_eq!(decoded.seq, 3);
    assert!(decoded.group_memories.is_empty());
    assert!(decoded.team_memory.is_empty());
    assert!(decoded.undone_memory_journal.is_empty());
}

#[test]
fn optional_updates_and_identity_memory_take_priority_over_large_scoped_memories() {
    let personal_note = format!("personal identity fact {}", "p".repeat(260));
    let mut a = account(&personal_note);
    a.bots.get_mut("lead").unwrap().context_tokens = 12_000;
    // Seed 60 fine-grained (~125-byte JSON) team_memory entries so they saturate
    // optional_limit down to <125 bytes of slack; if packed before optional/identity
    // (~360+ bytes each), both would be evicted.
    for idx in 1..=60_i64 {
        a.team_memory.entries.push(BotMemory {
            id: format!("tm-{idx:02}"),
            version: 1,
            conversation_id: "team".into(),
            source: BotMemorySource::Setting,
            state: BotMemoryStatus::Saved,
            text: format!("team-fact-{idx:02}-{}", "t".repeat(67)),
            updated_at: idx,
            scope: Some(BotMemoryScope::Team),
            scope_id: Some("team".into()),
            ..Default::default()
        });
    }
    let status_update = format!("active status update stays visible {}", "s".repeat(260));
    let mut j = request(&a);
    j.record(context::Kind::Status, None, status_update.clone());

    let prepared = a.prepare_context(&j, &[], String::new(), vec![]).unwrap();
    let ctx: Value = serde_json::from_str(prepared.payload["prompt"].as_str().unwrap()).unwrap();
    assert!(
        ctx["updates"].to_string().contains(&status_update),
        "optional Status update must not be crowded out by fine-grained team_memory"
    );
    assert!(
        ctx["identity"]["memory"]
            .to_string()
            .contains(&personal_note),
        "personal identity.memory must not be crowded out by fine-grained team_memory"
    );
    let team_len = ctx
        .get("team_memory")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert!(
        (1..60).contains(&team_len),
        "tight context window should partially pack team_memory after optional and identity.memory (got {team_len})"
    );

    // Verify room turns keep a >260-char optional Peer update ahead of 60 fine-grained group_memory entries.
    a.rooms.insert(
        "r1".into(),
        BotRoom {
            id: "r1".into(),
            name: "TightRoom".into(),
            host_id: "lead".into(),
            members: vec!["lead".into()],
            ..Default::default()
        },
    );
    for idx in 1..=60_i64 {
        a.group_memories
            .entry("r1".into())
            .or_default()
            .entries
            .push(BotMemory {
                id: format!("gm-{idx:02}"),
                version: 1,
                conversation_id: "room:r1".into(),
                source: BotMemorySource::Setting,
                state: BotMemoryStatus::Saved,
                text: format!("group-fact-{idx:02}-{}", "g".repeat(66)),
                updated_at: idx,
                scope: Some(BotMemoryScope::Group),
                scope_id: Some("r1".into()),
                ..Default::default()
            });
    }
    let peer_update = format!(
        "peer update stays ahead of group_memory {}",
        "r".repeat(260)
    );
    let mut room_job = a.new_job(
        a.bots["lead"].clone(),
        Value::Null,
        "room:r1".into(),
        "room work".into(),
    );
    room_job.record(context::Kind::Peer, None, peer_update.clone());
    let room_prepared = a
        .prepare_context(&room_job, &[], String::new(), vec![])
        .unwrap();
    let room_ctx: Value =
        serde_json::from_str(room_prepared.payload["prompt"].as_str().unwrap()).unwrap();
    assert!(
        room_ctx["updates"].to_string().contains(&peer_update),
        "optional Peer update must not be crowded out by fine-grained group_memory"
    );
    let group_len = room_ctx
        .get("group_memory")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert!(
        (1..60).contains(&group_len),
        "tight room context window should partially pack group_memory after optional updates (got {group_len})"
    );
}

#[test]
fn legacy_memory_paths_reject_secrets_in_authorize_propose_and_confirm() {
    let mut a = account("");

    // 1) authorize_memory rejects explicit BotMessage.remember containing a secret
    let secret_key = "sk-live-1234567890abcdef";
    let mut auth_job = a.new_job(
        a.bots["lead"].clone(),
        Value::Null,
        "bot:lead".into(),
        format!("Remember {secret_key}"),
    );
    let secret_msg = BotMessage {
        message_id: "m-secret".into(),
        text: auth_job.task.objective.clone(),
        remember: Some(secret_key.into()),
        ..Default::default()
    };
    assert_eq!(
        a.authorize_memory(&mut auth_job, &secret_msg).unwrap_err(),
        secret_filter::SECRET_REJECTED
    );
    assert!(auth_job.task.memory_receipt.is_none());
    assert!(a.memory_rows(&a.bots["lead"]).is_empty());

    // 2) propose_memory marks secret proposals Invalid and persists zero Pending rows
    let gh_secret = "ghp_1234567890abcdef123456";
    let mut prop_job = a.new_job(
        a.bots["lead"].clone(),
        Value::Null,
        "bot:lead".into(),
        format!("Please remember {gh_secret}"),
    );
    prop_job.context.origin = Some("origin-secret".into());
    a.propose_memory(&mut prop_job, &json!({"memory": gh_secret}));
    assert_eq!(
        prop_job.task.memory_receipt.as_ref().unwrap().status,
        BotMemoryStatus::Invalid
    );
    assert!(a.memory_rows(&a.bots["lead"]).is_empty());

    // 3) BotMemoryAction::Confirm rejects pre-existing migrated Pending secret rows,
    //    while still allowing Delete so the user can dismiss them cleanly.
    let pending_id = "legacy-pending-secret".to_owned();
    a.memories
        .entry("lead".into())
        .or_default()
        .entries
        .push(BotMemory {
            id: pending_id.clone(),
            version: 1,
            conversation_id: "bot:lead".into(),
            source: BotMemorySource::Proposal,
            state: BotMemoryStatus::Pending,
            text: "Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig".into(),
            updated_at: now(),
            ..Default::default()
        });
    let confirm_cmd = BotMemoryControl {
        bot_id: "lead".into(),
        id: pending_id.clone(),
        version: 1,
        action: BotMemoryAction::Confirm,
        ..Default::default()
    };
    assert_eq!(
        a.revise_memory(&confirm_cmd).unwrap_err(),
        secret_filter::SECRET_REJECTED
    );
    assert!(a.additions.is_empty());
    assert_eq!(
        a.memories["lead"].entries[0].state,
        BotMemoryStatus::Pending
    );

    // Dismissing the stale Pending secret row via Delete still succeeds cleanly.
    let del = a
        .revise_memory(&BotMemoryControl {
            action: BotMemoryAction::Delete,
            ..confirm_cmd
        })
        .unwrap();
    assert_eq!(del.status, BotMemoryStatus::Deleted);
    assert!(a.memories["lead"].entries.is_empty());
}
