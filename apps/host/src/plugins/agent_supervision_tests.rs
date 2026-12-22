use super::*;
use agistack_core::{
    ports::{CoreError, CoreResult},
    DerivedModelMessage, EpochHeader, ModelStepOutput, StopReason, ToolCallSpec,
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Review {
    generations: AtomicUsize,
    assessments: AtomicUsize,
}

#[async_trait::async_trait]
impl SurfaceModelPort for Review {
    fn supervision_binding(&self) -> Option<String> {
        Some("test-endpoint".into())
    }
    async fn generate_step(
        &self,
        h: &EpochHeader,
        m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let mut out = LocalEchoModel.generate_step(h, m).await?;
        if h.tool_names == ["submit_supervisor_verdict"] {
            if self.assessments.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(CoreError::Llm("RATE_LIMITED: retry_after_ms=130000".into()));
            }
            out.stop_reason = Some(StopReason::ToolUse);
            out.tool_calls = vec![ToolCallSpec {
                call_id: "check".into(),
                name: "submit_supervisor_verdict".into(),
                raw_arguments: json!({"health":"healthy","next":"continue","rationale":"continue"})
                    .to_string(),
            }];
        } else if self.generations.fetch_add(1, Ordering::SeqCst) == 0 {
            out.stop_reason = Some(StopReason::ToolUse);
            out.tool_calls = (0..3)
                .map(|i| ToolCallSpec {
                    call_id: format!("original-{i}"),
                    name: "test_ping".into(),
                    raw_arguments: "{}".into(),
                })
                .collect();
        }
        Ok(out)
    }
}

async fn decide(kernel: &HostKernel, p: &PrincipalContext, id: &str, body: Value) -> (u16, Value) {
    call_route(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        &format!("/operations/{id}/review"),
        BTreeMap::from([("action".into(), "supervision".into())]),
        p.clone(),
        Some(body),
    )
    .await
}

#[tokio::test]
async fn supervision_decisions_survive_restart_and_admit_exactly_one_continuation() {
    for action in ["skip_once", "reassess", "end_task"] {
        let p = make_principal("tenant-a", "member");
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let model = Arc::new(Review::default());
        for restart in [false, true] {
            let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
            kernel.attach_journal_port(Arc::new(sqlite.journal()));
            kernel.attach_identity_port(Arc::new(Members));
            rt.rebind_model("test", "test", model.clone(), true);
            if !restart {
                let (_, receipt) = submit(&kernel, &p, "preserve this original goal").await;
                assert_eq!(receipt["status"], "awaiting_user", "{receipt}");
                kernel.dispose().await;
                continue;
            }
            let (_, parent) = lookup(&kernel, &p).await;
            assert!(
                parent["failure"]["actions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("skip_once")),
                "{parent}"
            );
            let mut body = json!({"session_id":"demo","request_id":"request-a","action":action,"expected_revision":parent["revision"]});
            if action != "end_task" {
                body["guidance"] = json!("inspect the current state first");
            }
            let mut other = p.clone();
            other.user_id = "someone-else".into();
            assert_ne!(decide(&kernel, &other, "op123", body.clone()).await.0, 200);
            let mut invalid = body.clone();
            invalid["expected_revision"] = json!(0);
            assert_ne!(decide(&kernel, &p, "op123", invalid).await.0, 200);
            let mut second = body.clone();
            second["request_id"] = json!("request-b");
            let (a, b) = tokio::join!(
                decide(&kernel, &p, "op123", body.clone()),
                decide(&kernel, &p, "op123", second)
            );
            assert_eq!(a.0, 200, "{a:?}");
            assert_eq!(b.0, 200, "{b:?}");
            assert_eq!(a.1["operation_id"], b.1["operation_id"]);
            let (_, child) = decide(&kernel, &p, "op123", body.clone()).await;
            assert_eq!(
                child["status"],
                if action == "end_task" {
                    "cancelled"
                } else {
                    "completed"
                },
                "{child}"
            );
            let (_, after) = lookup(&kernel, &p).await;
            assert_eq!(after["successor_id"], child["operation_id"]);
            body["action"] = json!(if action == "end_task" {
                "reassess"
            } else {
                "end_task"
            });
            body["guidance"] = Value::Null;
            assert_eq!(decide(&kernel, &p, "op123", body).await.0, 409);
            let log = rt.load_session("demo").await.unwrap();
            assert_eq!(log.iter_events().filter(|e|matches!(&e.payload,SessionEventPayload::PluginCustom{event_type,..} if event_type=="supervisor.intervention.v1")).count(),usize::from(action!="end_task"));
            assert_eq!(log.iter_events().filter(|e|matches!(&e.payload,SessionEventPayload::ToolResult{error:Some(e),..} if e.code=="TOOL_BATCH_SKIPPED")).count(),3);
            assert_eq!(
                model.generations.load(Ordering::SeqCst),
                if action == "end_task" { 1 } else { 2 }
            );
            assert_eq!(
                model.assessments.load(Ordering::SeqCst),
                if action == "reassess" { 2 } else { 1 }
            );
            kernel.dispose().await;
        }
    }
}

/// Opt in explicitly. Sends only a fixed synthetic transcript to the provider
/// configured by the test environment. Never read a user's session or vault.
#[tokio::test]
#[ignore = "uses a live provider and requires DEEPSEEK_API_KEY"]
async fn live_supervisor_structured_synthetic_verdict() {
    use agistack_core::agent::{
        doom_loop::{SupervisorAttempt, SupervisorPort, TriggerReason},
        session::RequestContext,
        types::{Role, TranscriptEntry},
    };
    let model =
        std::env::var("AGISTACK_TEST_DEEPSEEK_MODEL").unwrap_or_else(|_| "deepseek-flash".into());
    let config = agistack_llm::LlmProviderConfig::deepseek(
        std::env::var("DEEPSEEK_API_KEY").expect("key required"),
        model.clone(),
    );
    let port = agistack_llm::build_surface_model(config)
        .unwrap_or_else(|_| panic!("provider configuration unavailable"));
    let header = EpochHeader {
        provider: "deepseek".into(),
        model: model.clone(),
        reasoning_effort: None,
        max_tokens: Some(8192),
        tool_names: vec!["submit_supervisor_verdict".into()],
    };
    let supervisor = agistack_harness::LlmSupervisor::new("synthetic", port, header);
    let target = RequestContext {
        provider: "deepseek".into(),
        model,
        context_window: None,
    };
    let transcript = (1..=8)
        .map(|i| {
            TranscriptEntry::new(
                i,
                Role::Action,
                format!("Read segment {i} of 10, verified a new record. Next segment pending."),
            )
        })
        .collect::<Vec<_>>();
    let mut truncations = 0;
    for attempt in 1..=2 {
        let mut usage = None;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(59),
            supervisor.review_attempt(SupervisorAttempt {
                reason: TriggerReason::ProgressCheck,
                round: 8,
                turn: 1,
                attempt,
                truncations,
                format_errors: 0,
                target: &target,
                transcript: &transcript,
                cancel: None,
                usage: &mut usage,
            }),
        )
        .await
        .expect("review exceeded request limit");
        let tokens = usage.map(|u| u.completion_tokens);
        match result {
            Ok(verdict) => {
                assert!(!verdict.rationale.trim().is_empty());
                println!("valid structured verdict attempt={attempt} output_tokens={tokens:?}");
                return;
            }
            Err(CoreError::Llm(code)) if code == "SUPERVISOR_TRUNCATED" && attempt == 1 => {
                println!("truncated attempt={attempt} output_tokens={tokens:?}");
                truncations += 1;
            }
            Err(CoreError::Llm(code)) => {
                let safe = code
                    .split(':')
                    .next()
                    .filter(|s| {
                        s.len() <= 64 && s.bytes().all(|c| c.is_ascii_uppercase() || c == b'_')
                    })
                    .unwrap_or("PROVIDER_FAILURE");
                panic!("structured verdict failed {safe}");
            }
            Err(_) => panic!("provider transport unavailable"),
        }
    }
}

#[tokio::test]
async fn a_different_provider_requires_confirmation_and_can_only_reassess() {
    let p = make_principal("tenant-a", "member");
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, rt, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("test.db")).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    let model = Arc::new(Review::default());
    rt.rebind_model("test", "old", model.clone(), true);
    assert_eq!(
        submit(&kernel, &p, "a synthetic task").await.1["status"],
        "awaiting_user"
    );
    rt.rebind_model("test", "new", model.clone(), true);
    let parent = lookup(&kernel, &p).await.1;
    assert_eq!(parent["supervision_target"]["model"], "new");
    assert!(!parent["failure"]["actions"]
        .as_array()
        .unwrap()
        .contains(&json!("skip_once")));
    let mut body = json!({"session_id":"demo","request_id":"request-a","action":"reassess","expected_revision":parent["revision"]});
    assert_eq!(decide(&kernel, &p, "op123", body.clone()).await.0, 409);
    body["confirmed_binding"] = parent["supervision_target"]["binding"].clone();
    body["action"] = json!("skip_once");
    assert_eq!(decide(&kernel, &p, "op123", body.clone()).await.0, 409);
    assert_eq!(model.assessments.load(Ordering::SeqCst), 1);
    body["action"] = json!("reassess");
    let (_, child) = decide(&kernel, &p, "op123", body).await;
    assert_eq!(child["status"], "completed", "{child}");
    assert_eq!(model.assessments.load(Ordering::SeqCst), 2);
    kernel.dispose().await;
}

#[tokio::test]
#[ignore = "requires an isolated AGISTACK_AGENT_TEST_DATABASE_URL"]
async fn postgres_supervision_contention_between_end_and_skip() {
    let url = std::env::var("AGISTACK_AGENT_TEST_DATABASE_URL").unwrap();
    let project = uuid::Uuid::new_v4().to_string();
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Review::default());
    let mut nodes = Vec::new();
    for i in 0..2 {
        let pg = agistack_storage_pg::PgStore::connect(&url, 5)
            .await
            .unwrap();
        pg.migrate().await.unwrap();
        let kernel = HostKernel::new("cloud");
        kernel.attach_journal_port(Arc::new(pg.journal()));
        kernel.attach_identity_port(Arc::new(Members));
        let rt = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(pg.multi_tenant_sessions(&project)),
            Arc::new(LocalEchoModel),
        )
        .with_event_bus(kernel.events().clone())
        .into_arc();
        let root = dir.path().join(i.to_string());
        std::fs::create_dir_all(&root).unwrap();
        let pm = PluginManager::new(
            "cloud",
            &root,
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
        rt.rebind_model("test", "test", model.clone(), true);
        nodes.push((kernel, rt, pg, pm));
    }
    let a = &nodes[0].0;
    let b = &nodes[1].0;
    let p = make_principal("tenant-a", "member");
    let parent = submit(a, &p, "once").await.1;
    assert_eq!(parent["status"], "awaiting_user", "{parent}");
    let request = |action: &str| json!({"session_id":"demo","request_id":action,"action":action,"expected_revision":parent["revision"]});
    let (end, skip) = tokio::join!(
        decide(a, &p, "op123", request("end_task")),
        decide(b, &p, "op123", request("skip_once"))
    );
    assert!(
        matches!((end.0, skip.0), (409, 200) | (200, 409)),
        "{end:?} {skip:?}"
    );
    let winner = if end.0 == 200 { &end.1 } else { &skip.1 };
    assert_eq!(
        winner["status"],
        if skip.0 == 200 {
            "completed"
        } else {
            "cancelled"
        }
    );
    for (kernel, _, pg, _pm) in nodes {
        assert_eq!(
            lookup(&kernel, &p).await.1["successor_id"],
            winner["operation_id"]
        );
        kernel.dispose().await;
        pg.pool().close().await;
    }
    assert_eq!(
        model.generations.load(Ordering::SeqCst),
        if skip.0 == 200 { 2 } else { 1 }
    );
}

#[tokio::test]
async fn device_query_follows_the_owners_decision_without_another_dispatch() {
    struct Desktop;
    impl agistack_runtime::ScopedIdentityPort for Desktop {
        fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
            let owner = PrincipalContext::local_desktop();
            (tenant == owner.tenant_id && user == owner.user_id).then_some(owner)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, rt, sqlite, _) = boot_stack(
        dir.path(),
        &dir.path().join("device.db"),
        Arc::new(LocalEchoModel),
        false,
        "desktop",
    )
    .await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Desktop));
    let model = Arc::new(Review::default());
    rt.rebind_model("test", "test", model.clone(), true);
    let sid = format!("cloud-task-{}", uuid::Uuid::new_v4());
    let op = format!("device-{sid}");
    let p = PrincipalContext::local_desktop();
    let mut tunnel = p.clone();
    tunnel.role = "member".into();
    tunnel.auth_method = "device_tunnel".into();
    tunnel.permissions.clear();
    let query = json!({"session_id":sid,"operation_id":op,"query_only":true,"bypass_execution_router":true});
    let request = |principal: &PrincipalContext, body: Value| {
        kernel.events().request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.cloud-edge",
            principal,
            body,
        ))
    };
    let mut send = query.clone();
    send["message"] = json!("one synthetic device task");
    send["query_only"] = json!(false);
    assert!(request(&make_principal("tenant-a", "member"), send.clone())
        .await
        .is_err());
    assert!(request(&p, send.clone()).await.is_err());
    assert!(request(&tunnel, query.clone()).await.is_err());
    assert!(rt.read_session_header(&sid).await.unwrap().is_none());
    let paused = request(&tunnel, send.clone()).await.unwrap();
    assert_eq!(paused["status"], "awaiting_user", "{paused}");
    assert_eq!(paused["failure"]["code"], "SUPERVISOR_UNAVAILABLE");
    let body = json!({"session_id":sid,"request_id":"review-device","expected_revision":paused["revision"],"action":"skip_once"});
    let (status, child) = decide(&kernel, &p, &op, body).await;
    assert_eq!(status, 200, "{child}");
    for input in [query, send] {
        let done = request(&tunnel, input).await.unwrap();
        assert_eq!(done["operation_id"], op);
        assert_eq!(done["current_operation_id"], child["operation_id"]);
        assert_eq!(done["status"], "completed", "{done}");
    }
    assert_eq!(model.generations.load(Ordering::SeqCst), 2);
    kernel.dispose().await;
}

#[tokio::test]
async fn supervision_reservation_lost_before_admission_reuses_the_saved_input() {
    let p = make_principal("tenant-a", "member");
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("decision.db");
    let model = Arc::new(Review::default());
    let mut successor = Value::Null;
    for pass in 0..3 {
        let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
        if pass == 1 {
            kernel.attach_journal_port(Arc::new(LostAck {
                inner: sqlite.journal(),
                before_dispatch: true,
            }));
        } else {
            kernel.attach_journal_port(Arc::new(sqlite.journal()));
        }
        kernel.attach_identity_port(Arc::new(Members));
        rt.rebind_model("test", "test", model.clone(), true);
        match pass {
            0 => {
                assert_eq!(
                    submit(&kernel, &p, "preserve original aim").await.1["status"],
                    "awaiting_user"
                );
            }
            1 => {
                let parent = lookup(&kernel, &p).await.1;
                let input = json!({"session_id":"demo","request_id":"first-decision","expected_revision":parent["revision"],
                    "action":"skip_once","guidance":"private-guidance"});
                assert_eq!(decide(&kernel, &p, "op123", input).await.0, 503);
                let saved = lookup(&kernel, &p).await.1;
                successor = saved["successor_id"].clone();
                assert!(successor.is_string());
                assert!(!saved.to_string().contains("private-guidance"));
                assert_eq!(model.generations.load(Ordering::SeqCst), 1);
            }
            _ => {
                let parent = lookup(&kernel, &p).await.1;
                assert_eq!(
                    parent["reserved_supervision_action"], "skip_once",
                    "{parent}"
                );
                let replay = |body| {
                    call_route(
                        &kernel,
                        AGENT_RUNTIME_PLUGIN_ID,
                        "POST",
                        "/operations/op123/review",
                        BTreeMap::from([("action".into(), "supervision_retry".into())]),
                        p.clone(),
                        Some(body),
                    )
                };
                let mut body = json!({"session_id":"demo","request_id":"recover","expected_revision":parent["revision"],"action":"skip_once"});
                let mut tampered = body.clone();
                tampered["guidance"] = json!("substitution");
                assert_ne!(replay(tampered).await.0, 200);
                let (status, receipt) = replay(body.clone()).await;
                assert_eq!(status, 200, "{receipt}");
                assert_eq!(receipt["status"], "completed");
                assert_eq!(receipt["operation_id"], successor);
                assert_eq!(receipt["request_id"], "first-decision");
                body["request_id"] = json!("late");
                assert_ne!(replay(body).await.0, 200);
                let log = rt.load_session("demo").await.unwrap();
                let guidance = log
                    .iter_events()
                    .filter(|e| {
                        matches!(&e.payload,SessionEventPayload::UserMessage{content,..}
                    if json!(content).to_string().contains("private-guidance"))
                    })
                    .count();
                assert_eq!(guidance, 1);
                assert_eq!(model.generations.load(Ordering::SeqCst), 2);
            }
        }
        kernel.dispose().await;
    }
}

#[tokio::test]
async fn shared_message_id_does_not_transfer_supervision_to_another_writer() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, rt, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("shared.db")).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    let first = make_principal("tenant-a", "member");
    let mut second = first.clone();
    second.user_id = "other-member".into();
    for principal in [&first, &second] {
        rt.rebind_model("test", "test", Arc::new(Review::default()), true);
        let (_, r) = submit(&kernel, principal, "shared session independent task").await;
        assert_eq!(r["status"], "awaiting_user", "{r}");
    }
    let (_, stale) = lookup(&kernel, &first).await;
    let (_, current) = lookup(&kernel, &second).await;
    assert_eq!(stale["supervision_restriction"], "history", "{stale}");
    assert!(current["failure"]["actions"]
        .as_array()
        .unwrap()
        .contains(&json!("skip_once")));
    let end = |r: &Value| json!({"session_id":"demo","expected_revision":r["revision"],"request_id":"end-one","action":"end_task"});
    assert_eq!(decide(&kernel, &first, "op123", end(&stale)).await.0, 409);
    assert_eq!(
        decide(&kernel, &second, "op123", end(&current)).await.1["status"],
        "cancelled"
    );
    kernel.dispose().await;
}

/// Pause after reserving an ID, before acquiring the session writer. Both
/// authenticated operations will therefore have the very same event floor.
struct HoldReservation<T> {
    inner: T,
    reserved: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl<T: ScopedJournalPort> ScopedJournalPort for HoldReservation<T> {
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
        // Session events are already visible, but the operation's pause
        // still has the revision reserved when the command was accepted.
        if scope.user == "held-settlement"
            && matches!(batch.append.as_slice(), [row] if row.category == "operation.v1" && row.channel.ends_with(":op123"))
        {
            self.reserved.notify_one();
            self.release.notified().await;
        }
        let hold = scope.user == "held-writer"
            && batch.append.iter().any(|row| {
                row.category == "operation.input.v1"
                    && (row.channel.ends_with(":op123") || row.channel.contains(":wfstep-"))
            });
        let committed = self.inner.compare_and_append(scope, batch).await?;
        if hold && committed {
            self.reserved.notify_one();
            self.release.notified().await;
        }
        Ok(committed)
    }
}

#[tokio::test]
async fn supervision_actions_wait_for_the_live_pause_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, rt, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("pause.db")).await;
    let journal = Arc::new(HoldReservation {
        inner: sqlite.journal(),
        reserved: Default::default(),
        release: Default::default(),
    });
    kernel.attach_journal_port(journal.clone());
    kernel.attach_identity_port(Arc::new(Members));
    let mut user = make_principal("tenant-a", "member");
    user.user_id = "held-settlement".into();
    rt.rebind_model("test", "test", Arc::new(Review::default()), true);
    let observe = async {
        journal.reserved.notified().await;
        let (status, initial) = lookup(&kernel, &user).await;
        journal.release.notify_one();
        assert_eq!(status, 200);
        initial
    };
    let ((_, paused), initial) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(submit(&kernel, &user, "pause before settlement"), observe)
    })
    .await
    .expect("pause should reach the operation journal");
    assert_eq!(paused["status"], "awaiting_user");
    let (_, current) = lookup(&kernel, &user).await;
    assert_eq!(current["revision"], paused["revision"]);
    assert_ne!(initial["revision"], current["revision"]);
    let end = |r: &Value| json!({"session_id":"demo","request_id":"close","action":"end_task","expected_revision":r["revision"]});
    assert_eq!(decide(&kernel, &user, "op123", end(&initial)).await.0, 409);
    assert!(
        matches!(initial["status"].as_str(), Some("accepted" | "running")),
        "the UI must not offer a decision on the obsolete revision: {initial}"
    );
    assert!(initial["failure"]["actions"].is_null());
    assert!(current["failure"]["actions"]
        .as_array()
        .unwrap()
        .contains(&json!("end_task")));
    assert_eq!(
        decide(&kernel, &user, "op123", end(&current)).await.1["status"],
        "cancelled"
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn supervision_pause_recovers_after_losing_the_live_writer() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lost-writer.db");
    let mut user = make_principal("tenant-a", "member");
    user.user_id = "held-settlement".into();
    {
        let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
        let journal = Arc::new(HoldReservation {
            inner: sqlite.journal(),
            reserved: Default::default(),
            release: Default::default(),
        });
        kernel.attach_journal_port(journal.clone());
        kernel.attach_identity_port(Arc::new(Members));
        rt.rebind_model("test", "test", Arc::new(Review::default()), true);
        // Drop the writer at the exact same boundary as the live-reader test.
        tokio::select! {
            _ = journal.reserved.notified() => (),
            _ = submit(&kernel, &user, "interrupted settlement") => panic!("expected a held writer"),
            _ = tokio::time::sleep(std::time::Duration::from_secs(15)) => panic!("missing pause"),
        }
        kernel.dispose().await;
    }
    let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    rt.rebind_model("test", "test", Arc::new(Review::default()), true);
    let (_, recovered) = lookup(&kernel, &user).await;
    assert_eq!(recovered["status"], "awaiting_user");
    assert!(recovered["failure"]["actions"]
        .as_array()
        .unwrap()
        .contains(&json!("end_task")));
    let end = json!({"session_id":"demo","request_id":"close","action":"end_task","expected_revision":recovered["revision"]});
    assert_eq!(
        decide(&kernel, &user, "op123", end).await.1["status"],
        "cancelled"
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn overlapping_operation_ids_reconcile_only_their_own_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, rt, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("overlap.db")).await;
    let journal = Arc::new(HoldReservation {
        inner: sqlite.journal(),
        reserved: Default::default(),
        release: Default::default(),
    });
    kernel.attach_journal_port(journal.clone());
    kernel.attach_identity_port(Arc::new(Members));
    let first = make_principal("tenant-a", "member");
    let mut held = first.clone();
    held.user_id = "held-writer".into();
    let interleave = async {
        journal.reserved.notified().await;
        let (_, completed) = submit(&kernel, &first, "first writer").await;
        assert_eq!(completed["status"], "completed", "{completed}");
        let (_, pending) = lookup(&kernel, &held).await;
        rt.rebind_model("test", "test", Arc::new(Review::default()), true);
        journal.release.notify_one();
        pending
    };
    let ((_, paused), pending) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(submit(&kernel, &held, "second writer"), interleave)
    })
    .await
    .expect("held writer should acquire the session after the first turn");
    assert_eq!(paused["status"], "awaiting_user", "{paused}");
    assert!(
        matches!(pending["status"].as_str(), Some("accepted" | "running")),
        "{pending}"
    );
    let (_, current) = lookup(&kernel, &held).await;
    assert!(
        current["failure"]["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("skip_once")),
        "{current}"
    );
    let end = json!({"session_id":"demo","expected_revision":current["revision"],"request_id":"close","action":"end_task"});
    assert_eq!(decide(&kernel, &first, "op123", end.clone()).await.0, 409);
    assert_eq!(
        decide(&kernel, &held, "op123", end).await.1["status"],
        "cancelled"
    );
    assert_eq!(lookup(&kernel, &first).await.1["status"], "completed");
    kernel.dispose().await;
}

#[path = "agent_operation_origin_tests.rs"]
mod origin;

#[tokio::test]
async fn legacy_supervision_binding_reassesses_only_after_confirmation() {
    let p = make_principal("tenant-a", "member");
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Review::default());
    let (kernel, _pm, rt, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("source.db")).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    rt.rebind_model("test", "test", model.clone(), true);
    let prompt = "preserve this original goal";
    assert_eq!(
        submit(&kernel, &p, prompt).await.1["status"],
        "awaiting_user"
    );
    let log = rt.load_session("demo").await.unwrap();
    let mut events = log.events().to_vec();
    events.retain(|event| !matches!(&event.payload,
                    SessionEventPayload::PluginCustom {event_type,..} if event_type == "supervisor.attempt.v1"
                ));
    for (seq, e) in events.iter_mut().enumerate() {
        e.seq = seq as u64;
        if let SessionEventPayload::PluginCustom {
            event_type,
            payload,
            ..
        } = &mut e.payload
        {
            if event_type == "supervisor.review.v1" {
                *payload = json!({"turn":payload["turn"],"step":payload["step"],"decision":"unavailable",
                                "trigger":payload["trigger"],"verdict":null,"tool":"submit_supervisor_verdict","transcript_entries":2});
            } else if event_type == "operation.bound.v1" {
                let fields = payload.as_object_mut().unwrap();
                fields.remove("model_binding");
                fields.remove("operation_attempt");
            }
        }
    }
    let legacy = agistack_core::agent::session::SessionLog::from_events("demo", events, 0).unwrap();
    let pause = agistack_harness::runtime::SupervisionPause::read(&legacy, "op-op123").unwrap();
    use agistack_contracts::recovery::SupervisionAction;
    assert!(pause.permits(SupervisionAction::Reassess));
    assert!(!pause.permits(SupervisionAction::SkipOnce));
    assert!(!pause.permits(SupervisionAction::Guide));
    assert!(pause.binding.is_none());

    kernel.dispose().await;
    // Install the pre-upgrade history with a journal reservation stranded
    // before settlement, so lookup must derive both status and ownership.
    let db = dir.path().join("legacy.db");
    let (kernel, _pm, _rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
    kernel.attach_journal_port(Arc::new(LostAck {
        inner: sqlite.journal(),
        before_dispatch: true,
    }));
    kernel.attach_identity_port(Arc::new(Members));
    assert_eq!(submit(&kernel, &p, prompt).await.0, 503);
    sqlite
        .sessions()
        .append_events("demo", legacy.events())
        .await
        .unwrap();
    kernel.dispose().await;
    let (kernel, _pm, rt, sqlite) = boot_cloud_agent_stack(dir.path(), &db).await;
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    rt.rebind_model("test", "test", model.clone(), true);
    let (_, parent) = lookup(&kernel, &p).await;
    assert_eq!(parent["status"], "awaiting_user", "{parent}");
    let actions = parent["failure"]["actions"].as_array().unwrap();
    assert!(actions.contains(&json!("reassess")), "{parent}");
    assert!(!actions.contains(&json!("skip_once")), "{parent}");
    let mut input = json!({"session_id":"demo","request_id":"confirm-target","action":"reassess","expected_revision":parent["revision"]});
    assert_eq!(decide(&kernel, &p, "op123", input.clone()).await.0, 409);
    input["confirmed_binding"] = parent["supervision_target"]["binding"].clone();
    let (_, child) = decide(&kernel, &p, "op123", input).await;
    assert_eq!(child["status"], "completed", "{child}");
    assert_eq!(model.assessments.load(Ordering::SeqCst), 2);
    kernel.dispose().await;
}
