use std::sync::Arc;

use agistack_adapters_mem::{spill_store::InMemorySpillStorage, InMemorySessionPersistence};
use agistack_core::agent::{
    session::{
        ContentBlock, DerivedRole, SessionEventEnvelope, SessionEventPayload, SessionLog,
        SessionPersistencePort, SurfaceOp, ToolCallSpec,
    },
    spill::{spill_read, SpillStorePort, MAX_PREVIEW_BYTES},
    spill_projection::{spill_tool_result, ToolResultSpillRequest},
};
use agistack_core::{CoreError, CoreResult};
use async_trait::async_trait;
use futures::executor::block_on;

fn seed(text: &str) -> SessionLog {
    let mut log = SessionLog::new("session");
    for payload in [
        SessionEventPayload::AssistantMessage {
            turn: 1,
            step: 1,
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "tool-id".into(),
                name: "fixture".into(),
                raw_arguments: "{}".into(),
            }],
            stream: vec![],
            usage: None,
            interrupted: false,
        },
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "tool-id".into(),
            is_error: false,
            content: vec![
                ContentBlock::Text { text: text.into() },
                ContentBlock::Text {
                    text: "small extra block".into(),
                },
            ],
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

fn request(target_seq: u64) -> ToolResultSpillRequest<'static> {
    ToolResultSpillRequest {
        target_seq,
        text_block: 0,
        inline_bytes: 20,
        timestamp_ms: 2,
        generation_digest: "generation",
    }
}

struct RejectingJournal;

#[async_trait]
impl SessionPersistencePort for RejectingJournal {
    async fn append_events(&self, _: &str, _: &[SessionEventEnvelope]) -> CoreResult<()> {
        Err(CoreError::Storage("fixture log append rejected".into()))
    }
    async fn load_events(&self, _: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        unreachable!()
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        unreachable!()
    }
}

struct RejectingSpill;

#[async_trait]
impl SpillStorePort for RejectingSpill {
    async fn save(&self, _: &str, _: &str, _: &str) -> CoreResult<()> {
        Err(CoreError::Storage("fixture blob write rejected".into()))
    }
    async fn load(&self, _: &str, _: &str) -> CoreResult<Option<Arc<str>>> {
        unreachable!()
    }
}

#[test]
fn replay_preserves_tool_pair_and_original_transcript_with_bounded_model_view() {
    block_on(async {
        let text = "完整\u{1F642}".repeat(2000);
        let mut log = seed(&text);
        let original = log.events().to_vec();
        let journal = InMemorySessionPersistence::new();
        journal.append_events(log.id(), log.events()).await.unwrap();
        let spills = InMemorySpillStorage::default()
            .for_authorized_scope("t", "p", "a")
            .unwrap();
        let receipt = spill_tool_result(&mut log, &journal, &spills, request(1))
            .await
            .unwrap()
            .unwrap();

        let events = journal.load_events(log.id()).await.unwrap();
        assert_eq!(events, log.events());
        let mut restored = SessionLog::from_events(log.id(), events, 0).unwrap();
        assert_eq!(restored.surface().nodes(), [0, receipt.replacement_seq]);
        assert_eq!(
            restored.transcript_events(),
            original.iter().collect::<Vec<_>>()
        );
        let messages = restored.derive_messages();
        assert_eq!(messages[0].tool_calls[0].call_id, "tool-id");
        assert_eq!(messages[1].role, DerivedRole::Tool);
        assert_eq!(messages[1].call_id.as_deref(), Some("tool-id"));
        assert_eq!(
            messages[1].content[1],
            ContentBlock::Text {
                text: "small extra block".into()
            }
        );
        let ContentBlock::SpillPreview {
            preview,
            spill_id,
            total_bytes,
            ..
        } = &messages[1].content[0]
        else {
            panic!("missing spill preview")
        };
        assert_eq!(spill_id, &receipt.spill_id);
        assert_eq!(*total_bytes, text.len());
        assert!(preview.len() <= MAX_PREVIEW_BYTES + 80);
        let mut joined = String::new();
        let mut offset = 0;
        loop {
            let page = spill_read(&spills, log.id(), spill_id, offset, 1024, 100)
                .await
                .unwrap();
            joined.push_str(&page.text);
            let Some(next) = page.next_byte else { break };
            offset = next;
        }
        assert_eq!(joined, text);
        assert!(
            spill_tool_result(&mut restored, &journal, &spills, request(1))
                .await
                .is_err()
        );
    });
}

#[test]
fn failures_do_not_publish_replacement_and_identical_retry_reuses_blob() {
    block_on(async {
        let text = "private result ".repeat(100);
        let mut log = seed(&text);
        let before = log.events().to_vec();
        let journal = InMemorySessionPersistence::new();
        journal.append_events(log.id(), log.events()).await.unwrap();
        let spills = InMemorySpillStorage::default()
            .for_authorized_scope("t", "p", "a")
            .unwrap();
        assert!(
            spill_tool_result(&mut log, &journal, &RejectingSpill, request(1))
                .await
                .unwrap_err()
                .to_string()
                .contains("blob write rejected")
        );
        assert_eq!(journal.load_events(log.id()).await.unwrap(), before);
        assert!(
            spill_tool_result(&mut log, &RejectingJournal, &spills, request(1))
                .await
                .unwrap_err()
                .to_string()
                .contains("log append rejected")
        );
        assert_eq!(log.events(), before);
        assert_eq!(log.surface().nodes(), [0, 1]);
        assert_eq!(
            spills
                .load(log.id(), "tool-1-0")
                .await
                .unwrap()
                .unwrap()
                .as_ref(),
            text
        );
        assert!(spill_tool_result(&mut log, &journal, &spills, request(1))
            .await
            .unwrap()
            .is_some());
    });
}

#[test]
fn small_results_do_not_create_a_blob_or_append() {
    block_on(async {
        let mut log = seed("small");
        assert!(
            spill_tool_result(&mut log, &RejectingJournal, &RejectingSpill, request(1))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(log.events().len(), 2);
    });
}

#[path = "fixture/durable_image_offload.rs"]
mod durable_image_offload;
