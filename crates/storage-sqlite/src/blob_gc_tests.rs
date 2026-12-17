//! Tests for fork-safe attachment blob file GC, tenant isolation on delete,
//! path-traversal resistance, and upload-vs-delete concurrency safety.

use std::path::PathBuf;

use agistack_core::agent::projections::SessionProjectionRegistry;
use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionHeader, SessionLog,
    SessionPersistencePort, SurfaceOp, TurnEndReason,
};
use agistack_core::ports::{CoreError, ProjectionCheckpointPort};
use rusqlite::params;

use crate::SqliteStore;

fn make_header(sid: &str, tenant: &str) -> SessionHeader {
    SessionHeader {
        visibility: Default::default(),
        session_id: sid.into(),
        tenant_id: tenant.into(),
        format_version: 3,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset: None,
        title: Some(sid.into()),
        workspace_root: None,
        workspace_binding: None,
        pinned: false,
        archived: false,
        created_at_ms: 100,
        updated_at_ms: 100,
    }
}

fn make_log(sid: &str, text: &str) -> SessionLog {
    let mut log = SessionLog::new(sid);
    log.append(
        SessionEventPayload::TurnStart { turn: 1 },
        101,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();
    log.append(
        SessionEventPayload::UserMessage {
            message_id: format!("m-{sid}"),
            content: vec![ContentBlock::Text { text: text.into() }],
            source: MessageSource::User,
        },
        102,
        Some(SurfaceOp::Append),
        vec![],
        "",
        false,
    )
    .unwrap();
    log.append(
        SessionEventPayload::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Completed,
        },
        103,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();
    log
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_session_gcs_attachments_checkpoints_segments_and_unlinks_orphan_blob() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("gc.db")).unwrap();
    let sessions = store.sessions();
    let attachments = store.attachments();
    let checkpoints = store.projection_checkpoints();

    sessions
        .write_header(&make_header("s1", "tenant-a"))
        .await
        .unwrap();
    let log = make_log("s1", "blob gc test");
    sessions.append_events("s1", log.events()).await.unwrap();
    let att = attachments
        .save_bytes("s1", "note.txt", "text/plain", b"unique payload bytes", 110)
        .unwrap();
    let blob_path = PathBuf::from(&att.blob_path);
    assert!(blob_path.is_file());

    let mut reg = SessionProjectionRegistry::new();
    let cp = reg.checkpoint(&log).unwrap();
    checkpoints.save_projection_checkpoint(&cp).await.unwrap();

    // Wrong-tenant delete fails closed and preserves DB rows + disk blob.
    assert!(!sessions
        .delete_session_for_tenant("s1", "tenant-b")
        .await
        .unwrap());
    assert!(blob_path.is_file());
    assert!(checkpoints
        .load_projection_checkpoint("s1")
        .await
        .unwrap()
        .is_some());

    // Owning-tenant delete removes DB rows + checkpoint + orphan segments + disk blob.
    assert!(sessions
        .delete_session_for_tenant("s1", "tenant-a")
        .await
        .unwrap());
    assert!(!blob_path.exists(), "orphan blob file must be unlinked");
    assert!(checkpoints
        .load_projection_checkpoint("s1")
        .await
        .unwrap()
        .is_none());
    assert!(attachments.list_for_session("s1").unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_safe_blob_gc_preserves_shared_blobs_in_both_deletion_orders() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("fork_gc.db")).unwrap();
    let sessions = store.sessions();
    let attachments = store.attachments();

    // Case A: Delete child first, then parent.
    sessions
        .write_header(&make_header("pA", "default"))
        .await
        .unwrap();
    let log_a = make_log("pA", "parent A");
    sessions.append_events("pA", log_a.events()).await.unwrap();
    let att_a = attachments
        .save_bytes(
            "pA",
            "a.bin",
            "application/octet-stream",
            b"fork-bytes-A",
            200,
        )
        .unwrap();
    let blob_a = PathBuf::from(&att_a.blob_path);
    sessions
        .fork_session_zero_copy("pA", "cA", 3, 210)
        .await
        .unwrap();

    assert!(sessions.delete_session("cA").await.unwrap());
    assert!(blob_a.is_file(), "parent blob must survive child delete");
    assert_eq!(sessions.load_events("pA").await.unwrap().len(), 3);
    assert_eq!(
        attachments.read_bytes(&att_a.id).unwrap().unwrap().1,
        b"fork-bytes-A"
    );

    assert!(sessions.delete_session("pA").await.unwrap());
    assert!(
        !blob_a.exists(),
        "blob must be unlinked once both child and parent are deleted"
    );

    // Case B: Delete PARENT first, then child!
    sessions
        .write_header(&make_header("pB", "default"))
        .await
        .unwrap();
    let log_b = make_log("pB", "parent B");
    sessions.append_events("pB", log_b.events()).await.unwrap();
    let att_b = attachments
        .save_bytes(
            "pB",
            "b.bin",
            "application/octet-stream",
            b"fork-bytes-B",
            300,
        )
        .unwrap();
    let blob_b = PathBuf::from(&att_b.blob_path);
    sessions
        .fork_session_zero_copy("pB", "cB", 3, 310)
        .await
        .unwrap();
    let child_atts = attachments.list_for_session("cB").unwrap();
    assert_eq!(child_atts.len(), 1);
    assert_eq!(child_atts[0].sha256, att_b.sha256);

    assert!(sessions.delete_session("pB").await.unwrap());
    assert!(
        blob_b.is_file(),
        "forked child's blob must survive parent deletion"
    );
    assert_eq!(sessions.load_events("cB").await.unwrap().len(), 3);
    assert_eq!(
        attachments
            .read_bytes(&child_atts[0].id)
            .unwrap()
            .unwrap()
            .1,
        b"fork-bytes-B"
    );

    assert!(sessions.delete_session("cB").await.unwrap());
    assert!(
        !blob_b.exists(),
        "blob must be unlinked once surviving child is deleted"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identical_uploads_across_sessions_and_path_traversal_defense() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("dedup_traversal.db")).unwrap();
    let sessions = store.sessions();
    let attachments = store.attachments();

    // Two independent sessions upload identical bytes -> same sha256.
    sessions
        .write_header(&make_header("u1", "default"))
        .await
        .unwrap();
    sessions
        .write_header(&make_header("u2", "default"))
        .await
        .unwrap();
    let a1 = attachments
        .save_bytes("u1", "x.txt", "text/plain", b"shared-content", 10)
        .unwrap();
    let a2 = attachments
        .save_bytes("u2", "y.txt", "text/plain", b"shared-content", 11)
        .unwrap();
    assert_eq!(a1.sha256, a2.sha256);
    let shared_blob = PathBuf::from(&a1.blob_path);

    assert!(sessions.delete_session("u1").await.unwrap());
    assert!(shared_blob.is_file(), "blob must remain for u2");
    assert!(sessions.delete_session("u2").await.unwrap());
    assert!(
        !shared_blob.exists(),
        "blob must be unlinked after u2 deleted"
    );

    // Path-traversal defense: malicious sha256 in DB must NEVER unlink outside blobs_dir.
    let outside_file = dir.path().join("outside.txt");
    std::fs::write(&outside_file, b"do not delete me").unwrap();
    sessions
        .write_header(&make_header("evil", "default"))
        .await
        .unwrap();
    store
        .db
        .write_sync(|conn| {
            conn.execute(
                "INSERT INTO attachments
                    (id, session_id, filename, mime_type, byte_size, sha256, blob_path, created_at_ms)
                 VALUES ('att-evil', 'evil', 'x', 'text/plain', 10, '../outside.txt', ?1, 10)",
                params![outside_file.to_string_lossy().to_string()],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(())
        })
        .unwrap();
    assert!(sessions.delete_session("evil").await.unwrap());
    assert!(
        outside_file.is_file(),
        "path-traversal sha256 must never unlink files outside blobs_dir"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_upload_vs_session_delete_never_unlinks_surviving_blob() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("race_gc.db")).unwrap();
    let payload = b"race-window-identical-blob-payload".to_vec();

    for round in 0..20usize {
        let s_del = format!("del-{round}");
        let s_keep = format!("keep-{round}");
        let sessions = store.sessions();
        let attachments = store.attachments();
        sessions
            .write_header(&make_header(&s_del, "default"))
            .await
            .unwrap();
        sessions
            .write_header(&make_header(&s_keep, "default"))
            .await
            .unwrap();
        attachments
            .save_bytes(&s_del, "d.bin", "application/octet-stream", &payload, 1)
            .unwrap();

        let s_del_clone = s_del.clone();
        let s_keep_clone = s_keep.clone();
        let payload_clone = payload.clone();
        let sessions_task = store.sessions();
        let attachments_task = store.attachments();

        let del_handle = tokio::spawn(async move {
            sessions_task.delete_session(&s_del_clone).await.unwrap();
        });
        let upload_handle = tokio::task::spawn_blocking(move || {
            attachments_task
                .save_bytes(
                    &s_keep_clone,
                    "k.bin",
                    "application/octet-stream",
                    &payload_clone,
                    2,
                )
                .unwrap()
        });

        del_handle.await.unwrap();
        let kept = upload_handle.await.unwrap();
        let (_, bytes) = attachments
            .read_bytes(&kept.id)
            .unwrap()
            .expect("surviving attachment metadata must exist");
        assert_eq!(
            bytes, payload,
            "surviving blob corrupted/missing at round {round}"
        );
        assert!(sessions.delete_session(&s_keep).await.unwrap());
    }
}
