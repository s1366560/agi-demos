//! Unit tests for atomic tenant-fenced SQLite session mutations in
//! [`crate::session_store_tenant`].

use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionHeader, SessionLog, SessionMetaUpdate,
    SessionPersistencePort, SurfaceOp, TurnEndReason,
};

use crate::SqliteStore;

fn make_header(sid: &str, tenant: &str, title: Option<&str>, ws: Option<&str>) -> SessionHeader {
    SessionHeader {
        visibility: Default::default(),
        session_id: sid.into(),
        tenant_id: tenant.into(),
        format_version: 3,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset: None,
        title: title.map(str::to_string),
        workspace_root: ws.map(str::to_string),
        workspace_binding: None,
        pinned: false,
        archived: false,
        created_at_ms: 1000,
        updated_at_ms: 1000,
    }
}

fn make_user_log(sid: &str, text: &str) -> SessionLog {
    let mut log = SessionLog::new(sid);
    log.append(
        SessionEventPayload::UserMessage {
            message_id: "m1".into(),
            content: vec![ContentBlock::Text { text: text.into() }],
            source: MessageSource::User,
        },
        2000,
        Some(SurfaceOp::Append),
        vec![],
        "g1",
        false,
    )
    .unwrap();
    log
}

fn make_closed_turn_log(sid: &str, text: &str) -> SessionLog {
    let mut log = SessionLog::new(sid);
    log.append(
        SessionEventPayload::TurnStart { turn: 1 },
        2000,
        None,
        vec![],
        "g1",
        false,
    )
    .unwrap();
    log.append(
        SessionEventPayload::UserMessage {
            message_id: "m1".into(),
            content: vec![ContentBlock::Text { text: text.into() }],
            source: MessageSource::User,
        },
        2001,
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
        2002,
        None,
        vec![],
        "g1",
        false,
    )
    .unwrap();
    log
}

#[test]
fn append_events_for_tenant_fails_closed_on_deleted_and_reclaimed_sessions() {
    futures::executor::block_on(async {
        let store = SqliteStore::open_in_memory().unwrap();
        let sessions = store.sessions();

        // 1. Deleted session must NEVER resurrect as 'default' and must write ZERO rows.
        let hdr_a = make_header("sess-del", "tenant-a", Some("Alpha"), Some("/ws/a"));
        assert!(sessions.create_header_if_absent(&hdr_a).await.unwrap());
        assert!(sessions
            .delete_session_for_tenant("sess-del", "tenant-a")
            .await
            .unwrap());

        let log_a = make_user_log("sess-del", "SECRET_DELETED_CANARY");
        let err = sessions
            .append_events_for_tenant("sess-del", "tenant-a", log_a.events())
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no longer exists"),
            "unexpected error: {err}"
        );

        assert!(SessionPersistencePort::read_header(&sessions, "sess-del")
            .await
            .unwrap()
            .is_none());
        {
            let conn = sessions.conn().lock().unwrap();
            for table in [
                "session_headers",
                "session_segments",
                "session_segment_paths",
                "segment_events",
                "session_events_fts",
            ] {
                let count: i64 = conn
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap();
                assert_eq!(
                    count, 0,
                    "table {table} must have 0 rows after failed append"
                );
            }
        }

        // 2. Reclaimed session (owned by tenant-b) must reject tenant-a's append with ZERO injection.
        let hdr_b = make_header("sess-del", "tenant-b", Some("Beta"), Some("/ws/b"));
        assert!(sessions.create_header_if_absent(&hdr_b).await.unwrap());
        let err_reclaim = sessions
            .append_events_for_tenant("sess-del", "tenant-a", log_a.events())
            .await
            .unwrap_err();
        assert!(
            err_reclaim.to_string().contains("tenant ownership changed"),
            "unexpected error: {err_reclaim}"
        );
        assert!(sessions.load_events("sess-del").await.unwrap().is_empty());
        assert!(sessions
            .search_sessions("SECRET_DELETED_CANARY", 10)
            .unwrap()
            .is_empty());

        // 3. Matching tenant-b append succeeds cleanly.
        let log_b = make_user_log("sess-del", "BETA_LEGIT_MSG");
        sessions
            .append_events_for_tenant("sess-del", "tenant-b", log_b.events())
            .await
            .unwrap();
        assert_eq!(sessions.load_events("sess-del").await.unwrap().len(), 1);
        let hits_b = sessions
            .search_sessions_for_tenant("BETA_LEGIT_MSG", "tenant-b", 10)
            .unwrap();
        assert_eq!(hits_b.len(), 1);
        assert!(sessions
            .search_sessions_for_tenant("BETA_LEGIT_MSG", "default", 10)
            .unwrap()
            .is_empty());
    });
}

#[test]
fn update_meta_and_rename_for_tenant_never_resurrect_or_clobber_other_tenant() {
    futures::executor::block_on(async {
        let store = SqliteStore::open_in_memory().unwrap();
        let sessions = store.sessions();

        let meta_a = SessionMetaUpdate {
            title: Some("A_SECRET_TITLE".into()),
            workspace_root: Some("/ws/secret-a".into()),
            pinned: Some(true),
            archived: None,
        };

        // 1. Missing/deleted session -> Ok(false) and ZERO 'default' resurrection.
        assert!(!sessions
            .update_session_meta_for_tenant("missing-sess", "tenant-a", &meta_a, 2000)
            .await
            .unwrap());
        assert!(!sessions
            .update_session_meta("missing-sess", &meta_a, 2000)
            .await
            .unwrap());
        assert!(!sessions
            .rename_session_for_tenant("missing-sess", "tenant-a", "Ghost Title", 2000)
            .await
            .unwrap());
        assert!(sessions.list_session_headers().await.unwrap().is_empty());

        // 2. Reclaimed by tenant-b -> tenant-a writes return Ok(false) with ZERO clobber.
        let hdr_b = make_header("sess-owned-b", "tenant-b", Some("B Title"), Some("/ws/b"));
        assert!(sessions.create_header_if_absent(&hdr_b).await.unwrap());

        assert!(!sessions
            .update_session_meta_for_tenant("sess-owned-b", "tenant-a", &meta_a, 2100)
            .await
            .unwrap());
        assert!(!sessions
            .rename_session_for_tenant("sess-owned-b", "tenant-a", "Clobbered", 2100)
            .await
            .unwrap());
        let persisted = SessionPersistencePort::read_header(&sessions, "sess-owned-b")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(persisted, hdr_b);

        // 3. Tenant B updates succeed and archiving automatically unpins.
        assert!(sessions
            .update_session_meta_for_tenant(
                "sess-owned-b",
                "tenant-b",
                &SessionMetaUpdate {
                    title: Some("B Updated".into()),
                    workspace_root: None,
                    pinned: Some(true),
                    archived: None,
                },
                2200,
            )
            .await
            .unwrap());
        assert!(sessions
            .update_session_meta_for_tenant(
                "sess-owned-b",
                "tenant-b",
                &SessionMetaUpdate {
                    title: None,
                    workspace_root: None,
                    pinned: None,
                    archived: Some(true),
                },
                2300,
            )
            .await
            .unwrap());
        let updated = SessionPersistencePort::read_header(&sessions, "sess-owned-b")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.title.as_deref(), Some("B Updated"));
        assert!(updated.archived);
        assert!(!updated.pinned);
        assert!(sessions
            .rename_session_for_tenant("sess-owned-b", "tenant-b", "B Renamed", 2400)
            .await
            .unwrap());
        let renamed = SessionPersistencePort::read_header(&sessions, "sess-owned-b")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.title.as_deref(), Some("B Renamed"));
    });
}

#[test]
fn delete_session_for_tenant_protects_reclaimed_session_and_deletes_matching_owner() {
    futures::executor::block_on(async {
        let store = SqliteStore::open_in_memory().unwrap();
        let sessions = store.sessions();
        let attachments = store.attachments();
        let state = store.state();

        let hdr_b = make_header("sess-b", "tenant-b", Some("Beta"), Some("/ws/b"));
        assert!(sessions.create_header_if_absent(&hdr_b).await.unwrap());
        let log_b = make_user_log("sess-b", "BETA_PROTECTED_EVENT");
        sessions
            .append_events_for_tenant("sess-b", "tenant-b", log_b.events())
            .await
            .unwrap();
        attachments
            .save_bytes("sess-b", "note.txt", "text/plain", b"beta payload", 2000)
            .unwrap();
        state
            .insert_audit_event(&crate::StoredAuditRow {
                id: "aud-b-1".into(),
                kind: "memory_distill".into(),
                session_id: Some("sess-b".into()),
                agent_id: "memory-distiller".into(),
                tool_name: "skip_distillation".into(),
                verdict: "skipped".into(),
                rationale: "BETA_SECRET_AUDIT".into(),
                latency_ms: 5,
                payload_json: "{}".into(),
                created_at_ms: 2001,
            })
            .unwrap();
        state
            .insert_audit_event(&crate::StoredAuditRow {
                id: "aud-sibling".into(),
                kind: "memory_distill".into(),
                session_id: Some("sess-other".into()),
                agent_id: "memory-distiller".into(),
                tool_name: "skip_distillation".into(),
                verdict: "skipped".into(),
                rationale: "SIBLING_KEEP".into(),
                latency_ms: 5,
                payload_json: "{}".into(),
                created_at_ms: 2002,
            })
            .unwrap();
        state
            .insert_audit_event(&crate::StoredAuditRow {
                id: "aud-global".into(),
                kind: "model_route".into(),
                session_id: None,
                agent_id: "auto_broker".into(),
                tool_name: "route_request".into(),
                verdict: "primary".into(),
                rationale: "GLOBAL_KEEP".into(),
                latency_ms: 1,
                payload_json: "{}".into(),
                created_at_ms: 2003,
            })
            .unwrap();

        // Tenant A trying to delete Tenant B's session must return Ok(false) and delete NOTHING.
        assert!(!sessions
            .delete_session_for_tenant("sess-b", "tenant-a")
            .await
            .unwrap());
        assert!(SessionPersistencePort::read_header(&sessions, "sess-b")
            .await
            .unwrap()
            .is_some());
        assert_eq!(sessions.load_events("sess-b").await.unwrap().len(), 1);
        assert_eq!(attachments.list_for_session("sess-b").unwrap().len(), 1);
        assert_eq!(
            state
                .load_audit_events(None, Some("sess-b"), 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            sessions
                .search_sessions_for_tenant("BETA_PROTECTED_EVENT", "tenant-b", 10)
                .unwrap()
                .len(),
            1
        );

        // Tenant B deleting its own session succeeds and cleans up events, FTS5, attachments, audit_events, and segments.
        assert!(sessions
            .delete_session_for_tenant("sess-b", "tenant-b")
            .await
            .unwrap());
        assert!(!sessions
            .delete_session_for_tenant("sess-b", "tenant-b")
            .await
            .unwrap());
        assert!(SessionPersistencePort::read_header(&sessions, "sess-b")
            .await
            .unwrap()
            .is_none());
        assert!(sessions.load_events("sess-b").await.unwrap().is_empty());
        assert!(attachments.list_for_session("sess-b").unwrap().is_empty());
        assert!(state
            .load_audit_events(None, Some("sess-b"), 10)
            .unwrap()
            .is_empty());
        assert_eq!(
            state
                .load_audit_events(None, Some("sess-other"), 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            state
                .load_audit_events(Some("model_route"), None, 10)
                .unwrap()
                .len(),
            1
        );
        assert!(sessions
            .search_sessions("BETA_PROTECTED_EVENT", 10)
            .unwrap()
            .is_empty());
    });
}

#[test]
fn fork_session_zero_copy_for_tenant_fences_deleted_reclaimed_truncated_and_duplicate_children() {
    futures::executor::block_on(async {
        let store = SqliteStore::open_in_memory().unwrap();
        let sessions = store.sessions();

        // 1. Deleted parent -> fails closed with zero rows committed anywhere.
        let hdr_a = make_header("parent-1", "tenant-a", Some("Alpha"), Some("/ws/a"));
        assert!(sessions.create_header_if_absent(&hdr_a).await.unwrap());
        let log_a = make_closed_turn_log("parent-1", "ALPHA_SECRET");
        sessions
            .append_events_for_tenant("parent-1", "tenant-a", log_a.events())
            .await
            .unwrap();
        assert!(sessions
            .delete_session_for_tenant("parent-1", "tenant-a")
            .await
            .unwrap());

        let err_del = sessions
            .fork_session_zero_copy_for_tenant("parent-1", "tenant-a", "child-ghost", 3, 3000)
            .await
            .unwrap_err();
        assert!(
            err_del.to_string().contains("no longer exists"),
            "unexpected deleted-parent error: {err_del}"
        );
        {
            let conn = sessions.conn().lock().unwrap();
            for table in [
                "session_headers",
                "session_segments",
                "session_segment_paths",
                "segment_events",
            ] {
                let count: i64 = conn
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap();
                assert_eq!(count, 0, "table {table} must have 0 rows after failed fork");
            }
        }

        // 2. Cross-tenant reclaimed parent -> fails closed with ZERO child rows in Tenant B.
        let hdr_b = make_header("parent-1", "tenant-b", Some("Beta"), Some("/ws/b"));
        assert!(sessions.create_header_if_absent(&hdr_b).await.unwrap());
        let log_b = make_closed_turn_log("parent-1", "BETA_SECRET");
        sessions
            .append_events_for_tenant("parent-1", "tenant-b", log_b.events())
            .await
            .unwrap();

        let err_reclaim = sessions
            .fork_session_zero_copy_for_tenant("parent-1", "tenant-a", "child-hijack", 3, 3100)
            .await
            .unwrap_err();
        assert!(
            err_reclaim.to_string().contains("tenant ownership changed"),
            "unexpected reclaimed-parent error: {err_reclaim}"
        );
        assert!(
            SessionPersistencePort::read_header(&sessions, "child-hijack")
                .await
                .unwrap()
                .is_none(),
            "hijacked child must NEVER be committed under tenant-b"
        );
        assert_eq!(sessions.list_session_headers().await.unwrap().len(), 1);

        // 3. Same-tenant insufficient events (e.g., deleted + recreated empty) -> rejects corrupted header.
        let err_short = sessions
            .fork_session_zero_copy_for_tenant("parent-1", "tenant-b", "child-corrupt", 98, 3150)
            .await
            .unwrap_err();
        assert!(
            err_short.to_string().contains("no longer has"),
            "unexpected truncated-parent error: {err_short}"
        );
        assert!(
            SessionPersistencePort::read_header(&sessions, "child-corrupt")
                .await
                .unwrap()
                .is_none()
        );

        // 4. Owning tenant-b fork succeeds atomically with shared segments and preserved metadata.
        assert!(sessions
            .fork_session_zero_copy_for_tenant("parent-1", "tenant-b", "child-b-1", 3, 3200)
            .await
            .unwrap());
        let child_hdr = SessionPersistencePort::read_header(&sessions, "child-b-1")
            .await
            .unwrap()
            .expect("child header must exist");
        assert_eq!(child_hdr.tenant_id, "tenant-b");
        assert_eq!(child_hdr.parent_session_id.as_deref(), Some("parent-1"));
        assert_eq!(child_hdr.inherited_event_count, 3);
        assert_eq!(child_hdr.workspace_root.as_deref(), Some("/ws/b"));
        assert_eq!(sessions.load_events("child-b-1").await.unwrap().len(), 3);

        // 5. Duplicate child_session_id -> fails with "already exists" without clobbering existing child.
        let err_dup = sessions
            .fork_session_zero_copy_for_tenant("parent-1", "tenant-b", "child-b-1", 2, 3300)
            .await
            .unwrap_err();
        assert!(
            err_dup.to_string().contains("already exists"),
            "unexpected duplicate-child error: {err_dup}"
        );
        let unchanged = SessionPersistencePort::read_header(&sessions, "child-b-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.inherited_event_count, 3);
        assert_eq!(unchanged.created_at_ms, 3200);
    });
}

#[test]
fn state_store_tenant_fenced_writes_reject_deleted_and_reclaimed_sessions() {
    futures::executor::block_on(async {
        let store = SqliteStore::open_in_memory().unwrap();
        let sessions = store.sessions();
        let state = store.state();

        let hdr_a = make_header("sess-state", "tenant-a", Some("Alpha"), None);
        let hdr_keep = make_header("sess-keep", "tenant-a", Some("Keep"), None);
        assert!(sessions.create_header_if_absent(&hdr_a).await.unwrap());
        assert!(sessions.create_header_if_absent(&hdr_keep).await.unwrap());

        let plan_a = crate::StoredPlanRow {
            session_id: "sess-state".into(),
            mode: "plan".into(),
            version: 1,
            title: Some("Alpha Plan".into()),
            content_markdown: Some("steps".into()),
            status: Some("pending_approval".into()),
            updated_at_ms: 1000,
        };
        let plan_keep = crate::StoredPlanRow {
            session_id: "sess-keep".into(),
            ..plan_a.clone()
        };
        let deliv_a = crate::StoredDeliverableRow {
            id: "deliv-1".into(),
            session_id: "sess-state".into(),
            title: "Alpha Deliv".into(),
            kind: "markdown".into(),
            content: "body".into(),
            path: None,
            created_at_ms: 1000,
        };
        let goal_a = crate::StoredGoalRow {
            session_id: "sess-state".into(),
            title: "Alpha Goal".into(),
            criteria_json: r#"["ok"]"#.into(),
            updated_at_ms: 1000,
        };

        // Matching owner succeeds across all 4 tables.
        assert!(state.save_plan_for_tenant(&plan_a, "tenant-a").unwrap());
        assert!(state.save_plan_for_tenant(&plan_keep, "tenant-a").unwrap());
        assert!(state
            .save_todos_for_tenant("sess-state", "tenant-a", r#"[{"id":"1"}]"#, 1000)
            .unwrap());
        assert!(state
            .insert_deliverable_for_tenant(&deliv_a, "tenant-a")
            .unwrap());
        assert!(state.save_goal_for_tenant(&goal_a, "tenant-a").unwrap());

        // Explicit deletes remove target session rows without touching sibling session.
        state.delete_plan("sess-state").unwrap();
        state.delete_todos("sess-state").unwrap();
        state.delete_deliverables("sess-state").unwrap();
        state.delete_goal("sess-state").unwrap();
        assert_eq!(state.load_plans().unwrap().len(), 1);
        assert_eq!(state.load_plans().unwrap()[0].session_id, "sess-keep");
        assert!(state.load_todos().unwrap().is_empty());
        assert!(state.load_deliverables().unwrap().is_empty());
        assert!(state.load_goals().unwrap().is_empty());

        // Delete session -> tenant-fenced writes return Ok(false) with ZERO ghost rows.
        assert!(sessions
            .delete_session_for_tenant("sess-state", "tenant-a")
            .await
            .unwrap());
        assert!(!state.save_plan_for_tenant(&plan_a, "tenant-a").unwrap());
        assert!(!state
            .save_todos_for_tenant("sess-state", "tenant-a", r#"[{"id":"1"}]"#, 2000)
            .unwrap());
        assert!(!state
            .insert_deliverable_for_tenant(&deliv_a, "tenant-a")
            .unwrap());
        assert!(!state.save_goal_for_tenant(&goal_a, "tenant-a").unwrap());
        assert_eq!(state.load_plans().unwrap().len(), 1);
        assert!(state.load_todos().unwrap().is_empty());
        assert!(state.load_deliverables().unwrap().is_empty());
        assert!(state.load_goals().unwrap().is_empty());

        // Reclaim by tenant-b -> tenant-a writes STILL return Ok(false) with ZERO rows written.
        let hdr_b = make_header("sess-state", "tenant-b", Some("Beta"), None);
        assert!(sessions.create_header_if_absent(&hdr_b).await.unwrap());
        assert!(!state.save_plan_for_tenant(&plan_a, "tenant-a").unwrap());
        assert!(!state
            .save_todos_for_tenant("sess-state", "tenant-a", r#"[{"id":"1"}]"#, 3000)
            .unwrap());
        assert!(!state
            .insert_deliverable_for_tenant(&deliv_a, "tenant-a")
            .unwrap());
        assert!(!state.save_goal_for_tenant(&goal_a, "tenant-a").unwrap());
        assert_eq!(state.load_plans().unwrap().len(), 1);
        assert!(state.load_todos().unwrap().is_empty());
        assert!(state.load_deliverables().unwrap().is_empty());
        assert!(state.load_goals().unwrap().is_empty());
    });
}

#[test]
fn private_header_is_immutable_inherited_and_filtered_before_limit() {
    futures::executor::block_on(async {
        let store = SqliteStore::open_in_memory().unwrap();
        let sessions = store.sessions();
        let mut h = make_header("opaque", "t", None, None);
        h.visibility = agistack_core::agent::session::SessionVisibility::PluginPrivate {
            plugin_id: "p".into(),
            user_id: "u".into(),
        };
        assert!(sessions.create_header_if_absent(&h).await.unwrap());
        sessions
            .write_header(&make_header("opaque", "t", None, None))
            .await
            .unwrap();
        sessions.fork_session("opaque", "fork", 0, 1).unwrap();
        assert_eq!(
            sessions.read_header("fork").unwrap().unwrap().visibility,
            h.visibility
        );
        sessions
            .write_header(&make_header("delegated-v1-public", "t", None, None))
            .await
            .unwrap();
        for id in ["opaque", "fork", "delegated-v1-public"] {
            sessions
                .append_events_for_tenant(id, "t", make_user_log(id, "visibilitytest").events())
                .await
                .unwrap();
        }
        assert_eq!(
            sessions.list_session_ids().await.unwrap(),
            ["delegated-v1-public"]
        );
        assert_eq!(
            sessions
                .search_sessions_for_tenant("visibilitytest", "t", 1)
                .unwrap()[0]
                .session_id,
            "delegated-v1-public"
        );
        assert_eq!(
            sessions
                .search_sessions("visibilitytest", 10)
                .unwrap()
                .len(),
            1
        );
    });
}

#[tokio::test]
async fn workspace_binding_survives_reopen_and_zero_copy_fork_without_rebinding_legacy_sessions() {
    use agistack_core::agent::session::{SessionWorkspaceBinding, SessionWorkspaceFolder};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("bindings.db");
    let binding = SessionWorkspaceBinding {
        workspace_id: "project".into(),
        revision: 7,
        folders: ["/worktrees/frontend", "/projects/backend"]
            .map(|path| SessionWorkspaceFolder {
                source_root: path.into(),
                path: path.into(),
                branch: None,
                head: None,
            })
            .to_vec(),
    };
    {
        let sessions = SqliteStore::open(&db).unwrap().sessions();
        let mut header = make_header("bound", "default", None, Some("/worktrees/frontend"));
        header.workspace_binding = Some(binding.clone());
        assert!(sessions.create_header_if_absent(&header).await.unwrap());
        let redirect = SessionMetaUpdate {
            workspace_root: Some("/other".into()),
            title: None,
            pinned: None,
            archived: None,
        };
        assert!(!sessions
            .update_session_meta("bound", &redirect, 1001)
            .await
            .unwrap());
        assert!(!sessions
            .update_session_meta_for_tenant("bound", "default", &redirect, 1002)
            .await
            .unwrap());
        let events = make_closed_turn_log("bound", "hello");
        sessions
            .append_events("bound", events.events())
            .await
            .unwrap();
        sessions.fork_session("bound", "child", 3, 5000).unwrap();
        sessions
            .write_header(&make_header("legacy", "default", None, None))
            .await
            .unwrap();
    }
    let sessions = SqliteStore::open(&db).unwrap().sessions();
    assert_eq!(
        sessions
            .read_header("legacy")
            .unwrap()
            .unwrap()
            .workspace_binding,
        None
    );
    assert_eq!(
        sessions
            .read_header("bound")
            .unwrap()
            .unwrap()
            .workspace_binding
            .as_ref(),
        Some(&binding)
    );
    let child = sessions
        .list_session_headers()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.session_id == "child")
        .unwrap();
    assert_eq!(child.workspace_binding, Some(binding));
    sessions
        .conn()
        .lock()
        .unwrap()
        .execute(
            "UPDATE session_headers SET workspace_binding='invalid' WHERE session_id='bound'",
            [],
        )
        .unwrap();
    assert!(sessions.read_header("bound").is_err());
}

#[test]
fn two_connections_cannot_commit_different_successors_at_one_tail() {
    use futures::executor::block_on;
    use std::sync::{Arc, Barrier};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let first = SqliteStore::open(&path).unwrap().sessions();
    let second = SqliteStore::open(&path).unwrap().sessions();
    let sid = "claim";
    let owner = "tenant-a";
    let header = make_header(sid, owner, None, None);
    assert!(block_on(first.create_header_if_absent(&header)).unwrap());
    let barrier = Arc::new(Barrier::new(2));
    let writers = [(first, "a"), (second, "b")].map(|(store, text)| {
        let ready = barrier.clone();
        std::thread::spawn(move || {
            let log = make_closed_turn_log(sid, text);
            ready.wait();
            block_on(store.append_events_for_tenant(sid, owner, log.events()))
        })
    });
    let results = writers.map(|task| task.join().unwrap());
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let conflict = results.into_iter().find_map(Result::err).unwrap();
    assert!(
        conflict.to_string().contains("expected seq 3"),
        "{conflict}"
    );
    let reopened = SqliteStore::open(&path).unwrap().sessions();
    let events = block_on(reopened.load_events(sid)).unwrap();
    assert_eq!(events.len(), 3);
    SessionLog::from_events(sid, events, 0).unwrap();
}
