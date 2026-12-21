//! Acknowledgement-loss, crash recovery, authenticated scope and CAS regression tests.
use super::*;
use agistack_core::agent::session::SessionEventPayload;

struct Members;
impl agistack_runtime::ScopedIdentityPort for Members {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
        let mut p = make_principal(tenant, "member");
        p.user_id = user.into();
        Some(p)
    }
}

async fn submit(kernel: &HostKernel, p: &PrincipalContext, message: &str) -> (u16, Value) {
    call_route(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions/demo/messages",
        BTreeMap::new(),
        p.clone(),
        Some(json!({"operation_id":"op123","message":message})),
    )
    .await
}
async fn lookup(kernel: &HostKernel, p: &PrincipalContext) -> (u16, Value) {
    call_route(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "GET",
        "/operations/op123",
        BTreeMap::from([("session_id".into(), "demo".into())]),
        p.clone(),
        None,
    )
    .await
}

#[tokio::test]
async fn one_input_per_operation_after_lost_ack_and_restart() {
    let dir = std::env::temp_dir().join(format!("agistack-op-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("agent.db");
    let p = make_principal("tenant-a", "member");
    for pass in 0..2 {
        let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(&dir, &db).await;
        kernel.attach_journal_port(Arc::new(sqlite.journal()));
        kernel.attach_identity_port(Arc::new(Members));
        if pass == 0 {
            let (a, b) = tokio::join!(submit(&kernel, &p, "hello"), submit(&kernel, &p, "hello"));
            assert_eq!((a.0, b.0), (200, 200), "{a:?} {b:?}");
            for r in [a, b] {
                assert_eq!(r.1["message_id"], "op-op123");
            }
        } else {
            let response = kernel
                .events()
                .request(EventEnvelope::new(
                    TOPIC_AGENT_CMD_SEND,
                    "host.ws",
                    &p,
                    json!({"session_id":"demo","operation_id":"op123","message":"hello"}),
                ))
                .await
                .unwrap();
            assert_eq!(response["operation_id"], "op123");
        }
        let (status, data) = lookup(&kernel, &p).await;
        assert_eq!(status, 200, "{data:?}");
        assert_eq!(data["status"], "completed", "{data:?}");
        assert!(data.get("message").is_none());
        assert_eq!(submit(&kernel, &p, "different").await.0, 409);
        let mut other = p.clone();
        other.user_id = "other".into();
        assert_eq!(lookup(&kernel, &other).await.1["status"], "not_found");
        assert!(data.get("final_text").is_none());
        for requester in [&p, &other] {
            let (status, reply) = call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                "GET",
                "/operations/op123",
                BTreeMap::from([
                    ("session_id".into(), "demo".into()),
                    ("include_final_text".into(), "true".into()),
                ]),
                requester.clone(),
                None,
            )
            .await;
            assert_eq!(status, 200);
            if requester.user_id == p.user_id {
                assert!(reply["final_text"].as_str().is_some_and(|s| !s.is_empty()));
            } else {
                assert_eq!(reply["status"], "not_found");
                assert!(reply.get("final_text").is_none());
            }
        }
        assert_eq!(
            lookup(&kernel, &make_principal("tenant-b", "member"))
                .await
                .0,
            403
        );
        let events = rt.load_session("demo").await.unwrap();
        assert_eq!(events.iter_events().filter(|e|matches!(&e.payload,SessionEventPayload::UserMessage{message_id,..} if message_id=="op-op123")).count(),1);
        assert_eq!(
            events
                .iter_events()
                .filter(|e| matches!(&e.payload, SessionEventPayload::TurnStart { .. }))
                .count(),
            1
        );
        let (status, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions/demo/cancel",
            BTreeMap::new(),
            p.clone(),
            Some(json!({"operation_id":"cancel-stale","expected_turn":123})),
        )
        .await;
        assert_eq!(status, 409);
        kernel.dispose().await;
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
#[ignore = "requires an empty disposable AGISTACK_AGENT_TEST_DATABASE_URL"]
async fn postgres_receipts_survive_host_restart_and_stay_project_scoped() {
    let database = std::env::var("AGISTACK_AGENT_TEST_DATABASE_URL").expect("disposable PG");
    let dir = std::env::temp_dir().join(format!("agistack-pg-op-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = make_principal("tenant-a", "member");
    for project in ["first", "second", "first"] {
        let pg = agistack_storage_pg::PgStore::connect(&database, 5)
            .await
            .unwrap();
        pg.migrate().await.unwrap();
        let kernel = HostKernel::new("cloud");
        kernel.attach_journal_port(Arc::new(pg.journal()));
        kernel.attach_identity_port(Arc::new(Members));
        let sessions = Arc::new(pg.multi_tenant_sessions(project));
        let rt = HarnessRuntime::new(HarnessConfig::default(), sessions, Arc::new(LocalEchoModel))
            .with_event_bus(kernel.events().clone())
            .into_arc();
        let pm = PluginManager::new(
            "cloud",
            &dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
        pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            rt.clone(),
            "full_access".into(),
        )));
        pm.bootstrap_all(&[LLM_PLUGIN_ID.into(), AGENT_RUNTIME_PLUGIN_ID.into()])
            .await;
        let (a, b) = tokio::join!(submit(&kernel, &p, project), submit(&kernel, &p, project));
        assert_eq!((a.0, b.0), (200, 200), "{a:?} {b:?}");
        let (status, data) = lookup(&kernel, &p).await;
        assert_eq!(status, 200, "{data:?}");
        assert_eq!(data["status"], "completed", "{data:?}");
        assert_eq!(submit(&kernel, &p, "conflict").await.0, 409);
        let events = rt.load_session("demo").await.unwrap();
        assert_eq!(
            events
                .iter_events()
                .filter(|e| matches!(&e.payload, SessionEventPayload::TurnStart { .. }))
                .count(),
            1
        );
        kernel.dispose().await;
        pg.pool().close().await;
    }
    let _ = std::fs::remove_dir_all(dir);
}

use agistack_runtime::{
    journal::{DueKey, JournalBatch, JournalEntry, JournalQuery, JournalScope},
    RuntimeResult, ScopedJournalPort,
};

/// Fail the acceptance ACK after commit, or the terminal journal update before
/// commit. Both faults strand the same accepted receipt on disk.
struct LostAck<T> {
    inner: T,
    before_dispatch: bool,
}

#[async_trait::async_trait]
impl<T: ScopedJournalPort> ScopedJournalPort for LostAck<T> {
    async fn load(&self, scope: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        self.inner.load(scope).await
    }

    async fn page(
        &self,
        scope: JournalScope,
        query: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>> {
        self.inner.page(scope, query).await
    }

    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>> {
        self.inner.due(plugin, now, after).await
    }

    async fn compare_and_append(
        &self,
        scope: JournalScope,
        batch: JournalBatch,
    ) -> RuntimeResult<bool> {
        let is_reservation = batch
            .append
            .iter()
            .any(|row| row.category == "operation.input.v1");
        if is_reservation {
            assert_eq!(
                batch.append.len(),
                2,
                "input and receipt are one atomic batch"
            );
            assert!(self.inner.compare_and_append(scope, batch).await?);
            if !self.before_dispatch {
                return Ok(true);
            }
        }
        Err(RuntimeError::Other(
            "injected lost journal acknowledgement".into(),
        ))
    }
}

#[tokio::test]
async fn interrupted_acceptance_needs_turn_evidence_and_cannot_redeliver() {
    let p = make_principal("tenant-a", "member");
    for before_dispatch in [true, false] {
        let dir = std::env::temp_dir().join(format!("agistack-op-fault-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("agent.db");
        {
            let (kernel, _pm, _rt, sqlite) = boot_cloud_agent_stack(&dir, &db).await;
            kernel.attach_journal_port(Arc::new(LostAck {
                inner: sqlite.journal(),
                before_dispatch,
            }));
            kernel.attach_identity_port(Arc::new(Members));
            let (status, result) = submit(&kernel, &p, "hello").await;
            assert_eq!(status, 503, "{result:?}");
            assert_eq!(result["failure"]["operation_id"], "op123");
            assert!(!result.to_string().contains("injected"));
            kernel.dispose().await;
        }
        let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(&dir, &db).await;
        kernel.attach_journal_port(Arc::new(sqlite.journal()));
        kernel.attach_identity_port(Arc::new(Members));
        let expected = if before_dispatch {
            "unknown"
        } else {
            "completed"
        };
        for (status, result) in [
            lookup(&kernel, &p).await,
            submit(&kernel, &p, "hello").await,
        ] {
            assert_eq!(status, 200, "{result:?}");
            assert_eq!(result["status"], expected, "{result:?}");
        }
        let events = rt.load_events_range("demo", 0, None).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.payload, SessionEventPayload::TurnStart { .. }))
                .count(),
            usize::from(!before_dispatch)
        );
        kernel.dispose().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}

async fn review(kernel: &HostKernel, p: &PrincipalContext, body: Value) -> (u16, Value) {
    call_route(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/operations/op123/review",
        BTreeMap::new(),
        p.clone(),
        Some(body),
    )
    .await
}

#[tokio::test]
async fn manual_tool_review_is_scoped_idempotent_and_never_resumes_execution() {
    use agistack_core::agent::session::{
        MessageSource, SessionEventPayload as Event, SessionLog, SurfaceOp, ToolEffect,
        ToolErrorInfo, TurnEndReason,
    };
    let p = make_principal("tenant-a", "member");
    let dir = std::env::temp_dir().join(format!("agistack-review-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("agent.db");
    let mut input = json!({
        "session_id":"demo", "review_id":"review1", "expected_revision":1,
        "call_id":"external123", "action":"review_evidence", "outcome":"verified",
        "evidence":"signed receipt 712"
    });
    {
        let (kernel, _pm, _rt, sqlite) = boot_cloud_agent_stack(&dir, &db).await;
        kernel.attach_journal_port(Arc::new(LostAck {
            inner: sqlite.journal(),
            before_dispatch: true,
        }));
        kernel.attach_identity_port(Arc::new(Members));
        assert_eq!(submit(&kernel, &p, "hello").await.0, 503);
        kernel.attach_journal_port(Arc::new(sqlite.journal()));
        // Sharing a route must not turn an evidence-only payload into a
        // continuation, or fall through to review for an unknown operation.
        for action in ["resume", "unrecognised"] {
            let (status, _) = call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                "POST",
                "/operations/op123/review",
                BTreeMap::from([("action".into(), action.into())]),
                p.clone(),
                Some(input.clone()),
            )
            .await;
            assert_eq!(status, 400);
        }
        // A lost receipt alone is insufficient evidence of a tool attempt.
        assert_eq!(review(&kernel, &p, input.clone()).await.0, 409);
        let mut log = SessionLog::new("demo");
        for payload in [
            Event::TurnStart { turn: 1 },
            Event::UserMessage {
                message_id: "op-op123".into(),
                content: vec![],
                source: MessageSource::User,
            },
            Event::ToolCall {
                turn: 1,
                step: 1,
                call_id: "external123".into(),
                name: "write".into(),
                raw_arguments: "{}".into(),
            },
            Event::ToolResult {
                turn: 1,
                step: 1,
                call_id: "external123".into(),
                is_error: true,
                content: vec![],
                meta: None,
                error: Some(ToolErrorInfo {
                    name: "AbortError".into(),
                    code: "TOOL_CANCELLED".into(),
                    reason: None,
                    effect: Some(ToolEffect::Unknown),
                }),
            },
            Event::TurnEnd {
                turn: 1,
                reason: TurnEndReason::Error,
            },
        ] {
            let surface = payload.is_surface_event().then_some(SurfaceOp::Append);
            log.append(payload, 1, surface, vec![], "recovery", false)
                .unwrap();
        }
        sqlite
            .sessions()
            .append_events("demo", log.events())
            .await
            .unwrap();
        let (_, receipt) = lookup(&kernel, &p).await;
        assert_eq!(receipt["status"], "unknown");
        assert_eq!(receipt["tool_review"]["call_id"], "external123");
        input["expected_revision"] = receipt["revision"].clone();

        let mut other = p.clone();
        other.user_id = "other".into();
        assert_eq!(review(&kernel, &other, input.clone()).await.0, 409);
        assert_eq!(
            review(
                &kernel,
                &make_principal("tenant-b", "member"),
                input.clone()
            )
            .await
            .0,
            403
        );
        for (field, value, status) in [
            ("call_id", json!("other"), 409),
            ("expected_revision", json!(0), 409),
            ("evidence", json!("  "), 400),
            ("evidence", json!("x".repeat(2001)), 400),
            ("outcome", json!("free text"), 400),
            ("outcome", Value::Null, 400),
            ("principal", json!({"role":"owner"}), 400),
        ] {
            let mut wrong = input.clone();
            wrong[field] = value;
            assert_eq!(review(&kernel, &p, wrong).await.0, status, "{field}");
        }
        let (a, b) = tokio::join!(
            review(&kernel, &p, input.clone()),
            review(&kernel, &p, input.clone())
        );
        assert_eq!(a.0, 200, "{a:?}");
        assert_eq!(a, b);
        assert_eq!(a.1["status"], "unknown");
        assert_eq!(a.1["tool_review"]["outcome"], "verified");
        assert_eq!(a.1["tool_review"]["evidence_chars"], 18);
        assert!(!a.1.to_string().contains("signed receipt"));
        let mut conflict = input.clone();
        conflict["outcome"] = json!("not_executed");
        assert_eq!(review(&kernel, &p, conflict.clone()).await.0, 409);
        conflict["review_id"] = json!("other");
        assert_eq!(review(&kernel, &p, conflict).await.0, 409);
        let stop = json!({"session_id":"demo","review_id":"stop123","expected_revision":a.1["revision"],"call_id":"external123","action":"stop_tracking"});
        let (status, stopped) = review(&kernel, &p, stop.clone()).await;
        assert_eq!(status, 200);
        assert_eq!(stopped["status"], "unknown");
        assert_eq!(stopped["tool_review"]["tracking_stopped"], true);
        assert_eq!(stopped["tool_review"]["outcome"], "verified");
        assert_eq!(review(&kernel, &p, stop).await.1, stopped);
        kernel.dispose().await;
    }
    let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(&dir, &db).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    let (_, current) = lookup(&kernel, &p).await;
    assert_eq!(current["tool_review"]["tracking_stopped"], true);
    assert_eq!(current["status"], "unknown");
    assert_eq!(submit(&kernel, &p, "hello").await.1, current);
    assert_eq!(
        rt.load_events_range("demo", 0, None).await.unwrap().len(),
        5
    );
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn restart_before_second_step_competing_resume() {
    use agistack_core::{
        agent::{
            loop_driver::ModelStepOutput,
            session::{DerivedModelMessage, EpochHeader, ToolCallSpec},
        },
        ports::{CoreError, CoreResult},
    };
    struct Interrupt;
    #[async_trait::async_trait]
    impl SurfaceModelPort for Interrupt {
        async fn generate_step(
            &self,
            h: &EpochHeader,
            m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if m.iter()
                .any(|row| matches!(row.role, agistack_core::agent::session::DerivedRole::Tool))
            {
                return Err(CoreError::Llm("FIRST_TOKEN_TIMEOUT: injected".into()));
            }
            let mut out = LocalEchoModel.generate_step(h, m).await?;
            out.stop_reason = None;
            out.tool_calls = vec![ToolCallSpec {
                call_id: "first".into(),
                name: "missing_test_tool".into(),
                raw_arguments: "{}".into(),
            }];
            Ok(out)
        }
    }
    let p = make_principal("tenant-a", "member");
    if let Ok(dir) = std::env::var("AGISTACK_TEST_RESUME_CHILD") {
        let dir = Path::new(&dir);
        let (kernel, _pm, _rt, sqlite) =
            boot_agent_with_model(dir, &dir.join("test.db"), Arc::new(Interrupt)).await;
        kernel.attach_journal_port(Arc::new(sqlite.journal()));
        kernel.attach_identity_port(Arc::new(Members));
        let (_, r) = submit(&kernel, &p, "hello").await;
        assert_eq!(r["failure"]["code"], "FIRST_TOKEN_TIMEOUT", "{r}");
        return;
    }
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    assert!(std::process::Command::new(std::env::current_exe().unwrap())
        .arg("restart_before_second_step_competing_resume")
        .env("AGISTACK_TEST_RESUME_CHILD", &dir)
        .status()
        .unwrap()
        .success());
    let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(&dir, &dir.join("test.db")).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    let (_, old) = lookup(&kernel, &p).await;
    let resume = |id: &str| {
        call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/operations/op123/review",
            BTreeMap::from([("action".into(), "resume".into())]),
            p.clone(),
            Some(json!({"session_id":"demo","request_id":id,"expected_revision":old["revision"]})),
        )
    };
    // The reservation is durable, but no successor event was committed.
    kernel.attach_journal_port(Arc::new(LostAck {
        inner: sqlite.journal(),
        before_dispatch: true,
    }));
    assert_eq!(resume("resume-a").await.0, 503);
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    let (a, b) = tokio::join!(resume("resume-a"), resume("resume-b"));
    assert_eq!((a.0, b.0), (200, 200), "{a:?} {b:?}");
    assert_eq!(a.1["operation_id"], b.1["operation_id"]);
    assert_eq!(
        lookup(&kernel, &p).await.1["successor_id"],
        a.1["operation_id"]
    );
    assert_eq!(resume("resume-a").await.1["status"], "completed");
    let log = rt.load_session("demo").await.unwrap();
    assert_eq!(
        log.iter_events()
            .filter(|e| matches!(e.payload, SessionEventPayload::UserMessage { .. }))
            .count(),
        1
    );
    assert_eq!(
        log.iter_events()
            .filter(|e| matches!(e.payload, SessionEventPayload::TurnStart { .. }))
            .count(),
        2
    );
    kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn supervision_pause_reason_survives_restart_without_disclosing_evidence() {
    use agistack_core::{
        ports::{CoreError, CoreResult},
        DerivedModelMessage, EpochHeader, ModelStepOutput, StopReason, ToolCallSpec,
    };
    struct Repeated(bool);
    #[async_trait::async_trait]
    impl SurfaceModelPort for Repeated {
        fn supervision_binding(&self) -> Option<String> {
            Some("test-endpoint".into())
        }
        async fn generate_step(
            &self,
            h: &EpochHeader,
            m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let mut output = LocalEchoModel.generate_step(h, m).await?;
            output.stop_reason = Some(StopReason::ToolUse);
            output.tool_calls = if h.tool_names == ["submit_supervisor_verdict"] {
                if self.0 {
                    return Err(CoreError::Llm("private-evidence".into()));
                }
                vec![ToolCallSpec {
                    call_id: "review".into(),
                    name: "submit_supervisor_verdict".into(),
                    raw_arguments:
                        json!({"health":"looping","next":"reassign","rationale":"private-evidence"})
                            .to_string(),
                }]
            } else {
                (1..=3)
                    .map(|i| ToolCallSpec {
                        call_id: format!("ping-{}-{i}", m.len()),
                        name: "test_ping".into(),
                        raw_arguments: "{}".into(),
                    })
                    .collect()
            };
            Ok(output)
        }
    }
    let p = make_principal("tenant-a", "member");
    for (failure, code) in [(true, "SUPERVISOR_UNAVAILABLE"), (false, "LOOP_PAUSED")] {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        for restart in [false, true] {
            let (kernel, _pm, rt, sqlite) =
                boot_cloud_agent_stack(&dir, &dir.join("test.db")).await;
            kernel.attach_journal_port(Arc::new(sqlite.journal()));
            kernel.attach_identity_port(Arc::new(Members));
            rt.rebind_model("test", "test", Arc::new(Repeated(failure)), true);
            let (status, receipt) = if restart {
                lookup(&kernel, &p).await
            } else {
                submit(&kernel, &p, "hello").await
            };
            assert_eq!(status, 200, "{receipt}");
            assert_eq!(receipt["status"], "awaiting_user", "{receipt}");
            assert_eq!(receipt["failure"]["code"], code, "{receipt}");
            assert!(!receipt.to_string().contains("private-evidence"));
            if restart {
                let actions = receipt["failure"]["actions"].as_array().unwrap();
                assert!(actions.contains(&json!("end_task")), "{receipt}");
                assert!(actions.contains(&json!(if failure { "reassess" } else { "guide" })));
                assert!(!actions.contains(&json!("resume")));
            }
            kernel.dispose().await;
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[path = "agent_resume_integration.rs"]
mod integration;

#[tokio::test]
async fn upgrading_before_admission_does_not_consume_the_request_id() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(&dir, &dir.join("test.db")).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    let p = make_principal("tenant-a", "member");
    let swap = kernel
        .events()
        .begin_replacement(&[AGENT_RUNTIME_PLUGIN_ID.into()])
        .unwrap();
    let (status, result) = submit(&kernel, &p, "hello").await;
    assert_eq!(status, 503, "{result:?}");
    assert_eq!(result["failure"]["code"], "PLUGIN_UPDATING");
    assert_eq!(result["failure"]["effect"], "none");
    assert_eq!(result["failure"]["actions"][0], "retry_safe");
    assert!(rt.read_session_header("demo").await.unwrap().is_none());
    swap.finish(true);
    let (_, receipt) = submit(&kernel, &p, "hello").await;
    assert_eq!(receipt["status"], "completed");
    let swap = kernel
        .events()
        .begin_replacement(&[AGENT_RUNTIME_PLUGIN_ID.into()])
        .unwrap();
    assert_eq!(lookup(&kernel, &p).await.1, receipt);
    assert_eq!(submit(&kernel, &p, "hello").await.1, receipt);
    swap.finish(true);
    kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}

struct LiveSession;

#[async_trait::async_trait]
impl agistack_runtime::SessionArtifactPort for LiveSession {
    async fn pinned(
        &self,
        _: &str,
        _: &PrincipalContext,
        _: &str,
    ) -> agistack_runtime::RuntimeResult<(String, Option<String>)> {
        Ok(("first".into(), None))
    }

    async fn in_use(&self, _: &str, _: &str) -> agistack_runtime::RuntimeResult<bool> {
        Ok(false)
    }
}
#[tokio::test]
async fn signed_session_operation_reconciles_after_restart_without_recreating_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("op.db");
    let p = make_principal("tenant-a", "member");
    for pass in 0..2 {
        let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
        kernel.attach_journal_port(Arc::new(sqlite.journal()));
        kernel.attach_identity_port(Arc::new(Members));
        if pass == 0 {
            assert_eq!(submit(&kernel, &p, "initial").await.0, 200);
        }
        let created = rt
            .read_session_header("demo")
            .await
            .unwrap()
            .unwrap()
            .created_at_ms;
        let request = |input| {
            kernel.events().request(EventEnvelope::new(
                TOPIC_AGENT_CMD_SEND,
                "test.sender",
                &p,
                input,
            ))
        };
        let binding = agistack_runtime::SessionInvocation {
            plugin: "test.sender".into(),
            session_id: "demo".into(),
            incarnation: "first".into(),
            artifact: "a".repeat(64),
        };
        kernel.set_session_artifacts(Arc::new(LiveSession)).unwrap();
        let lookup = json!({"operation_id":"resume_uuid","session_id":"demo","query_only":true,"session_created_at_ms":created});
        let input = json!({"operation_id":"resume_uuid","session_id":"demo","message":"approved","require_existing":true,"session_created_at_ms":created});
        assert!(request(input.clone()).await.is_err());
        let mut stale = input.clone();
        stale["session_created_at_ms"] = json!(created + 1);
        assert!(binding.run(request(stale)).await.is_err());
        let mut wrong = input.clone();
        wrong["session_id"] = json!("other");
        assert!(binding.run(request(wrong)).await.is_err());
        assert!(rt.read_session_header("other").await.unwrap().is_none());
        let mut obsolete = binding.clone();
        obsolete.incarnation = "recreated".into();
        assert!(obsolete.run(request(lookup.clone())).await.is_err());
        let state = binding.run(request(lookup.clone())).await.unwrap();
        assert_eq!(
            state["status"],
            if pass == 0 { "not_found" } else { "completed" }
        );
        let (first, duplicate) = tokio::join!(
            binding.run(request(input.clone())),
            binding.run(request(input.clone()))
        );
        for r in [first, duplicate] {
            assert_eq!(r.unwrap()["operation_id"], "resume_uuid");
        }
        let other = agistack_runtime::SessionInvocation {
            plugin: "another.sender".into(),
            ..binding.clone()
        };
        for body in [lookup.clone(), input.clone()] {
            let replay = kernel.events().request(EventEnvelope::new(
                TOPIC_AGENT_CMD_SEND,
                &other.plugin,
                &p,
                body,
            ));
            assert!(other.run(replay).await.is_err());
        }
        // Upgrade admission failures must not bypass the original sender binding.
        let swap = kernel
            .events()
            .begin_replacement(&[AGENT_RUNTIME_PLUGIN_ID.into()])
            .unwrap();
        let replay = kernel.events().request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            &other.plugin,
            &p,
            input.clone(),
        ));
        assert!(other.run(replay).await.is_err());
        assert_eq!(
            binding.run(request(input.clone())).await.unwrap()["status"],
            "completed"
        );
        swap.finish(true);
        let mut conflict = input.clone();
        conflict["message"] = json!("different");
        assert!(binding.run(request(conflict)).await.is_err());
        assert_eq!(
            binding.run(request(lookup)).await.unwrap()["status"],
            "completed"
        );
        let events = rt.load_session("demo").await.unwrap();
        assert_eq!(events.iter_events().filter(|e| matches!(&e.payload,SessionEventPayload::UserMessage{message_id,..} if message_id=="op-resume_uuid")).count(),1);
        kernel.dispose().await;
    }
}

#[path = "agent_operation_remote_tests.rs"]
mod remote;

#[path = "agent_supervision_tests.rs"]
mod supervision;

#[path = "agent_tool_review_tests.rs"]
mod multi_review;
