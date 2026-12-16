use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

use agistack_adapters_mem::{spill_store::InMemorySpillStorage, InMemorySessionPersistence};
use agistack_core::{
    agent::{
        session::{
            ContentBlock, MessageSource, SessionEventPayload, SessionLog, SessionPersistencePort,
            SurfaceOp,
        },
        spill::SpillStorePort,
        spill_projection::{spill_tool_result, ToolResultSpillRequest},
        spill_tools::{SessionSpillTools, SpillReadAuthority},
    },
    ports::ToolHost,
    CoreError, CoreResult,
};
use async_trait::async_trait;
use futures::executor::block_on;
use serde_json::{json, Value};

struct Witness {
    session: &'static str,
    active: AtomicBool,
}

#[async_trait]
impl SpillReadAuthority for Witness {
    async fn permits(&self, session: &str, _: &str) -> CoreResult<bool> {
        Ok(self.session == session && self.active.load(Ordering::SeqCst))
    }
}

struct ObservedStore<'a> {
    inner: &'a dyn SpillStorePort,
    loads: AtomicUsize,
    revoke: Option<&'a Witness>,
    fail: bool,
}

#[async_trait]
impl SpillStorePort for ObservedStore<'_> {
    async fn save(&self, _: &str, _: &str, _: &str) -> CoreResult<()> {
        panic!("read tool must never write")
    }

    async fn load(&self, session: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        if let Some(witness) = self.revoke {
            witness.active.store(false, Ordering::SeqCst);
        }
        if self.fail {
            return Err(CoreError::Storage("private-adapter-diagnostic".into()));
        }
        self.inner.load(session, spill_id).await
    }
}

const ID: &str = "tool-0-0";
const TEXT: &str = "米[.] apples\n\u{1F9EA} second [.] match\nfinal";

fn read_args(spill_id: &str) -> String {
    json!({"spill_id":spill_id,"max_bytes":16,"max_lines":1}).to_string()
}

fn observe(store: &dyn SpillStorePort) -> ObservedStore<'_> {
    ObservedStore {
        inner: store,
        loads: AtomicUsize::new(0),
        revoke: None,
        fail: false,
    }
}

async fn durable(store: &dyn SpillStorePort) -> SessionLog {
    let mut log = SessionLog::new("bound");
    log.append(
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "call".into(),
            is_error: false,
            content: vec![
                ContentBlock::Text { text: TEXT.into() },
                ContentBlock::Text {
                    text: "a second independent text block".into(),
                },
            ],
            error: None,
            meta: None,
        },
        1,
        Some(SurfaceOp::Append),
        vec![],
        "g",
        false,
    )
    .unwrap();
    let journal = InMemorySessionPersistence::new();
    journal.append_events(log.id(), log.events()).await.unwrap();
    for (target_seq, text_block) in [(0, 0), (1, 1)] {
        assert!(spill_tool_result(
            &mut log,
            &journal,
            store,
            ToolResultSpillRequest {
                target_seq,
                text_block,
                inline_bytes: 1,
                timestamp_ms: 2,
                generation_digest: "g",
            }
        )
        .await
        .unwrap()
        .is_some());
    }
    SessionLog::from_events("bound", journal.load_events("bound").await.unwrap(), 0).unwrap()
}

#[test]
fn publishes_two_bounded_literal_tools_and_reads_both_committed_blocks() {
    block_on(async {
        let storage = InMemorySpillStorage::default();
        let store = storage.for_authorized_scope("t", "p", "a").unwrap();
        let log = durable(&store).await;
        let guard = Witness {
            session: "bound",
            active: AtomicBool::new(true),
        };
        let host = SessionSpillTools::for_authorized_session(&log, &store, &guard);
        let definitions = host.tool_definitions().unwrap();
        assert_eq!(host.list_tools(), ["spill_read", "spill_grep"]);
        for definition in definitions {
            let schema = definition.input_schema.unwrap();
            assert_eq!(schema["additionalProperties"], false);
            assert!(schema["properties"].get("session_id").is_none());
        }

        let page: Value =
            serde_json::from_str(&host.call("spill_read", &read_args(ID)).await.unwrap()).unwrap();
        assert_eq!(page["text"], "米[.] apples\n");
        assert_eq!(page["next_byte"], "米[.] apples\n".len());
        let second = host
            .call("spill_read", &read_args("tool-1-1"))
            .await
            .unwrap();
        assert!(second.contains("second"));
        let grep: Value = serde_json::from_str(
            &host
                .call(
                    "spill_grep",
                    &json!({"spill_id":ID,"pattern":"[.]","max_matches":1}).to_string(),
                )
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(grep["matches"].as_array().unwrap().len(), 1);
        assert_eq!(grep["matches"][0]["byte_offset"], 3);
        assert!(grep["matches"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("[.]"));
        assert!(grep["next_byte"].as_u64().unwrap() > 3);
        assert!(!host.can_dispatch("unrelated"));
    });
}

#[test]
fn refuses_orphans_foreign_scopes_forged_and_inherited_references_and_invalid_args() {
    block_on(async {
        let storage = InMemorySpillStorage::default();
        let store = storage.for_authorized_scope("t", "p", "a").unwrap();
        let mut log = durable(&store).await;
        let guard = Witness {
            session: "bound",
            active: AtomicBool::new(true),
        };
        store
            .save("bound", "orphan", "never projected")
            .await
            .unwrap();
        store
            .save("other", "foreign", "other session")
            .await
            .unwrap();
        let counted = observe(&store);
        let host = SessionSpillTools::for_authorized_session(&log, &counted, &guard);
        for id in ["orphan", "foreign", "not-a-spill"] {
            assert!(matches!(
                host.call("spill_read", &read_args(id)).await,
                Err(CoreError::NotFound)
            ));
        }
        let excessive = "字".repeat(100);
        for (name, args) in [
            (
                "spill_read",
                json!({"spill_id":ID,"max_bytes":16,"max_lines":1,"session_id":"other"}),
            ),
            (
                "spill_read",
                json!({"spill_id":ID,"max_bytes":4097,"max_lines":1}),
            ),
            (
                "spill_grep",
                json!({"spill_id":ID,"pattern":excessive,"max_matches":1}),
            ),
        ] {
            assert!(matches!(
                host.call(name, &args.to_string()).await,
                Err(CoreError::Tool(_))
            ));
        }
        assert_eq!(counted.loads.load(Ordering::SeqCst), 0);

        let other_scope = storage.for_authorized_scope("t", "p", "b").unwrap();
        let other_host = SessionSpillTools::for_authorized_session(&log, &other_scope, &guard);
        assert!(matches!(
            other_host.call("spill_read", &read_args(ID)).await,
            Err(CoreError::NotFound)
        ));

        let child = log.fork("child", None, 3).unwrap();
        store
            .save("child", ID, "unrelated blob with same ID")
            .await
            .unwrap();
        let child_guard = Witness {
            session: "child",
            active: AtomicBool::new(true),
        };
        let host = SessionSpillTools::for_authorized_session(&child, &counted, &child_guard);
        assert!(matches!(
            host.call("spill_read", &read_args(ID)).await,
            Err(CoreError::NotFound)
        ));

        log.append(
            SessionEventPayload::UserMessage {
                message_id: "summary".into(),
                source: MessageSource::User,
                content: vec![ContentBlock::SpillPreview {
                    spill_id: ID.into(),
                    preview: "fake".into(),
                    total_lines: 1,
                    total_bytes: 4,
                }],
            },
            4,
            Some(SurfaceOp::Replace {
                start_seq: 2,
                end_seq: 2,
                shadowed_seqs: vec![2],
            }),
            vec![2],
            "g",
            false,
        )
        .unwrap();
        let host = SessionSpillTools::for_authorized_session(&log, &counted, &guard);
        assert!(matches!(
            host.call("spill_read", &read_args(ID)).await,
            Err(CoreError::NotFound)
        ));
        assert_eq!(counted.loads.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn rechecks_authority_before_returning_and_redacts_adapter_diagnostics() {
    block_on(async {
        let storage = InMemorySpillStorage::default();
        let store = storage.for_authorized_scope("t", "p", "a").unwrap();
        let log = durable(&store).await;
        let guard = Witness {
            session: "bound",
            active: AtomicBool::new(false),
        };
        let mut observed = observe(&store);
        observed.revoke = Some(&guard);
        let host = SessionSpillTools::for_authorized_session(&log, &observed, &guard);
        assert!(matches!(
            host.call("spill_read", &read_args(ID)).await,
            Err(CoreError::NotFound)
        ));
        assert_eq!(observed.loads.load(Ordering::SeqCst), 0);
        guard.active.store(true, Ordering::SeqCst);
        assert!(matches!(
            host.call("spill_read", &read_args(ID)).await,
            Err(CoreError::NotFound)
        ));
        assert_eq!(observed.loads.load(Ordering::SeqCst), 1);

        guard.active.store(true, Ordering::SeqCst);
        let mut failing = observe(&store);
        failing.fail = true;
        let host = SessionSpillTools::for_authorized_session(&log, &failing, &guard);
        let error = host.call("spill_read", &read_args(ID)).await.unwrap_err();
        assert!(error.to_string().contains("unavailable"));
        assert!(!error.to_string().contains("private-adapter-diagnostic"));
    });
}
