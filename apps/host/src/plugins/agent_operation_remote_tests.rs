use super::*;

#[tokio::test]
async fn remote_dispatch_with_lost_or_mismatched_receipt_never_falls_back_to_local() {
    use agistack_harness::event_contracts::TOPIC_AGENT_EXECUTION_DISPATCH;
    use agistack_runtime::{EffectStack, ScopePath};
    use std::sync::atomic::{AtomicUsize, Ordering};

    for (op, reason, expected) in [
        ("another", "completed", "unknown"),
        ("op123", "unknown", "unknown"),
        ("op123", "accepted", "accepted"),
        ("op123", "completed", "completed"),
        ("op123", "supervisor_unavailable", "awaiting_user"),
        ("op123", "loop_paused", "awaiting_user"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("agent.db");
        let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
        kernel.attach_journal_port(Arc::new(sqlite.journal()));
        kernel.attach_identity_port(Arc::new(Members));
        let p = make_principal("tenant-a", "member");
        let attempts = Arc::new(AtomicUsize::new(0));
        let calls = attempts.clone();
        let effects = EffectStack::new();
        kernel
            .events()
            .handle_bail_in(
                &ScopePath::Global,
                "router",
                TOPIC_AGENT_EXECUTION_DISPATCH,
                1,
                Arc::new(move |event| {
                    assert_eq!(event.payload["operation_id"], "op123");
                    assert_eq!(event.payload["session_id"], "demo");
                    calls.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        Ok(Some(json!({
                            "operation_id":op, "session_id":"demo", "reason":reason,
                            "task":{"task_id":"remote123"}
                        })))
                    })
                }),
                &effects,
            )
            .unwrap();
        for result in [
            submit(&kernel, &p, "hello").await,
            submit(&kernel, &p, "hello").await,
            lookup(&kernel, &p).await,
        ] {
            assert_eq!(result.1["status"], expected, "{result:?}");
            if expected == "awaiting_user" {
                assert_eq!(
                    result.1["failure"]["code"],
                    format!("REMOTE_{}", reason.to_ascii_uppercase())
                );
                assert!(!result.1.to_string().contains("skip_once"));
                assert_eq!(result.1["task_id"], "remote123");
            }
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(!rt
            .load_session("demo")
            .await
            .unwrap()
            .iter_events()
            .any(|event| matches!(event.payload, SessionEventPayload::TurnStart { .. })));
        effects.dispose_sync();
        kernel.dispose().await;
    }
}

#[tokio::test]
async fn restart_queries_the_original_remote_task_and_persists_only_its_terminal_receipt() {
    use agistack_harness::event_contracts::{
        TOPIC_AGENT_EXECUTION_CONTROL, TOPIC_AGENT_EXECUTION_DISPATCH,
    };
    use agistack_runtime::{EffectStack, ScopePath};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("agent.db");
    for pass in 0..3 {
        let (kernel, _pm, _rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
        kernel.attach_journal_port(Arc::new(sqlite.journal()));
        kernel.attach_identity_port(Arc::new(Members));
        let p = make_principal("tenant-a", "member");
        let effects = EffectStack::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        kernel.events().handle_bail_in(
            &ScopePath::Global,"router", TOPIC_AGENT_EXECUTION_DISPATCH, 1,
            Arc::new(move |_| {
                assert_eq!(pass,0);
                Box::pin(async move { Ok(Some(json!({
                    "operation_id":"op123","session_id":"demo","reason":"accepted","task":{"task_id":"remote123"}
                }))) })
            }),&effects,
        ).unwrap();
        kernel.events().handle_bail_in(
            &ScopePath::Global,"router", TOPIC_AGENT_EXECUTION_CONTROL, 1,
            Arc::new(move |event| {
                assert_eq!(event.payload["action"],"query_operation");
                assert_eq!(event.payload["task_id"],"remote123");
                assert_eq!(event.payload["tenant_id"],"tenant-a");
                assert!(event.payload.get("message").is_none());
                let (task,reason) = match observed.fetch_add(1,Ordering::SeqCst) {
                    0=>("different","completed"),1=>("remote123","supervisor_unavailable"),_=>("remote123","completed")
                };
                Box::pin(async move { Ok(Some(json!({
                    "operation_id":"op123","session_id":"demo","reason":reason,"task":{"task_id":task}
                }))) })
            }),&effects,
        ).unwrap();
        if pass == 0 {
            assert_eq!(submit(&kernel, &p, "hello").await.1["status"], "accepted");
        } else {
            if pass == 1 {
                let mut other = p.clone();
                other.user_id = "other".into();
                assert_eq!(lookup(&kernel, &other).await.1["status"], "not_found");
                assert_eq!(lookup(&kernel, &p).await.1["status"], "accepted");
                let paused = lookup(&kernel, &p).await.1;
                assert_eq!(paused["status"], "awaiting_user");
                assert_eq!(paused["failure"]["code"], "REMOTE_SUPERVISOR_UNAVAILABLE");
            }
            assert_eq!(lookup(&kernel, &p).await.1["status"], "completed");
            assert_eq!(submit(&kernel, &p, "hello").await.1["status"], "completed");
        }
        assert_eq!(calls.load(Ordering::SeqCst), if pass == 1 { 3 } else { 0 });
        effects.dispose_sync();
        kernel.dispose().await;
    }
}

#[tokio::test]
async fn dropping_http_waiter_preserves_the_reserved_dispatch_and_its_final_receipt() {
    use agistack_harness::event_contracts::TOPIC_AGENT_EXECUTION_DISPATCH;
    use agistack_runtime::{EffectStack, ScopePath};
    use tokio::{
        sync::Notify,
        time::{timeout, Duration},
    };

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("agent.db");
    let (kernel, _pm, _rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    let p = make_principal("tenant-a", "member");
    let effects = EffectStack::new();
    let entered = Arc::new(Notify::new());
    let proceed = Arc::new(Notify::new());
    let ready = entered.clone();
    let released = proceed.clone();
    kernel.events().handle_bail_in(
        &ScopePath::Global,"router", TOPIC_AGENT_EXECUTION_DISPATCH, 1,
        Arc::new(move |_| {
            ready.notify_one();
            let released=released.clone();
            Box::pin(async move {
                released.notified().await;
                Ok(Some(json!({
                    "operation_id":"op123","session_id":"demo","reason":"completed","task":{"task_id":"remote123"}
                }))) })
        }),&effects,
    ).unwrap();
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            _ = entered.notified() => {},
            result = submit(&kernel,&p,"hello") => panic!("unexpected early return: {result:?}"),
        }
        assert_eq!(lookup(&kernel, &p).await.1["status"], "accepted");
        proceed.notify_one();
        loop {
            let (_, receipt) = lookup(&kernel, &p).await;
            if receipt["status"] == "completed" {
                assert_eq!(receipt["task_id"], "remote123");
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    effects.dispose_sync();
    kernel.dispose().await;
}
