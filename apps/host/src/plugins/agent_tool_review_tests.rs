//! Real journal, session and route tests for per-attempt evidence.
use super::*;
use agistack_core::agent::session::{
    MessageSource, SessionEventPayload as Event, SessionLog, SurfaceOp, ToolEffect, ToolErrorInfo,
    TurnEndReason,
};

pub(super) async fn pending(
    kernel: &HostKernel,
    p: &PrincipalContext,
    cursor: Option<&str>,
    limit: usize,
) -> (u16, Value) {
    let mut query = BTreeMap::from([
        ("view".into(), "tool-reviews".into()),
        ("limit".into(), limit.to_string()),
    ]);
    if let Some(cursor) = cursor {
        query.insert("cursor".into(), cursor.into());
    }
    call_route(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "GET",
        "/operations/pending",
        query,
        p.clone(),
        None,
    )
    .await
}

fn push(log: &mut SessionLog, payload: Event) {
    let surface = payload.is_surface_event().then_some(SurfaceOp::Append);
    log.append(payload, 1, surface, vec![], "recovery", false)
        .unwrap();
}

fn attempts(log: &mut SessionLog, turn: u32, id: &str, calls: &[&str]) {
    bound_calls(log, turn, id, calls, json!({}));
}

fn bound_calls(log: &mut SessionLog, turn: u32, id: &str, calls: &[&str], mut binding: Value) {
    binding["message"] = json!(format!("op-{id}"));
    binding["turn"] = json!(turn);
    push(
        log,
        Event::PluginCustom {
            plugin_id: AGENT_RUNTIME_PLUGIN_ID.into(),
            event_type: "operation.bound.v1".into(),
            payload: binding,
        },
    );
    push(log, Event::TurnStart { turn });
    push(
        log,
        Event::UserMessage {
            message_id: format!("op-{id}"),
            content: vec![],
            source: MessageSource::User,
        },
    );
    for (i, call) in calls.iter().enumerate() {
        let step = (i + 1) as u32;
        push(
            log,
            Event::ToolCall {
                turn,
                step,
                call_id: call.to_string(),
                name: "write".into(),
                raw_arguments: "private input".into(),
            },
        );
        if *call == "no-result" {
            continue;
        }
        push(
            log,
            Event::ToolResult {
                turn,
                step,
                call_id: call.to_string(),
                is_error: true,
                content: vec![],
                meta: None,
                error: Some(ToolErrorInfo {
                    name: "AbortError".into(),
                    code: if *call == "blocked" {
                        "TOOL_OUTCOME_UNKNOWN"
                    } else {
                        "TOOL_CANCELLED"
                    }
                    .into(),
                    reason: Some("private provider output".into()),
                    effect: Some(ToolEffect::Unknown),
                }),
            },
        );
    }
    push(
        log,
        Event::TurnEnd {
            turn,
            reason: TurnEndReason::Error,
        },
    );
}

fn observe(receipt: &Value, index: usize, review_id: &str, outcome: &str) -> Value {
    let item = &receipt["tool_reviews"][index];
    json!({
        "session_id":"demo","review_id":review_id,"expected_revision":receipt["revision"],
        "call_id":item["call_id"],"seq":item["seq"],"action":"review_evidence",
        "outcome":outcome,"evidence":"private confirmation",
    })
}

#[tokio::test]
async fn discover_and_review_distinct_attempts_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("agent.db");
    let p = make_principal("tenant-a", "member");
    let mut log = SessionLog::new("demo");
    {
        let (kernel, _pm, _, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
        kernel.attach_identity_port(Arc::new(Members));
        kernel.attach_journal_port(Arc::new(LostAck {
            inner: sqlite.journal(),
            before_dispatch: true,
        }));
        for id in ["op123", "empty", "pending"] {
            let (status, _) = call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                "POST",
                "/sessions/demo/messages",
                BTreeMap::new(),
                p.clone(),
                Some(json!({"operation_id":id,"message":"private message"})),
            )
            .await;
            assert_eq!(status, 503);
        }
        attempts(&mut log, 1, "op123", &["same", "other", "same", "blocked"]);
        attempts(&mut log, 2, "empty", &["no-result"]);
        attempts(&mut log, 3, "pending", &["tail"]);
        sqlite
            .sessions()
            .append_events("demo", log.events())
            .await
            .unwrap();
        kernel.dispose().await;
    }
    let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
    kernel.attach_identity_port(Arc::new(Members));
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    let (status, first) = pending(&kernel, &p, None, 1).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["items"][0]["operation_id"], "pending");
    assert_eq!(first["items"][0]["turn"], 3);
    assert!(!first.to_string().contains("private"));
    let cursor = first["next_cursor"].as_str().unwrap();
    let mut other = p.clone();
    other.user_id = "other".into();
    assert_eq!(
        pending(&kernel, &other, None, 10).await.1["items"],
        json!([])
    );
    assert_eq!(pending(&kernel, &other, Some(cursor), 1).await.0, 400);
    assert_eq!(pending(&kernel, &p, None, 0).await.0, 400);
    let (_, empty) = pending(&kernel, &p, Some(cursor), 1).await;
    assert_eq!(empty["items"], json!([]));
    let (_, last) = pending(&kernel, &p, empty["next_cursor"].as_str(), 1).await;
    assert_eq!(last["items"].as_array().unwrap().len(), 3);
    assert!(last.get("next_cursor").is_none());
    let (_, normal) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "GET",
        "/operations/pending",
        BTreeMap::from([("session_id".into(), "demo".into())]),
        p.clone(),
        None,
    )
    .await;
    assert_eq!(normal["tool_review"]["call_id"], "tail");
    let (_, receipt) = lookup(&kernel, &p).await;
    assert_eq!(receipt["tool_reviews"].as_array().unwrap().len(), 3);
    assert_eq!(receipt["tool_review"]["call_id"], "same");
    assert_eq!(
        receipt["session_created_at_ms"],
        last["items"][0]["session_created_at_ms"]
    );
    assert_eq!(receipt["tool_reviews"][2]["step"], 3);
    assert_eq!(receipt["tool_reviews"][2]["seq"], 8);
    let a = observe(&receipt, 0, "first", "verified");
    let b = observe(&receipt, 1, "second", "not_executed");
    let mut old = a.clone();
    old.as_object_mut().unwrap().remove("seq");
    assert_eq!(review(&kernel, &p, old).await.0, 409);
    let (status, next) = review(&kernel, &p, a.clone()).await;
    assert_eq!(status, 200, "{next}");
    assert_eq!(review(&kernel, &p, b).await.0, 409);
    let second = observe(&next, 1, "second", "not_executed");
    let (status, next) = review(&kernel, &p, second.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(review(&kernel, &p, second).await.1, next);
    assert_eq!(review(&kernel, &p, a).await.1, next);
    let wrong = observe(&next, 2, "first", "uncertain");
    assert_eq!(
        review(&kernel, &p, wrong).await.1["error"],
        "OPERATION_CONFLICT"
    );
    let (_, next) = review(&kernel, &p, observe(&next, 2, "third", "uncertain")).await;
    assert_eq!(next["tool_review"]["outcome"], "verified");
    assert!(!next.to_string().contains("private"));
    kernel.dispose().await;
    drop((kernel, _pm, rt, sqlite));
    let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
    kernel.attach_identity_port(Arc::new(Members));
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    assert_eq!(lookup(&kernel, &p).await.1, next);
    let (_, page) = pending(&kernel, &p, None, 10).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][1]["outcome"], "uncertain");
    assert!(!page.to_string().contains("private"));
    let stop = json!({"session_id":"demo","review_id":"stop","expected_revision":next["revision"],
        "call_id":"same","seq":8,"action":"stop_tracking"});
    let (_, stopped) = review(&kernel, &p, stop).await;
    assert_eq!(stopped["status"], "unknown");
    assert_eq!(stopped["tool_reviews"][2]["tracking_stopped"], true);
    assert_eq!(stopped["tool_review"]["tracking_stopped"], false);
    assert_eq!(
        pending(&kernel, &p, None, 10).await.1["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        rt.load_events_range("demo", 0, None).await.unwrap(),
        log.events()
    );
    kernel.dispose().await;
}

async fn operation_host(
    dir: &Path,
    sessions: Arc<dyn SessionPersistencePort>,
    journal: Arc<dyn ScopedJournalPort>,
) -> (HostKernel, Arc<PluginManager>) {
    let kernel = HostKernel::new("cloud");
    kernel.attach_journal_port(journal);
    kernel.attach_identity_port(Arc::new(Members));
    let rt = HarnessRuntime::new(HarnessConfig::default(), sessions, Arc::new(LocalEchoModel))
        .with_event_bus(kernel.events().clone())
        .into_arc();
    let pm = PluginManager::new(
        "cloud",
        dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(rt, "full_access".into())));
    pm.bootstrap_all(&[LLM_PLUGIN_ID.into(), AGENT_RUNTIME_PLUGIN_ID.into()])
        .await;
    (kernel, pm)
}

#[tokio::test]
#[ignore = "requires a disposable AGISTACK_AGENT_TEST_DATABASE_URL"]
async fn postgres_two_hosts_restore_pages_and_race_independent_evidence() {
    use agistack_storage_pg::PgStore;
    let url = std::env::var("AGISTACK_AGENT_TEST_DATABASE_URL").expect("disposable PG");
    let dir = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let p = make_principal(&format!("tenant-{}", uuid::Uuid::new_v4()), "member");
    let primary = PgStore::connect(&url, 5).await.unwrap();
    primary.migrate().await.unwrap();
    let other = PgStore::connect(&url, 5).await.unwrap();
    let project_id = format!("reviews-{}", uuid::Uuid::new_v4());
    let project = project_id.as_str();
    let sessions = Arc::new(primary.multi_tenant_sessions(project));
    let (a, _first) = operation_host(
        dir.path(),
        sessions.clone(),
        Arc::new(LostAck {
            inner: primary.journal(),
            before_dispatch: true,
        }),
    )
    .await;
    assert_eq!(submit(&a, &p, "first").await.0, 503);
    assert_eq!(
        call_route(
            &a,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions/demo/messages",
            BTreeMap::new(),
            p.clone(),
            Some(json!({"operation_id":"last","message":"last"}))
        )
        .await
        .0,
        503
    );
    let mut log = SessionLog::new("demo");
    attempts(&mut log, 1, "op123", &["first", "second", "third"]);
    attempts(&mut log, 2, "last", &["other"]);
    sessions
        .append_events_for_tenant("demo", &p.tenant_id, log.events())
        .await
        .unwrap();
    a.attach_journal_port(Arc::new(primary.journal()));
    let (b, _second) = operation_host(
        second.path(),
        Arc::new(other.multi_tenant_sessions(project)),
        Arc::new(other.journal()),
    )
    .await;
    let (status, first) = pending(&a, &p, None, 1).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["items"][0]["operation_id"], "last");
    let cursor = first["next_cursor"].as_str().unwrap();
    assert_eq!(
        pending(&b, &p, Some(cursor), 1).await.1["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let receipt = lookup(&a, &p).await.1;
    let left = observe(&receipt, 0, "left", "verified");
    let right = observe(&receipt, 1, "right", "not_executed");
    let (x, y) = tokio::join!(review(&a, &p, left.clone()), review(&b, &p, right.clone()));
    let (winner, mut retry) = match (x.0, y.0) {
        (200, 409) => (x.1, right),
        (409, 200) => (y.1, left),
        _ => panic!(
            "expected one receipt version conflict, got {} and {}",
            x.0, y.0
        ),
    };
    assert_eq!(pending(&b, &p, Some(cursor), 1).await.0, 409);
    assert_eq!(lookup(&b, &p).await.1, winner);
    retry["expected_revision"] = winner["revision"].clone();
    let (status, second_receipt) = review(&b, &p, retry).await;
    assert_eq!(status, 200);
    let third = observe(&second_receipt, 2, "third", "uncertain");
    let (x, y) = tokio::join!(review(&a, &p, third.clone()), review(&b, &p, third));
    assert_eq!(x.0, 200);
    assert_eq!(x, y);
    assert_eq!(
        x.1["revision"].as_u64().unwrap(),
        second_receipt["revision"].as_u64().unwrap() + 1
    );
    assert_eq!(x.1["tool_reviews"][1]["outcome"], "not_executed");
    assert_eq!(x.1["tool_review"]["outcome"], "verified");
    a.dispose().await;
    b.dispose().await;
    primary.pool().close().await;
    other.pool().close().await;
    let reopened = PgStore::connect(&url, 5).await.unwrap();
    for (current, expected) in [("other-project", 0), (project, 2)] {
        let home = tempfile::tempdir().unwrap();
        let (k, _pm) = operation_host(
            home.path(),
            Arc::new(reopened.multi_tenant_sessions(current)),
            Arc::new(reopened.journal()),
        )
        .await;
        let page = pending(&k, &p, None, 10).await.1;
        assert_eq!(page["items"].as_array().unwrap().len(), expected);
        if expected > 0 {
            assert_eq!(page["items"][1]["outcome"], "uncertain");
            assert_eq!(lookup(&k, &p).await.1, x.1);
        }
        k.dispose().await;
    }
    reopened.pool().close().await;
}

#[path = "agent_review_authority_tests.rs"]
mod authority;

#[path = "agent_review_bench.rs"]
mod bench;
