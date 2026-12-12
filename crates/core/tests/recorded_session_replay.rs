//! Keyless recorded-session replay integration gate covering Phases 1-3 end-to-end:
//! SessionSurface, AgentInbox, AgentLoopDriver, ToolGuard + parallel batching,
//! SpillStore + spill_read/grep, ToolPtcDispatch + audit recording, two-stage CompactionSeam,
//! SubagentTree zero-copy fork + cold resume + SubagentSettled, CAS TeamTaskBoard
//! + SupervisorPort, SessionProjectionRegistry, and ws_compat (ADR-0012..0018).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_core::agent::compaction::{
    compact_balanced_region, open_compaction, CompactionRequest, CompactionSummarizerPort,
};
use agistack_core::agent::loop_driver::{
    AgentLoopDriver, ModelStepOutput, NoopLoopHook, SurfaceModelPort,
};
use agistack_core::ports::{Clock, CoreResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_core::{
    enqueue_session_input, record_ptc_dispatches, spill_find, spill_read, AssistantStreamFrame,
    CompactStreamFrame, ContentBlock, CostBudget, DerivedModelMessage, EpochHeader, Health,
    InboxTarget, MessageSource, NextAction, PreExecutePolicy, PreToolDecision, PtcToolInvoker,
    QueuedInput, SessionEventPayload, SessionLog, SessionPersistencePort,
    SessionProjectionRegistry, SpillPolicyConfig, SpillStorePort, SubagentActivationSpec,
    SubagentCapabilities, SubagentMode, SubagentStatus, SubagentTree, SupervisorPort,
    SupervisorVerdict, SurfaceOp, TeamTaskBoard, TeamTaskSnapshot, TeamTaskStatus, TokenUsage,
    ToolCallSpec, ToolCardStatus, ToolExecutionPipeline, ToolExecutionView, ToolGuard,
    ToolGuardDenial, ToolHost, ToolPtcDispatch, ToolStep, TranscriptEntry, TriggerReason,
    TurnEndReason,
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct ReplayFixture {
    session_id: String,
    user_prompt: String,
    steer_prompt: String,
    ptc_script: String,
    expected_ptc_calls: usize,
}

#[derive(Default)]
struct InMemorySpill {
    blobs: Mutex<BTreeMap<String, Arc<str>>>,
}

#[async_trait]
impl SpillStorePort for InMemorySpill {
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
        self.blobs
            .lock()
            .unwrap()
            .insert(format!("{session_id}:{spill_id}"), Arc::from(content));
        Ok(())
    }

    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        Ok(self
            .blobs
            .lock()
            .unwrap()
            .get(&format!("{session_id}:{spill_id}"))
            .cloned())
    }
}

struct ReplayToolHost;
#[async_trait]
impl ToolHost for ReplayToolHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["read".into(), "grep".into(), "delete_file".into()]
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            "grep" => {
                if input_json.contains("SessionSurface") {
                    Ok(json!({ "hit": "core/src/agent/session.rs" }).to_string())
                } else {
                    let mut lines: Vec<String> = (1..=60).map(|i| format!("row {i}")).collect();
                    lines.push("TRACEBACK: panic at replay_gate:99".into());
                    Ok(lines.join("\n"))
                }
            }
            "read" => Ok(json!({ "ok": true, "input": input_json }).to_string()),
            _ => Ok(json!({ "deleted": false }).to_string()),
        }
    }
}

struct ScriptedModel {
    step_num: AtomicUsize,
}

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let idx = self.step_num.fetch_add(1, Ordering::Relaxed);
        if idx == 0 {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "running parallel tools and blocked delete".into(),
                }],
                tool_calls: vec![
                    ToolCallSpec {
                        call_id: "c1".into(),
                        name: "grep".into(),
                        raw_arguments: r#"{"logs":true}"#.into(),
                    },
                    ToolCallSpec {
                        call_id: "c2".into(),
                        name: "delete_file".into(),
                        raw_arguments: r#"{"path":"main.rs"}"#.into(),
                    },
                ],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: "running parallel tools and blocked delete".into(),
                }],
                usage: Some(TokenUsage {
                    prompt_tokens: 120,
                    completion_tokens: 30,
                    cached_tokens: 10,
                    cache_write_tokens: 0,
                }),
                stop_reason: None,
                resolved_route: None,
            })
        } else {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "all checks completed".into(),
                }],
                tool_calls: vec![],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: "all checks completed".into(),
                }],
                usage: Some(TokenUsage {
                    prompt_tokens: 150,
                    completion_tokens: 15,
                    cached_tokens: 50,
                    cache_write_tokens: 0,
                }),
                stop_reason: None,
                resolved_route: None,
            })
        }
    }
}

struct AllowPolicy;
#[async_trait]
impl PreExecutePolicy for AllowPolicy {
    async fn evaluate(&self, _exec: &ToolExecutionView) -> PreToolDecision {
        PreToolDecision::Allow
    }
}

struct BlockDeleteGuard;
impl ToolGuard for BlockDeleteGuard {
    fn check(&self, exec: &ToolExecutionView) -> Option<ToolGuardDenial> {
        (exec.name == "delete_file").then(|| ToolGuardDenial {
            reason: "monotonic guard denies delete_file".into(),
            code: "GUARD_DENIED".into(),
        })
    }
}

struct DeterministicSummary;
#[async_trait]
impl CompactionSummarizerPort for DeterministicSummary {
    async fn summarize(&self, _messages: &[DerivedModelMessage]) -> CoreResult<String> {
        Ok("keyless replay summary".into())
    }
}

struct FixedSupervisor;
#[async_trait]
impl SupervisorPort for FixedSupervisor {
    async fn review(
        &self,
        _reason: TriggerReason,
        _round: u64,
        _transcript: &[TranscriptEntry],
    ) -> CoreResult<SupervisorVerdict> {
        Ok(SupervisorVerdict::new(
            Health::Healthy,
            NextAction::Continue,
            "approved by test supervisor",
        ))
    }
}

#[derive(Default)]
struct InMemoryPersistence {
    events: Mutex<BTreeMap<String, Vec<agistack_core::SessionEventEnvelope>>>,
}

#[async_trait]
impl SessionPersistencePort for InMemoryPersistence {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[agistack_core::SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.events
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .extend(events.iter().cloned());
        Ok(())
    }

    async fn load_events(
        &self,
        session_id: &str,
    ) -> CoreResult<Vec<agistack_core::SessionEventEnvelope>> {
        Ok(self
            .events
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        Ok(self.events.lock().unwrap().keys().cloned().collect())
    }
}

struct ReplayClock;
impl Clock for ReplayClock {
    fn now_ms(&self) -> i64 {
        10
    }
}

#[test]
fn canonical_recorded_session_replays_deterministically_without_keys() {
    let fixture: ReplayFixture =
        serde_json::from_str(include_str!("fixtures/canonical_session_replay.json")).unwrap();
    let spill = InMemorySpill::default();
    let mut pipeline = ToolExecutionPipeline::new(SpillPolicyConfig {
        max_inline_bytes: 180,
    });
    pipeline.add_pre_policy(Arc::new(AllowPolicy));
    pipeline.add_guard(Arc::new(BlockDeleteGuard));

    let tool_step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("read", "read", json!({})),
            ToolDefinition::new("grep", "grep", json!({})),
            ToolDefinition::new("delete_file", "del", json!({})),
        ],
        &["read", "grep"],
    );

    let mut session = SessionLog::new(&fixture.session_id);
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "m-user".into(),
            content: vec![ContentBlock::Text {
                text: fixture.user_prompt.clone(),
            }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    enqueue_session_input(
        &mut session,
        InboxTarget::NextStep,
        QueuedInput {
            message_id: "m-steer".into(),
            content: vec![ContentBlock::Text {
                text: fixture.steer_prompt.clone(),
            }],
            source: MessageSource::User,
        },
        2,
    )
    .unwrap();
    enqueue_session_input(
        &mut session,
        InboxTarget::NextStep,
        QueuedInput {
            message_id: "m-inject".into(),
            content: vec![ContentBlock::Text {
                text: "env_hint=portable".into(),
            }],
            source: MessageSource::Injected {
                producer: "system".into(),
            },
        },
        3,
    )
    .unwrap();

    let model = ScriptedModel {
        step_num: AtomicUsize::new(0),
    };
    let supervisor = FixedSupervisor;
    let clock = ReplayClock;
    let driver = AgentLoopDriver {
        model: &model,
        tools: &ReplayToolHost,
        pipeline: &pipeline,
        spill: Some(&spill),
        supervisor: Some(&supervisor),
        hooks: &NoopLoopHook,
        clock: &clock,
        max_steps_per_turn: 6,
    };
    let header = EpochHeader {
        provider: "recorded".into(),
        model: "deterministic-v1".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec!["read".into(), "grep".into(), "delete_file".into()],
    };

    let turn_res = futures::executor::block_on(driver.run_turn(
        &mut session,
        1,
        &header,
        &tool_step,
        CostBudget::rounds(10),
    ))
    .unwrap();
    assert_eq!(turn_res.reason, TurnEndReason::Completed);
    assert_eq!(turn_res.final_text.as_deref(), Some("all checks completed"));

    // Verify spill retrieved omitted trailing traceback via spill_read / spill_find.
    let hits = futures::executor::block_on(spill_find(
        &spill,
        &fixture.session_id,
        "spill-c1",
        0,
        "TRACEBACK",
        10,
    ))
    .unwrap();
    assert_eq!(hits.matches.len(), 1);
    let offset = hits.matches[0].byte_offset;
    let tail_slice = futures::executor::block_on(spill_read(
        &spill,
        &fixture.session_id,
        "spill-c1",
        offset,
        128,
        2,
    ))
    .unwrap();
    assert!(tail_slice
        .text
        .contains("TRACEBACK: panic at replay_gate:99"));

    // Verify ToolPtcDispatch enforces strict fail-closed empty allowlist.
    let empty_deny_dispatch = ToolPtcDispatch::new(
        &fixture.session_id,
        &pipeline,
        &tool_step,
        &ReplayToolHost,
        Some(&spill),
        &[],
        8,
    );
    assert!(
        futures::executor::block_on(empty_deny_dispatch.invoke_tool(
            "ptc-deny-1",
            "grep",
            json!({ "q": "SessionSurface" }),
        ))
        .is_err(),
        "empty PTC allowlist must fail closed"
    );

    // Run PTC tool dispatches through ToolPtcDispatch (full QuickJS-NG WASM
    // execution of `fixture.ptc_script` is verified in `agistack-adapters-wasmtime`).
    let dispatch = ToolPtcDispatch::new(
        &fixture.session_id,
        &pipeline,
        &tool_step,
        &ReplayToolHost,
        Some(&spill),
        &["read".into(), "grep".into()],
        8,
    );
    let r1 = futures::executor::block_on(dispatch.invoke_tool(
        "ptc-1",
        "grep",
        json!({ "q": "SessionSurface" }),
    ))
    .unwrap();
    let r2 = futures::executor::block_on(dispatch.invoke_tool(
        "ptc-2",
        "read",
        json!({ "path": "a.rs" }),
    ))
    .unwrap();
    let r3 = futures::executor::block_on(dispatch.invoke_tool(
        "ptc-3",
        "read",
        json!({ "path": "b.rs" }),
    ))
    .unwrap();
    assert_eq!(r1.output["hit"], "core/src/agent/session.rs");
    let ptc_records = vec![r1, r2, r3];
    assert_eq!(ptc_records.len(), fixture.expected_ptc_calls);
    record_ptc_dispatches(&mut session, "c1", &ptc_records, 25, "replay-gen").unwrap();
    assert!(!fixture.ptc_script.is_empty());

    let boundary = session.events().last().unwrap().seq;

    // SubagentSeam zero-copy fork + cold resume + SubagentSettled.
    let mut tree = SubagentTree::new(&fixture.session_id);
    let child_path = tree
        .fork(
            &mut session,
            SubagentActivationSpec {
                name: "verifier".into(),
                label: "Verifier".into(),
                mode: SubagentMode::Fork,
                parent_path: None,
                preset_id: None,
                boundary_seq: Some(boundary),
                external_backend: None,
                capabilities: SubagentCapabilities::default(),
            },
            boundary,
            30,
        )
        .unwrap();
    tree.mark_idle(&child_path).unwrap();
    assert!(tree
        .send_message(
            "lead",
            &child_path,
            "cold-msg-1",
            vec![ContentBlock::Text {
                text: "resume check".into(),
            }],
            31,
        )
        .unwrap());
    tree.settle(
        &mut session,
        agistack_core::SubagentSettleRequest {
            target_path: &child_path,
            message_id: "sub-done".into(),
            summary: "verified".into(),
            stop_reason: "ok".into(),
            failed: false,
            timestamp_ms: 32,
        },
    )
    .unwrap();
    assert_eq!(
        tree.resolve(&child_path).unwrap().status,
        SubagentStatus::Settled
    );

    // CAS TeamTaskBoard + SessionLog emission.
    let mut board = TeamTaskBoard::from_authorized_session(&session).unwrap();
    let t1 = TeamTaskSnapshot {
        id: "t1".into(),
        revision: 1,
        subject: "audit".into(),
        description: "audit core".into(),
        status: TeamTaskStatus::Pending,
        owner_id: None,
        owner_name: None,
        blocked_by: vec![],
        write_scopes: vec![],
    };
    let t2 = TeamTaskSnapshot {
        id: "t2".into(),
        revision: 1,
        subject: "patch".into(),
        description: "apply patch".into(),
        status: TeamTaskStatus::Pending,
        owner_id: None,
        owner_name: None,
        blocked_by: vec!["t1".into()],
        write_scopes: vec!["crates/core/".into()],
    };
    board.compare_and_set(None, t1.clone()).unwrap();
    board.compare_and_set(None, t2.clone()).unwrap();
    let conflict = board
        .compare_and_set(
            Some(99),
            TeamTaskSnapshot {
                revision: 2,
                status: TeamTaskStatus::Completed,
                ..t1.clone()
            },
        )
        .unwrap_err();
    assert!(conflict.to_string().contains("stale expected revision"));
    let _verdict =
        futures::executor::block_on(supervisor.review(TriggerReason::CostCeiling, 1, &[])).unwrap();
    session
        .append(
            SessionEventPayload::TeamTaskUpdated { snapshot: t1 },
            40,
            None,
            vec![],
            "replay-gen",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::TeamTaskUpdated { snapshot: t2 },
            41,
            None,
            vec![],
            "replay-gen",
            false,
        )
        .unwrap();

    // Persistence round-trip + SessionProjectionRegistry + ws_compat parity.
    let store = InMemoryPersistence::default();
    futures::executor::block_on(store.append_events(&fixture.session_id, session.events()))
        .unwrap();
    let reloaded = SessionLog::from_events(
        &fixture.session_id,
        futures::executor::block_on(store.load_events(&fixture.session_id)).unwrap(),
        0,
    )
    .unwrap();
    let snap_live = SessionProjectionRegistry::project(&session).unwrap();
    let snap_reloaded = SessionProjectionRegistry::project(&reloaded).unwrap();
    assert_eq!(snap_live, snap_reloaded);
    assert!(snap_live
        .tool_cards
        .iter()
        .any(|c| c.call_id == "c2" && c.status == ToolCardStatus::Failed));
    assert_eq!(snap_live.subagent_catalog.len(), 1);
    assert_eq!(snap_live.team_tasks.len(), 2);

    // Canonical 3-frame wire protocol: SessionEventEnvelope, AssistantStreamFrame, Snapshot.
    let encoded_events = serde_json::to_vec(session.events()).unwrap();
    let decoded_events: Vec<agistack_core::SessionEventEnvelope> =
        serde_json::from_slice(&encoded_events).unwrap();
    assert_eq!(decoded_events.len(), session.events().len());
    let stream_frame = AssistantStreamFrame::Chunk {
        turn: 1,
        step: 1,
        delta: CompactStreamFrame::TextDelta { text: "ok".into() },
    };
    let roundtrip_frame: AssistantStreamFrame =
        serde_json::from_value(serde_json::to_value(&stream_frame).unwrap()).unwrap();
    assert_eq!(roundtrip_frame, stream_frame);

    // Interrupted compaction recovery lock detection + closure check.
    let surface_end = session
        .events()
        .iter()
        .rposition(|e| e.payload.is_surface_event())
        .unwrap() as u64;
    let first_surface = session
        .events()
        .iter()
        .position(|e| e.payload.is_surface_event())
        .unwrap() as u64;
    if first_surface < surface_end {
        session
            .append(
                SessionEventPayload::CompactionStart {
                    compaction_id: "cmp-open".into(),
                    turn: Some(1),
                },
                60,
                None,
                vec![],
                "",
                false,
            )
            .unwrap();
        assert_eq!(open_compaction(&session), Some("cmp-open"));
        let mut s2 = SessionLog::new("s-cmp");
        s2.append(
            SessionEventPayload::UserMessage {
                message_id: "u1".into(),
                content: vec![ContentBlock::Text { text: "hi".into() }],
                source: MessageSource::User,
            },
            1,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
        s2.append(
            SessionEventPayload::AssistantMessage {
                turn: 1,
                step: 1,
                content: vec![ContentBlock::Text { text: "ok".into() }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage::default()),
                interrupted: false,
            },
            2,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
        let store2 = InMemoryPersistence::default();
        futures::executor::block_on(store2.append_events("s-cmp", s2.events())).unwrap();
        futures::executor::block_on(compact_balanced_region(
            &mut s2,
            &store2,
            &DeterministicSummary,
            &agistack_core::CharEstimateTokenMeter,
            CompactionRequest {
                id: "cmp-ok",
                start_seq: 0,
                end_seq: 1,
                turn: Some(1),
                timestamp_ms: 3,
                provider: "p",
                model: "m",
                generation_digest: "gen-1",
            },
        ))
        .unwrap();
        assert!(open_compaction(&s2).is_none());
    }
}
