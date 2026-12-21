//! Overlapping journal reservations must not transfer a workflow output or
//! establish ownership of another writer's pre-migration scheduled job.
use super::*;
use crate::plugins::orchestration::{OrchestrationFactory, PLUGIN_ID as ORCH};

#[tokio::test]
async fn overlapping_workflow_ids_return_only_their_own_final_text() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, rt, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("workflow.db")).await;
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
    assert_eq!(
        submit(&kernel, &first, "start shared session").await.1["status"],
        "completed"
    );
    let created = rt
        .read_session_header("demo")
        .await
        .unwrap()
        .unwrap()
        .created_at_ms;
    let operation = format!("wfstep-{}", uuid::Uuid::new_v4());
    let workflow = |principal: &PrincipalContext, message: Option<&str>| {
        kernel.events().request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.workflows",
            principal,
            json!({
                "session_id":"demo","operation_id":operation,
                "expected_session_identity":format!("{}:{created}",rt.session_project_id()),
                "require_existing":true,"query_only":message.is_none(),"message":message
            }),
        ))
    };
    let interleave = async {
        journal.reserved.notified().await;
        let receipt = workflow(&first, Some("first writer")).await.unwrap();
        journal.release.notify_one();
        receipt
    };
    let (held_receipt, first_receipt) =
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            tokio::join!(workflow(&held, Some("held writer")), interleave)
        })
        .await
        .expect("workflow writers must acquire the shared session in order");
    for (p, receipt, expected) in [
        (&first, first_receipt, "first writer"),
        (&held, held_receipt.unwrap(), "held writer"),
    ] {
        assert_eq!(receipt["status"], "completed", "{receipt}");
        assert!(
            receipt["final_text"].as_str().unwrap().ends_with(expected),
            "{receipt}"
        );
        assert_eq!(workflow(p, None).await.unwrap(), receipt);
    }
    kernel.dispose().await;
}

#[derive(Default)]
struct ScheduleOnce(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl SurfaceModelPort for ScheduleOnce {
    async fn generate_step(
        &self,
        h: &EpochHeader,
        m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let mut out = LocalEchoModel.generate_step(h, m).await?;
        if !self.0.swap(true, Ordering::SeqCst) {
            out.content.clear();
            out.stream.clear();
            out.stop_reason = Some(StopReason::ToolUse);
            out.tool_calls = vec![ToolCallSpec {
                call_id: "timer".into(),
                name: "schedule_create".into(),
                raw_arguments:
                    json!({"title":"once","kind":"after","after_seconds":3600,"prompt":"go"})
                        .to_string(),
            }];
        }
        Ok(out)
    }
}

#[tokio::test]
async fn overlapping_schedule_ids_cannot_claim_another_writers_tool_result() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("schedule.db")).unwrap();
    let kernel = HostKernel::new("cloud");
    kernel.attach_storage_port(Arc::new(crate::adapters::SqliteScopedStorageAdapter::new(
        sqlite.state(),
    )));
    kernel.attach_identity_port(Arc::new(Members));
    let rt = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::new(ScheduleOnce::default()),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();
    let pm = PluginManager::new(
        "cloud",
        dir.path(),
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        rt.clone(),
        "full_access".into(),
    )));
    pm.register_native_plugin(Arc::new(OrchestrationFactory::new(
        None,
        Some(Arc::new(crate::wiring::SqliteScheduleAdapter(
            sqlite.schedules(),
        ))),
    )));
    pm.bootstrap_all(&[
        LLM_PLUGIN_ID.into(),
        AGENT_RUNTIME_PLUGIN_ID.into(),
        ORCH.into(),
    ])
    .await;
    // As in pre-migration installations, only Agent operations use the
    // authenticated journal. The original scheduler has only a tenant ID.
    let journal = Arc::new(HoldReservation {
        inner: sqlite.journal(),
        reserved: Default::default(),
        release: Default::default(),
    });
    kernel.attach_journal_port(journal.clone());
    let first = make_principal("tenant-a", "member");
    let mut held = first.clone();
    held.user_id = "held-writer".into();
    let interleave = async {
        journal.reserved.notified().await;
        let receipt = submit(&kernel, &first, "schedule a job").await.1;
        journal.release.notify_one();
        receipt
    };
    let ((_, held_receipt), first_receipt) =
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            tokio::join!(submit(&kernel, &held, "independent request"), interleave)
        })
        .await
        .expect("both writers must finish");
    for receipt in [first_receipt, held_receipt] {
        assert_eq!(receipt["status"], "completed", "{receipt}");
    }
    let rows = sqlite.schedules().list_all().unwrap();
    assert_eq!(rows.len(), 1);
    for (p, owner) in [(&first, true), (&held, false)] {
        let proof = kernel
            .events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_CMD_AUTHORIZE,
                ORCH,
                p,
                json!({"session_id":"demo","legacy_schedule_id":rows[0].id}),
            ))
            .await
            .unwrap();
        assert_eq!(proof["legacy_schedule_owned"] == true, owner, "{proof}");
    }
    let log = rt.load_session("demo").await.unwrap();
    kernel.dispose().await;

    // Older sessions without a binding can supply a unique input, but a
    // duplicate ID in the same receipt range cannot prove ownership.
    for duplicate in [false, true] {
        let legacy = tempfile::tempdir().unwrap();
        let (kernel, _pm, _rt, sqlite) =
            boot_cloud_agent_stack(legacy.path(), &legacy.path().join("old.db")).await;
        kernel.attach_identity_port(Arc::new(Members));
        kernel.attach_journal_port(Arc::new(LostAck {
            inner: sqlite.journal(),
            before_dispatch: true,
        }));
        assert_eq!(submit(&kernel, &first, "schedule a job").await.0, 503);
        kernel.attach_journal_port(Arc::new(sqlite.journal()));
        let mut old = Vec::new();
        for e in log.iter_events() {
            if matches!(&e.payload, SessionEventPayload::PluginCustom { event_type, .. } if event_type == "operation.bound.v1")
            {
                continue;
            }
            let mut row = e.clone();
            row.seq = old.len() as u64;
            old.push(row);
            if !duplicate && matches!(e.payload, SessionEventPayload::TurnEnd { .. }) {
                break;
            }
        }
        sqlite.sessions().append_events("demo", &old).await.unwrap();
        let proof = kernel
            .events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_CMD_AUTHORIZE,
                ORCH,
                &first,
                json!({"session_id":"demo","legacy_schedule_id":rows[0].id}),
            ))
            .await
            .unwrap();
        assert_eq!(
            proof["legacy_schedule_owned"] == true,
            !duplicate,
            "{proof}"
        );
        kernel.dispose().await;
    }
}
