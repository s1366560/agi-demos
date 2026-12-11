use super::*;

fn text(s: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::Text { text: s.into() }]
}

#[test]
fn surface_append_replace_and_transcript_preserve_history() {
    let mut log = SessionLog::new("s-1");
    let e0 = log
        .append(
            SessionEventPayload::TurnStart { turn: 1 },
            1,
            None,
            vec![],
            "g1",
            false,
        )
        .unwrap();
    let e1 = log
        .append(
            SessionEventPayload::UserMessage {
                message_id: "m1".into(),
                content: text("hello"),
                source: MessageSource::User,
            },
            2,
            Some(SurfaceOp::Append),
            vec![],
            "g1",
            false,
        )
        .unwrap();
    let e2 = log
        .append(
            SessionEventPayload::AssistantMessage {
                turn: 1,
                step: 1,
                content: text("hi there"),
                tool_calls: vec![],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: "hi there".into(),
                }],
                usage: Some(TokenUsage {
                    prompt_tokens: 10,
                    completion_tokens: 5,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                }),
                interrupted: false,
            },
            3,
            Some(SurfaceOp::Append),
            vec![],
            "g1",
            false,
        )
        .unwrap();
    log.append(
        SessionEventPayload::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Completed,
        },
        4,
        None,
        vec![],
        "g1",
        false,
    )
    .unwrap();

    assert_eq!(e0.seq, 0);
    assert_eq!(log.derive_messages().len(), 2);

    // Replace e1..=e2 with compaction summary while transcript retains original appends.
    log.append(
        SessionEventPayload::UserMessage {
            message_id: "cmp-1".into(),
            content: text("summary"),
            source: MessageSource::CompactionCheckpoint {
                compaction_id: "c1".into(),
            },
        },
        5,
        Some(SurfaceOp::Replace {
            start_seq: e1.seq,
            end_seq: e2.seq,
            shadowed_seqs: vec![e1.seq, e2.seq],
        }),
        vec![e1.seq, e2.seq],
        "g1",
        false,
    )
    .unwrap();

    let derived = log.derive_messages();
    assert_eq!(derived.len(), 1);
    assert_eq!(derived[0].content, text("summary"));
    assert_eq!(log.transcript_events().len(), 2);
    assert_eq!(log.surface().replace_generation(), 1);

    // Verify replay from serialized events, not the live projection cache.
    let persisted = serde_json::to_vec(log.events()).unwrap();
    let events = serde_json::from_slice(&persisted).unwrap();
    let mut restored = SessionLog::from_events("restored", events, 0).unwrap();
    assert_eq!(restored.derive_messages(), derived);
    assert_eq!(restored.transcript_events(), log.transcript_events());
    assert_eq!(restored.surface(), log.surface());
}

#[test]
fn shared_session_append_replay_fixture() {
    use serde_json::{json, Value};

    #[derive(serde::Deserialize)]
    struct Row {
        event_id: String,
        event_time_us: u64,
        event_counter: u64,
        rust_seq: u64,
        rust_payload: SessionEventPayload,
        surface_op: SurfaceOp,
    }

    #[derive(serde::Deserialize)]
    struct Fixture {
        events: Vec<Row>,
        expected_messages: Vec<Value>,
        resume_after_event_id: String,
    }

    let mut fixture: Fixture =
        serde_json::from_str(include_str!("../session_append_replay_v1.json")).unwrap();
    fixture
        .events
        .sort_by_key(|row| (row.event_time_us, row.event_counter));
    let mut resume_after = None;
    let mut events = Vec::new();
    for (position, row) in fixture.events.into_iter().enumerate() {
        assert_eq!(position as u64, row.rust_seq);
        if row.event_id == fixture.resume_after_event_id {
            resume_after = Some(row.rust_seq);
        }
        events.push(SessionEventEnvelope {
            seq: row.rust_seq,
            timestamp_ms: row.event_time_us / 1000,
            ignorable: false,
            surface_op: Some(row.surface_op),
            source_event_seqs: vec![],
            generation_digest: "test-generation".into(),
            payload: row.rust_payload,
        });
    }
    let mut log = SessionLog::from_events("fixture", events, 0).unwrap();
    let messages = log.derive_messages();
    let normalized: Vec<_> = messages
        .iter()
        .map(|message| {
            let content: String = message
                .content
                .iter()
                .map(|block| match block {
                    ContentBlock::Text { text } => text.as_str(),
                    _ => panic!("append-only parity fixture expects plain text"),
                })
                .collect();
            let mut normalized = json!({"role": message.role, "content": content});
            if let Some(id) = &message.call_id {
                normalized["tool_call_id"] = json!(id);
            }
            if !message.tool_calls.is_empty() {
                normalized["tool_calls"] = json!(message
                    .tool_calls
                    .iter()
                    .map(|call| json!({
                        "id": call.call_id,
                        "type": "function",
                        "function": {"name": call.name, "arguments": call.raw_arguments},
                    }))
                    .collect::<Vec<_>>());
            }
            normalized
        })
        .collect();
    assert_eq!(normalized, fixture.expected_messages);
    let resume_after = resume_after.expect("fixture resume UUID must map to its sequence");
    let suffix: Vec<_> = messages
        .iter()
        .zip(&normalized)
        .filter_map(|(message, normalized)| (message.seq > resume_after).then_some(normalized))
        .collect();
    assert_eq!(
        suffix,
        fixture.expected_messages[resume_after as usize + 1..]
            .iter()
            .collect::<Vec<_>>()
    );
}

#[test]
fn from_events_rejects_unrecognized_non_ignorable_event() {
    let bad = SessionEventEnvelope {
        seq: 0,
        timestamp_ms: 1,
        ignorable: false,
        surface_op: None,
        source_event_seqs: vec![],
        generation_digest: "".into(),
        payload: SessionEventPayload::Unknown {
            event_type: "future/required".into(),
            raw: serde_json::json!({}),
        },
    };
    assert!(SessionLog::from_events("s", vec![bad], 0).is_err());

    let ok = SessionEventEnvelope {
        seq: 0,
        timestamp_ms: 1,
        ignorable: true,
        surface_op: None,
        source_event_seqs: vec![],
        generation_digest: "".into(),
        payload: SessionEventPayload::Unknown {
            event_type: "future/info".into(),
            raw: serde_json::json!({}),
        },
    };
    assert!(SessionLog::from_events("s", vec![ok], 0).is_ok());
}

#[test]
fn append_and_replay_enforce_identical_source_order() {
    let mut log = SessionLog::new("s");
    let payload = SessionEventPayload::TurnStart { turn: 1 };
    assert!(log
        .append(payload.clone(), 0, None, vec![0], "", false)
        .is_err());
    assert_eq!(log.next_seq(), 0);
    let mut event = log.append(payload, 0, None, vec![], "", false).unwrap();
    assert!(SessionLog::from_events("s", vec![event.clone()], 2).is_err());
    event.source_event_seqs.push(0);
    assert!(SessionLog::from_events("s", vec![event], 0).is_err());
}

#[test]
fn fork_enforces_closed_turn_and_preserves_prefix() {
    let mut parent = SessionLog::new("p1");
    parent
        .append(
            SessionEventPayload::TurnStart { turn: 1 },
            1,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
    parent
        .append(
            SessionEventPayload::UserMessage {
                message_id: "m1".into(),
                content: text("q"),
                source: MessageSource::User,
            },
            2,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
    assert!(parent.fork("c1", None, 3).is_err());

    let end = parent
        .append(
            SessionEventPayload::TurnEnd {
                turn: 1,
                reason: TurnEndReason::Completed,
            },
            3,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
    let mut child = parent.fork("c1", Some(end.seq), 4).unwrap();
    assert_eq!(child.inherited_event_count(), 3);
    assert_eq!(child.derive_messages().len(), 1);
}

#[test]
fn workspace_root_changed_wire_roundtrip_fold_and_fork_independence() {
    let mut parent = SessionLog::new("ws-parent");
    assert_eq!(parent.fold_workspace_root(None), None);
    assert_eq!(
        parent.fold_workspace_root(Some("/ws/header")),
        Some("/ws/header")
    );

    let ev = parent
        .append(
            SessionEventPayload::WorkspaceRootChanged {
                workspace_root: "/ws/alpha".into(),
            },
            10,
            None,
            vec![],
            "g1",
            false,
        )
        .unwrap();
    let wire = serde_json::to_value(&ev.payload).unwrap();
    assert_eq!(wire["type"], "workspace_root_changed");
    assert_eq!(wire["data"]["workspace_root"], "/ws/alpha");
    let decoded: SessionEventPayload = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded, ev.payload);

    assert_eq!(
        parent.fold_workspace_root(Some("/ws/header")),
        Some("/ws/alpha")
    );
    assert!(parent.surface().nodes().is_empty());

    let mut child = parent.fork("ws-child", Some(ev.seq), 11).unwrap();
    assert_eq!(child.fold_workspace_root(None), Some("/ws/alpha"));

    child
        .append(
            SessionEventPayload::WorkspaceRootChanged {
                workspace_root: "/ws/beta".into(),
            },
            12,
            None,
            vec![],
            "g1",
            false,
        )
        .unwrap();
    assert_eq!(child.fold_workspace_root(None), Some("/ws/beta"));
    assert_eq!(parent.fold_workspace_root(None), Some("/ws/alpha"));
}
