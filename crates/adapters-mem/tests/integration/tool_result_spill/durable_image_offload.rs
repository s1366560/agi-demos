use std::sync::atomic::{AtomicUsize, Ordering};

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::{
    agent::{
        image_offload::{offload_session_images, ImageOffloadAuthority, ImageOffloadRequest},
        session::{
            ContentBlock, MessageSource, SessionEventEnvelope, SessionEventPayload, SessionLog,
            SessionPersistencePort, SurfaceOp,
        },
    },
    CoreError, CoreResult,
};
use async_trait::async_trait;
use futures::executor::block_on;

struct Images {
    checks: AtomicUsize,
    deny: Option<&'static str>,
}

#[async_trait]
impl ImageOffloadAuthority for Images {
    async fn permits(&self, session: &str, generation: &str, media: &str) -> CoreResult<bool> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        Ok(session == "session" && generation == "g" && self.deny != Some(media))
    }
}

struct RejectingJournal {
    offered: AtomicUsize,
}
#[async_trait]
impl SessionPersistencePort for RejectingJournal {
    async fn append_events(&self, _: &str, batch: &[SessionEventEnvelope]) -> CoreResult<()> {
        self.offered.fetch_add(batch.len(), Ordering::SeqCst);
        Err(CoreError::Storage("fixture rejects offload append".into()))
    }
    async fn load_events(&self, _: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        unreachable!()
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        unreachable!()
    }
}

fn image(id: &str) -> ContentBlock {
    ContentBlock::ImageRef {
        media_id: id.into(),
        mime_type: "image/png".into(),
        offloaded: false,
    }
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text { text: text.into() }
}

fn seed() -> SessionLog {
    let mut log = SessionLog::new("session");
    log.append(
        SessionEventPayload::UserMessage {
            message_id: "original".into(),
            source: MessageSource::User,
            content: vec![text("left"), image("one"), text("middle"), image("two")],
        },
        1,
        Some(SurfaceOp::Append),
        vec![],
        "g",
        false,
    )
    .unwrap();
    log
}

fn request(indexes: &[usize]) -> ImageOffloadRequest<'_> {
    ImageOffloadRequest {
        target_seq: 0,
        image_indexes: indexes,
        timestamp_ms: 2,
        generation_digest: "g",
    }
}

#[test]
fn persists_selective_omission_without_leaking_image_references_to_model_history() {
    block_on(async {
        let mut log = seed();
        let original = log.derive_messages();
        let journal = InMemorySessionPersistence::new();
        journal.append_events(log.id(), log.events()).await.unwrap();
        let guard = Images {
            checks: AtomicUsize::new(0),
            deny: None,
        };

        assert_eq!(
            offload_session_images(&mut log, &journal, &guard, request(&[1]))
                .await
                .unwrap(),
            Some(1)
        );
        assert_eq!(
            log.derive_messages()[0].content,
            [
                text("left"),
                image("one"),
                text("middle"),
                text("[Earlier image omitted]")
            ]
        );
        assert_eq!(
            offload_session_images(&mut log, &journal, &guard, request(&[1]))
                .await
                .unwrap(),
            None
        );
        assert_eq!(guard.checks.load(Ordering::SeqCst), 1);
        assert_eq!(
            offload_session_images(&mut log, &journal, &guard, request(&[1, 0]))
                .await
                .unwrap(),
            Some(2)
        );
        assert_eq!(guard.checks.load(Ordering::SeqCst), 2);
        let committed = journal.load_events(log.id()).await.unwrap();
        assert_eq!(committed.len(), 3);
        assert_eq!(committed[1].source_event_seqs, [0]);
        assert!(matches!(&committed[2].payload,
            SessionEventPayload::ImageOffload { target_seq: 0, image_indexes } if image_indexes == &[0]));
        let mut restored = SessionLog::from_events(log.id(), committed, 0).unwrap();
        assert_eq!(restored.derive_messages(), log.derive_messages());
        assert_eq!(
            restored.derive_messages()[0].content,
            [
                text("left"),
                text("[Earlier image omitted]"),
                text("middle"),
                text("[Earlier image omitted]")
            ]
        );
        assert_eq!(restored.transcript_events().len(), 1);
        assert_eq!(
            restored.transcript_events()[0].payload,
            seed().events()[0].payload
        );
        assert_ne!(restored.derive_messages(), original);
    });
}

#[test]
fn rejects_wrong_scope_bad_indexes_and_inactive_targets_before_writing() {
    block_on(async {
        let mut log = seed();
        let journal = RejectingJournal {
            offered: AtomicUsize::new(0),
        };
        let guard = Images {
            checks: AtomicUsize::new(0),
            deny: Some("two"),
        };
        assert!(matches!(
            offload_session_images(&mut log, &journal, &guard, request(&[0, 3])).await,
            Err(CoreError::Plan(_))
        ));
        assert!(matches!(
            offload_session_images(&mut log, &journal, &guard, request(&[1, 1])).await,
            Err(CoreError::Plan(_))
        ));
        assert_eq!(guard.checks.load(Ordering::SeqCst), 0);
        assert!(matches!(
            offload_session_images(&mut log, &journal, &guard, request(&[0, 1])).await,
            Err(CoreError::NotFound)
        ));
        assert_eq!(journal.offered.load(Ordering::SeqCst), 0);

        let mut unauthorized =
            SessionLog::from_events("unrelated", log.events().to_vec(), 0).unwrap();
        assert!(matches!(
            offload_session_images(&mut unauthorized, &journal, &guard, request(&[0])).await,
            Err(CoreError::NotFound)
        ));
        log.append(
            SessionEventPayload::UserMessage {
                message_id: "summary".into(),
                source: MessageSource::User,
                content: vec![text("summary")],
            },
            4,
            Some(SurfaceOp::Replace {
                start_seq: 0,
                end_seq: 0,
                shadowed_seqs: vec![0],
            }),
            vec![0],
            "g",
            false,
        )
        .unwrap();
        assert!(matches!(
            offload_session_images(&mut log, &journal, &guard, request(&[0])).await,
            Err(CoreError::NotFound)
        ));
        assert_eq!(journal.offered.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn rejected_commit_preserves_cached_context_and_corrupt_replay_is_rejected() {
    block_on(async {
        let mut log = seed();
        let before = log.derive_messages();
        let journal = RejectingJournal {
            offered: AtomicUsize::new(0),
        };
        let guard = Images {
            checks: AtomicUsize::new(0),
            deny: None,
        };
        assert!(
            offload_session_images(&mut log, &journal, &guard, request(&[0, 1]))
                .await
                .is_err()
        );
        assert_eq!(journal.offered.load(Ordering::SeqCst), 1);
        assert_eq!(log.derive_messages(), before);
        assert_eq!(log.events().len(), 1);

        let mut corrupt = log.events().to_vec();
        corrupt.push(SessionEventEnvelope {
            seq: 1,
            timestamp_ms: 2,
            ignorable: false,
            surface_op: None,
            source_event_seqs: vec![0],
            generation_digest: "g".into(),
            payload: SessionEventPayload::ImageOffload {
                target_seq: 0,
                image_indexes: vec![2],
            },
        });
        assert!(SessionLog::from_events("session", corrupt, 0).is_err());
    });
}
