use super::*;

#[tokio::test]
async fn defect16_reserved_tenant_prefix_blocked_for_sessions_and_schedule_scopes() {
    let s = Stack::boot().await;
    let ta = s.principal("tenant-a", "member");
    let tb = s.principal("tenant-b", "member");
    let sa = s.principal("default", "superadmin");

    // 1. POST /sessions rejects any case-variant of reserved "tenant:" with 400 (0 rows in SQLite).
    for reserved in ["tenant:default", "tenant:tenant-a", "TENANT:tenant-a"] {
        let body = json!({ "session_id": reserved });
        assert_eq!(s.post(AGENT, "/sessions", &tb, body).await.0, 400);
        assert!(s
            .harness
            .read_session_header(reserved)
            .await
            .unwrap()
            .is_none());
    }
    assert!(s.harness.list_sessions().await.unwrap().is_empty());

    // 2. POST /sessions/{parent}/fork rejects reserved "tenant:" child_session_id with 400.
    let parent_b = s.new_session(&tb, "Parent B").await;
    let fork_path = format!("/sessions/{parent_b}/fork");
    for reserved in ["tenant:tenant-a", "TENANT:default"] {
        let body = json!({ "child_session_id": reserved });
        assert_eq!(s.post(AGENT, &fork_path, &tb, body).await.0, 400);
        assert!(s
            .harness
            .read_session_header(reserved)
            .await
            .unwrap()
            .is_none());
    }

    // 3. Lazy-create POST /messages, POST /attachments, and EventBus agent.command.* reject "tenant:".
    for path in [
        "/sessions/tenant:default/messages",
        "/sessions/TENANT:tenant-a/messages",
    ] {
        assert_eq!(
            s.post(AGENT, path, &tb, json!({ "message": "hi" })).await.0,
            400
        );
    }
    let att = json!({ "filename": "a.txt", "mime_type": "text/plain", "data_base64": "aGk=" });
    assert_eq!(
        s.post(AGENT, "/sessions/tenant:default/attachments", &tb, att)
            .await
            .0,
        400
    );
    for topic in [TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_SEND] {
        let payload =
            json!({ "session_id": "tenant:default", "create_if_missing": true, "message": "hi" });
        let err = s
            .kernel
            .events()
            .request(EventEnvelope::new(topic, "test", &tb, payload))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("reserved prefix 'tenant:'"),
            "{topic}: {err:?}"
        );
    }
    assert!(s
        .harness
        .read_session_header("tenant:default")
        .await
        .unwrap()
        .is_none());

    // 4. Legitimate tenant-wide schedule scopes succeed for own tenant & superadmin, 403 cross-tenant, 400 malformed.
    let sched = json!({ "scope_id": "tenant:tenant-a", "title": "A Wide", "prompt": "noop", "kind": "every", "interval_secs": 3600 });
    let (st_c, created) = s.post(ORCH, "/schedules", &ta, sched.clone()).await;
    assert_eq!(st_c, 200);
    let sid = created["id"].as_str().unwrap();

    for caller in [&ta, &sa] {
        let (st, list) = s
            .get_q(ORCH, "/schedules", &[("scope", "tenant:tenant-a")], caller)
            .await;
        assert_eq!(st, 200);
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["id"].as_str(), Some(sid));
    }
    assert_eq!(
        s.get_q(ORCH, "/schedules", &[("scope", "tenant:tenant-a")], &tb)
            .await
            .0,
        403
    );
    assert_eq!(s.post(ORCH, "/schedules", &tb, sched).await.0, 403);
    for bad in ["tenant:", "tenant: tenant-a", "TENANT:tenant-a"] {
        assert_eq!(
            s.get_q(ORCH, "/schedules", &[("scope", bad)], &ta).await.0,
            400
        );
        let b = json!({ "scope_id": bad, "title": "Bad", "prompt": "noop", "kind": "every", "interval_secs": 3600 });
        assert_eq!(s.post(ORCH, "/schedules", &ta, b).await.0, 400);
    }

    // 5. Direct handle_schedule_tool schedule_create with reserved "tenant:*" fails closed.
    for (caller, target) in [(&tb, "tenant:default"), (&sa, "TENANT:tenant-a")] {
        let payload = json!({
            "session_id": target,
            "arguments": { "title": "Fail", "prompt": "noop", "spec": { "kind": "after", "after_seconds": 60, "created_at_utc": chrono::Utc::now().to_rfc3339() } }
        });
        let err = s
            .kernel
            .events()
            .request(EventEnvelope::new(
                tool_invoke_topic("schedule_create"),
                "test",
                caller,
                payload,
            ))
            .await
            .unwrap_err();
        assert!(
            matches!(err, RuntimeError::PermissionDenied { .. }),
            "{target}: {err:?}"
        );
    }
    assert_eq!(s.get(ORCH, "/schedules", &sa).await, (200, json!([])));

    s.kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&s.dir);
}
