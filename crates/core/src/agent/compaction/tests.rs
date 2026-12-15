use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

use futures::executor::block_on;

use super::*;
use crate::agent::compaction_seam::CharEstimateTokenMeter;
use crate::agent::session::{SessionEventEnvelope, ToolCallSpec};

struct Store {
    events: Mutex<Vec<SessionEventEnvelope>>,
    fail: AtomicUsize,
    appends: AtomicUsize,
}

#[async_trait]
impl SessionPersistencePort for Store {
    async fn append_events(&self, _: &str, batch: &[SessionEventEnvelope]) -> CoreResult<()> {
        let attempt = self.appends.fetch_add(1, Ordering::SeqCst) + 1;
        let mut events = self.events.lock().unwrap();
        if attempt == self.fail.load(Ordering::SeqCst)
            || batch
                .first()
                .is_some_and(|first| first.seq != events.len() as u64)
        {
            return Err(CoreError::Storage("test storage rejected append".into()));
        }
        events.extend_from_slice(batch);
        Ok(())
    }

    async fn load_events(&self, _: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        Ok(self.events.lock().unwrap().clone())
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        Ok(vec!["scope-session".into()])
    }
}

struct Summarizer<'a> {
    store: &'a Store,
    calls: AtomicUsize,
}

#[async_trait]
impl CompactionSummarizerPort for Summarizer<'_> {
    async fn summarize(&self, messages: &[DerivedModelMessage]) -> CoreResult<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(messages.len(), 3);
        let events = self.store.load_events("scope-session").await?;
        assert!(matches!(
            events.last().unwrap().payload,
            SessionEventPayload::CompactionStart { .. }
        ));
        Ok("compact summary".into())
    }
}

fn session() -> SessionLog {
    let mut log = SessionLog::new("scope-session");
    for payload in [
        SessionEventPayload::UserMessage {
            message_id: "question".into(),
            source: MessageSource::User,
            content: vec![ContentBlock::Text {
                text: "original question".into(),
            }],
        },
        SessionEventPayload::AssistantMessage {
            turn: 1,
            step: 1,
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                name: "test_tool".into(),
                call_id: "call".into(),
                raw_arguments: "{}".into(),
            }],
            stream: vec![],
            usage: None,
            interrupted: false,
        },
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "call".into(),
            is_error: false,
            content: vec![ContentBlock::Text {
                text: "original result".into(),
            }],
            error: None,
            meta: None,
        },
    ] {
        log.append(
            payload,
            1,
            Some(SurfaceOp::Append),
            vec![],
            "generation",
            false,
        )
        .unwrap();
    }
    log
}

fn store(log: &SessionLog, fail: usize) -> Store {
    Store {
        events: Mutex::new(log.events().to_vec()),
        fail: AtomicUsize::new(fail),
        appends: AtomicUsize::new(0),
    }
}

fn request(end: u64) -> CompactionRequest<'static> {
    CompactionRequest {
        id: "compaction-1",
        start_seq: 0,
        end_seq: end,
        turn: Some(1),
        timestamp_ms: 2,
        provider: "fixture-provider",
        model: "fixture-model",
        generation_digest: "generation",
    }
}

#[test]
fn refuses_split_pair_and_rejected_start_before_summarizer() {
    block_on(async {
        let mut log = session();
        let db = store(&log, 1);
        let model = Summarizer {
            store: &db,
            calls: AtomicUsize::new(0),
        };
        assert!(compact_balanced_region(
            &mut log,
            &db,
            &model,
            &CharEstimateTokenMeter,
            request(1)
        )
        .await
        .is_err());
        assert_eq!(db.appends.load(Ordering::SeqCst), 0);
        assert!(compact_balanced_region(
            &mut log,
            &db,
            &model,
            &CharEstimateTokenMeter,
            request(2)
        )
        .await
        .is_err());
        assert_eq!(db.appends.load(Ordering::SeqCst), 1);
        assert_eq!(model.calls.load(Ordering::SeqCst), 0);
        assert_eq!(db.load_events(log.id()).await.unwrap(), log.events());
    });
}

#[test]
fn publishes_committed_summary_and_preserves_original_transcript() {
    block_on(async {
        let mut log = session();
        let db = store(&log, 0);
        let model = Summarizer {
            store: &db,
            calls: AtomicUsize::new(0),
        };
        let old = log.events().to_vec();
        let receipt =
            compact_balanced_region(&mut log, &db, &model, &CharEstimateTokenMeter, request(2))
                .await
                .unwrap();
        assert_eq!(receipt.shadowed_seqs, [0, 1, 2]);
        assert_eq!(db.appends.load(Ordering::SeqCst), 2);
        let mut replayed =
            SessionLog::from_events(log.id(), db.load_events(log.id()).await.unwrap(), 0).unwrap();
        assert!(open_compaction(&replayed).is_none());
        assert_eq!(replayed.transcript_events(), old.iter().collect::<Vec<_>>());
        let derived = replayed.derive_messages();
        assert_eq!(derived.len(), 1);
        assert_eq!(receipt.summary_seq, derived[0].seq);
        assert_eq!(
            derived[0].content,
            [ContentBlock::Text {
                text: "compact summary".into()
            }]
        );
    });
}

#[test]
fn rejected_replacement_leaves_durable_marker_and_no_partial_summary() {
    block_on(async {
        let mut log = session();
        let db = store(&log, 2);
        let model = Summarizer {
            store: &db,
            calls: AtomicUsize::new(0),
        };
        assert!(compact_balanced_region(
            &mut log,
            &db,
            &model,
            &CharEstimateTokenMeter,
            request(2)
        )
        .await
        .is_err());
        let events = db.load_events(log.id()).await.unwrap();
        assert_eq!(events, log.events());
        assert_eq!(events.len(), 4);
        let mut reopened = SessionLog::from_events(log.id(), events, 0).unwrap();
        assert_eq!(open_compaction(&reopened), Some("compaction-1"));
        assert_eq!(reopened.derive_messages().len(), 3);
        let stale = CompactionRequest {
            id: "someone-else",
            ..request(2)
        };
        assert!(close_interrupted_compaction(&mut reopened, &db, stale)
            .await
            .is_err());
        close_interrupted_compaction(&mut reopened, &db, request(2))
            .await
            .unwrap();
        assert!(open_compaction(&reopened).is_none());
        assert_eq!(reopened.derive_messages().len(), 3);
        assert_eq!(reopened.events(), db.load_events(log.id()).await.unwrap());
    });
}

struct PendingSummarizer;

#[async_trait]
impl CompactionSummarizerPort for PendingSummarizer {
    async fn summarize(&self, _: &[DerivedModelMessage]) -> CoreResult<String> {
        futures::future::pending().await
    }
}

#[test]
fn dropping_summary_attempt_keeps_original_history_and_recoverable_marker() {
    use futures::FutureExt;

    let mut log = session();
    let db = store(&log, 0);
    assert!(compact_balanced_region(
        &mut log,
        &db,
        &PendingSummarizer,
        &CharEstimateTokenMeter,
        request(2)
    )
    .now_or_never()
    .is_none());
    block_on(async {
        let events = db.load_events(log.id()).await.unwrap();
        let mut restored = SessionLog::from_events(log.id(), events, 0).unwrap();
        assert_eq!(open_compaction(&restored), Some("compaction-1"));
        assert_eq!(restored.derive_messages().len(), 3);
        let wrong = CompactionRequest {
            generation_digest: "other-generation",
            ..request(2)
        };
        assert!(close_interrupted_compaction(&mut restored, &db, wrong)
            .await
            .is_err());
        close_interrupted_compaction(&mut restored, &db, request(2))
            .await
            .unwrap();
        assert!(open_compaction(&restored).is_none());
    });
}

#[test]
fn compaction_of_a_fork_persists_only_new_events_without_rewriting_shared_history() {
    block_on(async {
        let mut parent = session();
        let mut branch = parent.fork("fork", None, 2).unwrap();
        let seeded = branch.events().to_vec();
        let db = store(&branch, 0);
        let model = Summarizer {
            store: &db,
            calls: AtomicUsize::new(0),
        };
        let parent_history = parent.events().to_vec();
        let result = compact_balanced_region(
            &mut branch,
            &db,
            &model,
            &CharEstimateTokenMeter,
            request(2),
        )
        .await
        .unwrap();
        let written = db.load_events(branch.id()).await.unwrap();
        assert_eq!(result.summary_seq, seeded.len() as u64 + 2);
        assert_eq!(&written[..seeded.len()], &seeded);
        assert_eq!(written.len(), seeded.len() + 4);
        assert_eq!(db.appends.load(Ordering::SeqCst), 2);
        assert_eq!(parent.events(), parent_history);
        assert!(std::ptr::eq(
            parent.event(0).unwrap(),
            branch.event(0).unwrap()
        ));
        assert_eq!(branch.derive_messages().len(), 1);
        assert_eq!(parent.derive_messages().len(), 3);
    });
}

#[test]
fn char_estimate_token_meter_counts_thinking_and_redacted_blocks() {
    use crate::agent::compaction_seam::{CharEstimateTokenMeter, TokenMeterPort};
    use crate::agent::session::DerivedRole;

    let meter = CharEstimateTokenMeter;
    let baseline = vec![DerivedModelMessage {
        seq: 1,
        role: DerivedRole::Assistant,
        content: vec![ContentBlock::Text {
            text: "abcd".into(),
        }],
        tool_calls: Vec::new(),
        call_id: None,
        is_error: false,
    }];
    let with_thinking = vec![DerivedModelMessage {
        seq: 1,
        role: DerivedRole::Assistant,
        content: vec![
            ContentBlock::Thinking {
                text: "x".repeat(400),
                signature: Some("sig_1".into()),
                redacted: false,
            },
            ContentBlock::Thinking {
                text: "y".repeat(200),
                signature: None,
                redacted: true,
            },
            ContentBlock::Text {
                text: "abcd".into(),
            },
        ],
        tool_calls: Vec::new(),
        call_id: None,
        is_error: false,
    }];
    let base_est = meter.estimate_messages(&baseline);
    let thinking_est = meter.estimate_messages(&with_thinking);
    assert_eq!(thinking_est - base_est, 150);
}

#[test]
fn extractive_compaction_summarizer_omits_thinking_and_redacted_blocks() {
    use crate::agent::compaction_seam::ExtractiveCompactionSummarizer;
    use crate::agent::session::DerivedRole;

    block_on(async {
        let messages = vec![DerivedModelMessage {
            seq: 2,
            role: DerivedRole::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    text: "secret internal chain of thought".into(),
                    signature: Some("sig_abc".into()),
                    redacted: false,
                },
                ContentBlock::Thinking {
                    text: "OPAQUE_CIPHERTEXT_BLOB".into(),
                    signature: None,
                    redacted: true,
                },
                ContentBlock::Text {
                    text: "Visible answer".into(),
                },
            ],
            tool_calls: Vec::new(),
            call_id: None,
            is_error: false,
        }];
        let summary = ExtractiveCompactionSummarizer
            .summarize(&messages)
            .await
            .unwrap();
        assert!(summary.contains("Visible answer"));
        assert!(!summary.contains("secret internal chain of thought"));
        assert!(!summary.contains("OPAQUE_CIPHERTEXT_BLOB"));
    });
}

#[test]
fn compact_balanced_region_uses_injected_token_meter_for_shadowed_tokens() {
    struct FixedMeter(u64);
    impl TokenMeterPort for FixedMeter {
        fn estimate_messages(&self, _messages: &[DerivedModelMessage]) -> u64 {
            self.0
        }
    }

    block_on(async {
        let mut log = session();
        let db = store(&log, 0);
        let model = Summarizer {
            store: &db,
            calls: AtomicUsize::new(0),
        };
        let meter = FixedMeter(7_777);
        compact_balanced_region(&mut log, &db, &model, &meter, request(2))
            .await
            .unwrap();
        let shadowed_tokens = log.iter_events().find_map(|e| match &e.payload {
            SessionEventPayload::CompactionSummary {
                shadowed_tokens, ..
            } => Some(*shadowed_tokens),
            _ => None,
        });
        assert_eq!(shadowed_tokens, Some(7_777));
    });
}
