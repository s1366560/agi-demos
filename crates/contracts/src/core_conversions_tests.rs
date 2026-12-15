use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, EpochHeader, HeaderReason, InboxTarget, MessageSource,
    QueuedInput, SessionEventEnvelope, SessionEventPayload, SubagentCatalogEntry, TeamTaskSnapshot,
    TeamTaskStatus, TokenUsage, ToolCallSpec, ToolErrorInfo, TurnEndReason,
};
use serde_json::json;

use crate::session_events::{SessionEventDto, SessionEventPayloadDto};

#[test]
fn session_event_payload_dto_roundtrips_all_variants_with_core() {
    let samples = vec![
        SessionEventPayload::TurnStart { turn: 1 },
        SessionEventPayload::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Completed,
        },
        SessionEventPayload::StepStart { turn: 1, step: 2 },
        SessionEventPayload::StepEnd { turn: 1, step: 2 },
        SessionEventPayload::RequestHeader {
            header: EpochHeader {
                provider: "anthropic".into(),
                model: "claude".into(),
                reasoning_effort: Some("high".into()),
                max_tokens: Some(4096),
                tool_names: vec!["read".into()],
            },
            reason: HeaderReason::Initial,
            starts_series: true,
        },
        SessionEventPayload::RequestContext {
            provider: "openai".into(),
            model: "gpt-4.1".into(),
            context_window: Some(128_000),
        },
        SessionEventPayload::SystemMessage {
            turn: 1,
            step: 1,
            content: vec![ContentBlock::Text { text: "sys".into() }],
            source_id: "prompt:0".into(),
            reset: false,
        },
        SessionEventPayload::UserMessage {
            message_id: "m1".into(),
            content: vec![
                ContentBlock::Text { text: "hi".into() },
                ContentBlock::ImageRef {
                    media_id: "img1".into(),
                    mime_type: "image/png".into(),
                    offloaded: false,
                },
            ],
            source: MessageSource::User,
        },
        SessionEventPayload::AssistantMessage {
            turn: 1,
            step: 1,
            content: vec![
                ContentBlock::Thinking {
                    text: "hmm".into(),
                    signature: Some("sig".into()),
                    redacted: false,
                },
                ContentBlock::Text {
                    text: "done".into(),
                },
            ],
            tool_calls: vec![ToolCallSpec {
                call_id: "c1".into(),
                name: "read".into(),
                raw_arguments: "{}".into(),
            }],
            stream: vec![CompactStreamFrame::TextDelta { text: "d".into() }],
            usage: Some(TokenUsage {
                prompt_tokens: 100,
                completion_tokens: 20,
                cached_tokens: 50,
                cache_write_tokens: 10,
            }),
            interrupted: false,
        },
        SessionEventPayload::AssistantAttempt {
            failure_code: None,
            diagnostic_id: None,
            network_error: Some(agistack_core::agent::session::ModelNetworkError {
                provider: "sample".into(),
                code: "synthetic".into(),
                diagnostic_id: "NET-0123456789ABCDEF".into(),
            }),
            turn: 1,
            step: 1,
            stream: vec![CompactStreamFrame::ThinkingDelta { text: "t".into() }],
            usage: None,
        },
        SessionEventPayload::ToolCall {
            turn: 1,
            step: 1,
            call_id: "c1".into(),
            name: "read".into(),
            raw_arguments: "{\"path\":\"a.txt\"}".into(),
        },
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "c1".into(),
            is_error: false,
            content: vec![ContentBlock::SpillPreview {
                spill_id: "sp1".into(),
                preview: "first".into(),
                total_lines: 10,
                total_bytes: 200,
            }],
            error: Some(ToolErrorInfo {
                effect: None,
                name: "warn".into(),
                code: "E0".into(),
                reason: Some("note".into()),
            }),
            meta: Some(json!({ "ms": 5 })),
        },
        SessionEventPayload::ToolPtcDispatch {
            parent_call_id: "p1".into(),
            sub_call_id: "s1".into(),
            name: "list".into(),
            is_error: false,
            content: vec![ContentBlock::Text { text: "ok".into() }],
        },
        SessionEventPayload::InboxSpliced {
            target: InboxTarget::NextStep,
            start: 0,
            delete_count: 1,
            inserted: vec![QueuedInput {
                message_id: "q1".into(),
                content: vec![ContentBlock::Text {
                    text: "steer".into(),
                }],
                source: MessageSource::SubagentSettled {
                    sender_session_id: "sub-1".into(),
                    summary: "done".into(),
                    stop_reason: "completed".into(),
                },
            }],
        },
        SessionEventPayload::CompactionStart {
            compaction_id: "cmp-1".into(),
            turn: Some(2),
        },
        SessionEventPayload::CompactionSummary {
            compaction_id: "cmp-1".into(),
            shadowed_range: (1, 4),
            shadowed_seqs: vec![1, 2, 3, 4],
            shadowed_tokens: 900,
            provider: "openai".into(),
            model: "gpt-4.1".into(),
        },
        SessionEventPayload::CompactionEnd {
            compaction_id: "cmp-1".into(),
            turn: Some(2),
            error: None,
        },
        SessionEventPayload::ImageOffload {
            target_seq: 3,
            image_indexes: vec![0],
        },
        SessionEventPayload::SubagentCatalogAdded {
            entry: SubagentCatalogEntry {
                child_session_id: "child-1".into(),
                parent_session_id: "parent-1".into(),
                name: "worker".into(),
                mode: "fork".into(),
                label: "Research".into(),
            },
        },
        SessionEventPayload::TeamTaskUpdated {
            snapshot: TeamTaskSnapshot {
                id: "task-1".into(),
                revision: 2,
                subject: "Build".into(),
                description: "Run".into(),
                status: TeamTaskStatus::InProgress,
                owner_id: Some("u1".into()),
                owner_name: None,
                blocked_by: vec![],
                write_scopes: vec!["crates/".into()],
            },
        },
        SessionEventPayload::SessionEndSeed { inherited: true },
        SessionEventPayload::WorkspaceRootChanged {
            workspace_root: "/tmp/ws".into(),
        },
        SessionEventPayload::PluginCustom {
            plugin_id: "probe".into(),
            event_type: "count".into(),
            payload: serde_json::json!(1),
        },
        SessionEventPayload::Unknown {
            event_type: "custom".into(),
            raw: json!({ "k": 1 }),
        },
    ];

    assert_eq!(samples.len(), 24);
    for core_payload in samples {
        let core_json = serde_json::to_value(&core_payload).unwrap();
        let dto = SessionEventPayloadDto::from(&core_payload);
        let dto_json = serde_json::to_value(&dto).unwrap();
        assert_eq!(
            core_json,
            dto_json,
            "JSON wire mismatch for tag {}",
            dto.event_type_tag()
        );
        let roundtripped_core: SessionEventPayload =
            serde_json::from_value(dto_json.clone()).unwrap();
        assert_eq!(roundtripped_core, core_payload);
        let roundtripped_dto: SessionEventPayloadDto = serde_json::from_value(core_json).unwrap();
        assert_eq!(roundtripped_dto, dto);
    }
}

#[test]
fn session_event_dto_text_excludes_thinking_and_redacted_blocks() {
    let thinking_only = SessionEventEnvelope {
        seq: 1,
        timestamp_ms: 1000,
        ignorable: false,
        surface_op: None,
        source_event_seqs: vec![],
        generation_digest: String::new(),
        payload: SessionEventPayload::AssistantMessage {
            turn: 1,
            step: 1,
            content: vec![
                ContentBlock::Thinking {
                    text: "private chain".into(),
                    signature: Some("sig_1".into()),
                    redacted: false,
                },
                ContentBlock::Thinking {
                    text: "OPAQUE_CIPHER".into(),
                    signature: None,
                    redacted: true,
                },
            ],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            interrupted: false,
        },
    };
    let dto_only = SessionEventDto::from(&thinking_only);
    assert_eq!(dto_only.text, None);
    let serialized = serde_json::to_value(&dto_only.payload).unwrap();
    assert_eq!(serialized["data"]["content"][0]["kind"], "thinking");
    assert_eq!(serialized["data"]["content"][0]["signature"], "sig_1");

    let mixed = SessionEventEnvelope {
        seq: 2,
        timestamp_ms: 1001,
        ignorable: false,
        surface_op: None,
        source_event_seqs: vec![],
        generation_digest: String::new(),
        payload: SessionEventPayload::AssistantMessage {
            turn: 1,
            step: 2,
            content: vec![
                ContentBlock::Thinking {
                    text: "private chain".into(),
                    signature: Some("sig_2".into()),
                    redacted: false,
                },
                ContentBlock::Text {
                    text: "visible text".into(),
                },
            ],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            interrupted: false,
        },
    };
    let dto_mixed = SessionEventDto::from(&mixed);
    assert_eq!(dto_mixed.text.as_deref(), Some("visible text"));
}

#[test]
fn interrupted_attempt_has_one_stable_diagnostic_across_replays() {
    let event = SessionEventPayload::AssistantAttempt {
        turn: 1,
        step: 2,
        stream: vec![CompactStreamFrame::TextDelta {
            text: "part".into(),
        }],
        usage: None,
        network_error: None,
        failure_code: Some("STREAM_INTERRUPTED".into()),
        diagnostic_id: Some("LLM-1".into()),
    };
    let dto = SessionEventPayloadDto::from(&event);
    assert_eq!(dto, SessionEventPayloadDto::from(&event));
    let SessionEventPayloadDto::AssistantAttempt {
        failure: Some(failure),
        ..
    } = dto
    else {
        panic!("missing failure");
    };
    assert_eq!(failure.diagnostic_id, "LLM-1");
    assert_eq!(failure.code, "STREAM_INTERRUPTED");
}
