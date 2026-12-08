use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use agistack_adapters_device::{SqliteSessionPersistence, SqliteSpillStore};
use agistack_core::agent::{
    image_offload::{offload_session_images, ImageOffloadAuthority, ImageOffloadRequest},
    session::{
        ContentBlock, MessageSource, SessionEventEnvelope, SessionEventPayload, SessionLog,
        SessionPersistencePort, SurfaceOp, ToolCallSpec,
    },
    spill::{spill_read, SpillStorePort},
    spill_projection::{spill_tool_result, ToolResultSpillRequest},
};
use agistack_core::{CoreError, CoreResult};
use async_trait::async_trait;
use futures::executor::block_on;
use rusqlite::Connection;

struct TempDb(PathBuf);
impl TempDb {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("agistack-spill-{}.sqlite", uuid::Uuid::new_v4())))
    }
}
impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct RejectedJournal;
#[async_trait]
impl SessionPersistencePort for RejectedJournal {
    async fn append_events(&self, _: &str, _: &[SessionEventEnvelope]) -> CoreResult<()> {
        Err(CoreError::Storage("fixture rejected journal append".into()))
    }
    async fn load_events(&self, _: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        unreachable!()
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        unreachable!()
    }
}

fn initial_session(text: &str) -> SessionLog {
    let mut log = SessionLog::new("s");
    let tool_call = SessionEventPayload::AssistantMessage {
        turn: 1,
        step: 1,
        content: vec![],
        tool_calls: vec![ToolCallSpec {
            call_id: "call-id".into(),
            name: "fixture".into(),
            raw_arguments: "{}".into(),
        }],
        stream: vec![],
        usage: None,
        interrupted: false,
    };
    let result = SessionEventPayload::ToolResult {
        turn: 1,
        step: 1,
        call_id: "call-id".into(),
        is_error: false,
        content: vec![ContentBlock::Text { text: text.into() }],
        error: None,
        meta: None,
    };
    for payload in [tool_call, result] {
        log.append(
            payload,
            0,
            Some(SurfaceOp::Append),
            vec![],
            "generation",
            false,
        )
        .unwrap();
    }
    log
}

#[test]
fn full_quota_retry_survives_reopening_both_files_without_second_charge() {
    block_on(async {
        let blobs = TempDb::new();
        let journal = TempDb::new();
        let text = "原文🧪\n".repeat(520);
        let mut log = initial_session(&text);
        let original = log.events().to_vec();
        let request = ToolResultSpillRequest {
            target_seq: 1,
            text_block: 0,
            inline_bytes: 12,
            timestamp_ms: 1,
            generation_digest: "generation",
        };
        {
            let admin = Connection::open(&blobs.0).unwrap();
            admin.pragma_update(None, "user_version", 30).unwrap();
            let spills =
                SqliteSpillStore::open_for_authorized_scope(&blobs.0, "t", "p", "a", text.len())
                    .unwrap();
            let store = SqliteSessionPersistence::open(&journal.0).unwrap();
            store.append_events("s", &original).await.unwrap();
            let rejected = spill_tool_result(&mut log, &RejectedJournal, &spills, request)
                .await
                .unwrap_err();
            assert!(rejected
                .to_string()
                .contains("fixture rejected journal append"));
            assert_eq!(log.events(), original);
        }

        let spills =
            SqliteSpillStore::open_for_authorized_scope(&blobs.0, "t", "p", "a", text.len())
                .unwrap();
        let store = SqliteSessionPersistence::open(&journal.0).unwrap();
        let mut restored =
            SessionLog::from_events("s", store.load_events("s").await.unwrap(), 0).unwrap();
        assert_eq!(
            restored.derive_messages()[1].content,
            [ContentBlock::Text { text: text.clone() }]
        );
        assert!(spills
            .save("s", "new-id", "x")
            .await
            .unwrap_err()
            .to_string()
            .contains("quota"));
        let receipt = spill_tool_result(&mut restored, &store, &spills, request)
            .await
            .unwrap()
            .unwrap();
        let events = store.load_events("s").await.unwrap();
        assert_eq!(events.len(), original.len() + 1);
        let mut final_log = SessionLog::from_events("s", events, 0).unwrap();
        assert_eq!(
            final_log.transcript_events(),
            original.iter().collect::<Vec<_>>()
        );
        let current = final_log.derive_messages();
        assert_eq!(current[1].call_id.as_deref(), Some("call-id"));
        assert!(
            matches!(&current[1].content[0], ContentBlock::SpillPreview {spill_id, ..} if spill_id == &receipt.spill_id)
        );
        let mut joined = String::new();
        let mut cursor = 0;
        loop {
            let page = spill_read(&spills, "s", &receipt.spill_id, cursor, 255, 20)
                .await
                .unwrap();
            joined.push_str(&page.text);
            let Some(next) = page.next_byte else { break };
            cursor = next;
        }
        assert_eq!(joined, text);
        let admin = Connection::open(&blobs.0).unwrap();
        let usage: (i64, i64) = admin
            .query_row(
                "SELECT count(*), sum(length(content)) FROM agistack_spill_v1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(usage, (1, text.len() as i64));
        let version: i64 = admin
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 30);
    });
}

#[test]
fn separate_connections_enforce_one_quota_winner_and_scoped_reads() {
    let file = TempDb::new();
    let a = SqliteSpillStore::open_for_authorized_scope(&file.0, "t", "p", "a", 4).unwrap();
    let b = SqliteSpillStore::open_for_authorized_scope(&file.0, "t", "p", "a", 4).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let run = |store: SqliteSpillStore, id, barrier: Arc<Barrier>| {
        thread::spawn(move || {
            barrier.wait();
            (id, block_on(store.save("s", id, "abcd")))
        })
    };
    let ta = run(a, "one", barrier.clone());
    let tb = run(b, "two", barrier);
    let (a, ar) = ta.join().unwrap();
    let (b, br) = tb.join().unwrap();
    let (winner, loser) = match (ar, br) {
        (Ok(()), Err(loser)) => (a, loser),
        (Err(loser), Ok(())) => (b, loser),
        other => panic!("expected one quota winner: {other:?}"),
    };
    assert!(loser.to_string().contains("scope quota exhausted"));
    block_on(async {
        let original =
            SqliteSpillStore::open_for_authorized_scope(&file.0, "t", "p", "a", 4).unwrap();
        assert_eq!(
            original.load("s", winner).await.unwrap().unwrap().as_ref(),
            "abcd"
        );
        assert!(original.save("s", winner, "efgh").await.is_err());
        for (t, p, a) in [
            ("other", "p", "a"),
            ("t", "other", "a"),
            ("t", "p", "other"),
        ] {
            let other = SqliteSpillStore::open_for_authorized_scope(&file.0, t, p, a, 4).unwrap();
            assert!(other.load("s", winner).await.unwrap().is_none());
            other.save("s", winner, "efgh").await.unwrap();
        }
        assert!(original
            .load("other-session", winner)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            original.load("s", winner).await.unwrap().unwrap().as_ref(),
            "abcd"
        );
    });
}

struct FixtureImageAuthority;
#[async_trait]
impl ImageOffloadAuthority for FixtureImageAuthority {
    async fn permits(&self, session: &str, generation: &str, media: &str) -> CoreResult<bool> {
        Ok((session, generation, media) == ("image-session", "fixture", "private-image"))
    }
}

#[test]
fn image_offload_keeps_the_audit_image_but_omits_it_after_sqlite_reopen() {
    block_on(async {
        let file = TempDb::new();
        let image = ContentBlock::ImageRef {
            media_id: "private-image".into(),
            mime_type: "image/png".into(),
            offloaded: false,
        };
        let mut log = SessionLog::new("image-session");
        let original = log
            .append(
                SessionEventPayload::UserMessage {
                    message_id: "image-message".into(),
                    source: MessageSource::User,
                    content: vec![image.clone()],
                },
                1,
                Some(SurfaceOp::Append),
                vec![],
                "fixture",
                false,
            )
            .unwrap();
        {
            let store = SqliteSessionPersistence::open(&file.0).unwrap();
            store
                .append_events(log.id(), std::slice::from_ref(&original))
                .await
                .unwrap();
            let receipt = offload_session_images(
                &mut log,
                &store,
                &FixtureImageAuthority,
                ImageOffloadRequest {
                    target_seq: 0,
                    image_indexes: &[0],
                    timestamp_ms: 2,
                    generation_digest: "fixture",
                },
            )
            .await
            .unwrap();
            assert_eq!(receipt, Some(1));
        }
        let store = SqliteSessionPersistence::open(&file.0).unwrap();
        let persisted = store.load_events("image-session").await.unwrap();
        assert_eq!(persisted.len(), 2);
        assert_eq!(persisted[0], original);
        let mut restored = SessionLog::from_events("image-session", persisted, 0).unwrap();
        assert_eq!(restored.transcript_events(), [&original]);
        assert_eq!(
            restored.derive_messages()[0].content,
            [ContentBlock::Text {
                text: "[Earlier image omitted]".into()
            }]
        );
    });
}
