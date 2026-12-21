//! Unit tests for CompactionSeam, atomic multi-block Stage-1 spill, M1c carry-forward
//! journal-advance fix, CompactionPolicy::with_context_limit, and AnchoredTokenMeter subset safety.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::*;
use crate::agent::compaction::CompactionSummarizerPort;
use crate::agent::session::{
    MessageSource, SessionEventEnvelope, SurfaceOp, TokenUsage, ToolCallSpec,
};
use crate::agent::spill::SpillStorePort;
use crate::ports::Clock;

#[derive(Default)]
pub(super) struct MemPersistence {
    rows: Mutex<BTreeMap<String, Vec<SessionEventEnvelope>>>,
    append_calls: AtomicUsize,
}

#[async_trait]
impl SessionPersistencePort for MemPersistence {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.append_calls.fetch_add(1, Ordering::SeqCst);
        let mut guard = self.rows.lock().unwrap();
        let vec = guard.entry(session_id.to_string()).or_default();
        if let Some(first) = events.first() {
            if first.seq != vec.len() as u64 {
                return Err(CoreError::Storage(format!(
                    "seq mismatch expected {} got {}",
                    vec.len(),
                    first.seq
                )));
            }
        }
        vec.extend(events.iter().cloned());
        Ok(())
    }
    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .unwrap_or_default())
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        Ok(self.rows.lock().unwrap().keys().cloned().collect())
    }
}

#[derive(Default)]
struct MemSpill {
    blobs: Mutex<BTreeMap<String, Arc<str>>>,
}

#[async_trait]
impl SpillStorePort for MemSpill {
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

pub(super) struct FailingSummarizer;
#[async_trait]
impl CompactionSummarizerPort for FailingSummarizer {
    async fn summarize(&self, _messages: &[DerivedModelMessage]) -> CoreResult<String> {
        Err(CoreError::Llm("summarizer backend unavailable".into()))
    }
}

pub(super) struct FixedClock(pub(super) i64);
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0
    }
}

#[test]
fn two_stage_compaction_prunes_tool_results_then_compacts_balanced_prefix() {
    let mut session = SessionLog::new("s-cmp-seam");
    session
        .append(
            SessionEventPayload::UserMessage {
                message_id: "u1".into(),
                content: vec![ContentBlock::Text {
                    text: "step 1 user".into(),
                }],
                source: MessageSource::User,
            },
            1,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::AssistantMessage {
                turn: 1,
                step: 1,
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "c1".into(),
                    name: "bash".into(),
                    raw_arguments: "{}".into(),
                }],
                stream: vec![],
                usage: Some(TokenUsage::default()),
                interrupted: false,
            },
            2,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::ToolResult {
                turn: 1,
                step: 1,
                call_id: "c1".into(),
                is_error: false,
                content: vec![ContentBlock::Text {
                    text: "verbose log line\n".repeat(120),
                }],
                error: None,
                meta: None,
            },
            3,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::UserMessage {
                message_id: "u2".into(),
                content: vec![ContentBlock::Text {
                    text: "recent follow-up".into(),
                }],
                source: MessageSource::User,
            },
            4,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::AssistantMessage {
                turn: 2,
                step: 1,
                content: vec![ContentBlock::Text {
                    text: "recent answer".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage::default()),
                interrupted: false,
            },
            5,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();

    let store = Arc::new(MemPersistence::default());
    let spills = Arc::new(MemSpill::default());
    let journal = SyncedSessionJournal::new(store.clone(), 0);
    let seam = CompactionSeam {
        policy: CompactionPolicy {
            max_context_tokens: 200,
            pressure_threshold_tokens: 100,
            target_tokens: 40,
            protect_recent_nodes: 2,
            stage1_inline_bytes: 128,
            ..CompactionPolicy::default()
        },
        meter: Arc::new(CharEstimateTokenMeter),
        summarizer: Arc::new(ExtractiveCompactionSummarizer),
        spills: Some(spills.clone()),
        image_authority: None,
        provider: "local".into(),
        model: "test-model".into(),
        generation_digest: "gen-1".into(),
    };

    let report = futures::executor::block_on(seam.compact_if_needed(
        &mut session,
        &journal,
        Some(2),
        10,
        false,
    ))
    .unwrap();
    assert!(report.surface_advanced);
    assert_eq!(report.stage1.spilled_tool_results, 1);
    assert!(report.stage2_outcome.is_some());
    assert!(report.tokens_after < report.stage1.tokens_before);
    let persisted = futures::executor::block_on(store.load_events("s-cmp-seam")).unwrap();
    assert_eq!(persisted.len(), session.events().len());
    assert!(open_compaction(&session).is_none());
}

#[test]
fn anchored_token_meter_signed_delta_shrinks_after_atomic_multi_block_stage1_spill() {
    let mut session = SessionLog::new("s-multi-spill");
    session
        .append(
            SessionEventPayload::UserMessage {
                message_id: "u1".into(),
                content: vec![ContentBlock::Text {
                    text: "run multi block".into(),
                }],
                source: MessageSource::User,
            },
            1,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::AssistantMessage {
                turn: 1,
                step: 1,
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "c1".into(),
                    name: "bash".into(),
                    raw_arguments: "{}".into(),
                }],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 4_000,
                    completion_tokens: 200,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                }),
                interrupted: false,
            },
            2,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::ToolResult {
                turn: 1,
                step: 1,
                call_id: "c1".into(),
                is_error: false,
                content: vec![
                    ContentBlock::Text {
                        text: "stdout line\n".repeat(120),
                    },
                    ContentBlock::Text {
                        text: "stderr line\n".repeat(120),
                    },
                ],
                error: None,
                meta: None,
            },
            3,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::AssistantMessage {
                turn: 1,
                step: 2,
                content: vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 8_000,
                    completion_tokens: 100,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                }),
                interrupted: false,
            },
            4,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();

    let meter = Arc::new(AnchoredTokenMeter::new());
    let before_surface = session.derive_messages();
    meter.record_provider_usage_for_surface(3, 8_100, &before_surface);
    let tokens_before = meter.estimate_messages(&before_surface);
    assert_eq!(tokens_before, 8_100);

    let store = Arc::new(MemPersistence::default());
    let spills = Arc::new(MemSpill::default());
    let journal = SyncedSessionJournal::new(store.clone(), 0);
    let seam = CompactionSeam {
        policy: CompactionPolicy {
            max_context_tokens: 10_000,
            pressure_threshold_tokens: 5_000,
            target_tokens: 7_500,
            protect_recent_nodes: 1,
            stage1_inline_bytes: 128,
            ..CompactionPolicy::default()
        },
        meter: meter.clone(),
        summarizer: Arc::new(ExtractiveCompactionSummarizer),
        spills: Some(spills),
        image_authority: None,
        provider: "local".into(),
        model: "test".into(),
        generation_digest: "gen-1".into(),
    };

    let report = futures::executor::block_on(seam.compact_if_needed(
        &mut session,
        &journal,
        Some(1),
        10,
        false,
    ))
    .unwrap();
    assert_eq!(
        report.stage1.spilled_tool_results, 2,
        "both oversized text blocks must spill atomically"
    );
    assert!(
        report.stage1.tokens_after < report.stage1.tokens_before,
        "signed-delta AnchoredTokenMeter must decrease after Stage-1 spill"
    );
    // Stage-1 replaced the multi-block ToolResult in a single Replace event
    // (1 ToolResult replacement event, even though 2 text blocks were spilled).
    let tool_result_replacements = session
        .iter_events()
        .filter(|e| {
            matches!(e.payload, SessionEventPayload::ToolResult { .. })
                && matches!(e.surface_op, Some(SurfaceOp::Replace { .. }))
        })
        .count();
    assert_eq!(
        tool_result_replacements, 1,
        "multi-block Stage-1 spill must emit strictly ONE replacement ToolResult event"
    );
}

#[test]
fn stage1_multi_block_spill_emits_single_surface_replace_and_single_flush() {
    let mut session = SessionLog::new("s-stage1-atomic");
    session
        .append(
            SessionEventPayload::ToolResult {
                turn: 1,
                step: 1,
                call_id: "c1".into(),
                is_error: false,
                content: vec![
                    ContentBlock::Text {
                        text: "block-a ".repeat(80),
                    },
                    ContentBlock::Text {
                        text: "block-b ".repeat(80),
                    },
                    ContentBlock::Text {
                        text: "block-c ".repeat(80),
                    },
                ],
                error: None,
                meta: None,
            },
            1,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    session
        .append(
            SessionEventPayload::UserMessage {
                message_id: "u-recent".into(),
                content: vec![ContentBlock::Text { text: "ok".into() }],
                source: MessageSource::User,
            },
            2,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();

    let store = Arc::new(MemPersistence::default());
    let spills = Arc::new(MemSpill::default());
    let journal = SyncedSessionJournal::new(store.clone(), 0);
    let seam = CompactionSeam {
        policy: CompactionPolicy {
            max_context_tokens: 10_000,
            pressure_threshold_tokens: 100,
            target_tokens: 5_000,
            protect_recent_nodes: 1,
            stage1_inline_bytes: 64,
            ..CompactionPolicy::default()
        },
        meter: Arc::new(CharEstimateTokenMeter),
        summarizer: Arc::new(ExtractiveCompactionSummarizer),
        spills: Some(spills),
        image_authority: None,
        provider: "local".into(),
        model: "test".into(),
        generation_digest: "gen-1".into(),
    };

    let events_before = session.events().len();
    let report = futures::executor::block_on(seam.compact_if_needed(
        &mut session,
        &journal,
        Some(1),
        10,
        false,
    ))
    .unwrap();
    assert_eq!(report.stage1.spilled_tool_results, 3);
    assert!(report.stage2_outcome.is_none());
    assert_eq!(session.surface().replace_generation(), 1);
    assert_eq!(session.events().len(), events_before + 1);
    assert_eq!(store.append_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn stage1_respects_per_tool_inline_byte_overrides() {
    let mut session = SessionLog::new("s-skill-inline");
    let store = Arc::new(MemPersistence::default());
    let mut ts = 1u64;
    let mut push = |payload: SessionEventPayload| {
        let ev = session
            .append(payload, ts, Some(SurfaceOp::Append), vec![], "gen-1", false)
            .unwrap();
        ts += 1;
        ev.seq
    };
    push(SessionEventPayload::SystemMessage {
        turn: 0,
        step: 0,
        content: vec![ContentBlock::Text { text: "sys".into() }],
        reset: false,
        source_id: String::new(),
    });
    push(SessionEventPayload::UserMessage {
        message_id: "u1".into(),
        content: vec![ContentBlock::Text {
            text: "load skill".into(),
        }],
        source: MessageSource::User,
    });
    push(SessionEventPayload::AssistantMessage {
        turn: 1,
        step: 1,
        content: vec![],
        tool_calls: vec![
            ToolCallSpec {
                call_id: "c-skill".into(),
                name: "skill".into(),
                raw_arguments: r#"{"name":"rust-perf"}"#.into(),
            },
            ToolCallSpec {
                call_id: "c-bash".into(),
                name: "bash".into(),
                raw_arguments: r#"{"command":"ls"}"#.into(),
            },
        ],
        usage: Some(TokenUsage::default()),
        stream: Vec::new(),
        interrupted: false,
    });
    let skill_seq = push(SessionEventPayload::ToolResult {
        turn: 1,
        step: 1,
        call_id: "c-skill".into(),
        is_error: false,
        content: vec![ContentBlock::Text {
            text: "S".repeat(512),
        }],
        error: None,
        meta: None,
    });
    let bash_seq = push(SessionEventPayload::ToolResult {
        turn: 1,
        step: 1,
        call_id: "c-bash".into(),
        is_error: false,
        content: vec![ContentBlock::Text {
            text: "B".repeat(512),
        }],
        error: None,
        meta: None,
    });
    push(SessionEventPayload::UserMessage {
        message_id: "u2".into(),
        content: vec![ContentBlock::Text {
            text: "tail".into(),
        }],
        source: MessageSource::User,
    });

    let spills = Arc::new(MemSpill::default());
    let journal = SyncedSessionJournal::new(store, 0);
    let seam = CompactionSeam {
        policy: CompactionPolicy {
            max_context_tokens: 10_000,
            pressure_threshold_tokens: 50,
            target_tokens: 5_000,
            protect_recent_nodes: 1,
            stage1_inline_bytes: 64,
            ..CompactionPolicy::default()
        }
        .with_tool_inline_limit("skill", 16_384),
        meter: Arc::new(CharEstimateTokenMeter),
        summarizer: Arc::new(ExtractiveCompactionSummarizer),
        spills: Some(spills),
        image_authority: None,
        provider: "local".into(),
        model: "test".into(),
        generation_digest: "gen-1".into(),
    };

    let report = futures::executor::block_on(seam.compact_if_needed(
        &mut session,
        &journal,
        Some(1),
        10,
        false,
    ))
    .unwrap();
    // Only `bash` spills; `skill` stays inline intact!
    assert_eq!(report.stage1.spilled_tool_results, 1);
    assert!(session.surface().nodes().contains(&skill_seq));
    assert!(!session.surface().nodes().contains(&bash_seq));
}
