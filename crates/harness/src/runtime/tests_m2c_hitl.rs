//! Iteration 2 inline HITL & fail-closed `ApprovalBroker` regression tests
//! covering Master Checklist Items #6 and #7.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, SessionEventEnvelope, SessionHeader,
    SessionPersistencePort, StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::{
    ApprovalPort, PreExecutePolicy, PreToolDecision, ToolExecutionToken, ToolExecutionView,
    ToolRiskMetadata,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::json;

use crate::guards::PermissionPreset;
use crate::runtime::approval_broker::{ApprovalBroker, ApprovalDecision, ApprovalLedger};
use crate::runtime_types::HarnessConfig;
use crate::session_actor::HarnessRuntime;

#[tokio::test]
async fn parallel_sibling_inline_approvals_resolve_without_deadlock_or_clobbering() {
    struct ParallelAskPolicy(ApprovalLedger);
    #[async_trait]
    impl PreExecutePolicy for ParallelAskPolicy {
        async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
            if exec.name == "par_tool" {
                self.0.stage_pending(crate::guards::PendingApproval {
                    call_id: exec.call_id.clone(),
                    session_id: exec.session_id.clone(),
                    tool_name: exec.name.clone(),
                    kind: "tool_approval".into(),
                    reason: "parallel approval".into(),
                    raw_arguments: exec.arguments.to_string(),
                    options: vec!["approve_once".into(), "deny".into()],
                    created_at_ms: 1,
                });
                return PreToolDecision::Ask {
                    reason: "parallel approval".into(),
                };
            }
            PreToolDecision::Allow
        }
    }

    struct ParHost;
    #[async_trait]
    impl ToolHost for ParHost {
        fn guarantees_read_only(&self, name: &str) -> bool {
            name == "par_tool"
        }
        fn list_tools(&self) -> Vec<String> {
            vec!["par_tool".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "par_tool").then(|| ToolDefinition::new("par_tool", "parallel", json!({})))
        }
        fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
            ToolRiskMetadata::read_only()
        }
        async fn call(&self, _tool: &str, input: &str) -> CoreResult<String> {
            Ok(format!("ran:{input}"))
        }
    }

    struct TwoParallelCallsModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for TwoParallelCallsModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![
                        ToolCallSpec {
                            call_id: "p1".into(),
                            name: "par_tool".into(),
                            raw_arguments: r#"{"idx":1}"#.into(),
                        },
                        ToolCallSpec {
                            call_id: "p2".into(),
                            name: "par_tool".into(),
                            raw_arguments: r#"{"idx":2}"#.into(),
                        },
                    ],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                let ids: Vec<&str> = messages
                    .iter()
                    .filter_map(|m| m.call_id.as_deref())
                    .collect();
                assert_eq!(ids, vec!["p1", "p2"]);
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "both parallel approved".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            }
        }
    }

    let store = Arc::new(InMemorySessionPersistence::new());
    let mut pipe = agistack_core::agent::tool_pipeline::ToolExecutionPipeline::default();
    let cfg = HarnessConfig {
        default_permission_preset: PermissionPreset::FullAccess,
        concurrency_safe_tools: vec!["par_tool".into()],
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let rt = HarnessRuntime::new(
        cfg,
        store,
        Arc::new(TwoParallelCallsModel(AtomicUsize::new(0))),
    )
    .with_tool_provider(Arc::new(ParHost));
    pipe.add_pre_policy(Arc::new(ParallelAskPolicy(rt.approvals.clone())));
    let rt = rt.with_pipeline(Arc::new(pipe)).into_arc();

    rt.create_session_header_if_absent_for_tenant("s-par-hitl", "default", None, None, None)
        .await
        .unwrap();

    let rt_turn = Arc::clone(&rt);
    let handle = tokio::spawn(async move {
        rt_turn
            .send_message_with_attachments_for_tenant("s-par-hitl", "default", "go", None, &[])
            .await
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if rt.list_pending_approvals("s-par-hitl").len() == 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "both parallel sibling approvals must appear concurrently"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Resolve p1 first: must NOT block or clobber p2!
    rt.resolve_approval_for_tenant("s-par-hitl", "default", "p1", ApprovalDecision::ApproveOnce)
        .await
        .unwrap();
    let remaining: Vec<String> = rt
        .list_pending_approvals("s-par-hitl")
        .into_iter()
        .map(|p| p.call_id)
        .collect();
    assert_eq!(remaining, vec!["p2"]);

    // Resolve p2 -> turn completes in turn 1 with deterministic [p1, p2] order.
    rt.resolve_approval_for_tenant("s-par-hitl", "default", "p2", ApprovalDecision::ApproveOnce)
        .await
        .unwrap();
    let res = handle.await.unwrap().unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert_eq!(res.turn, 1);
    assert_eq!(res.steps_executed, 2);
    assert_eq!(res.final_text.as_deref(), Some("both parallel approved"));
}

#[tokio::test]
async fn sequential_exclusive_multi_approval_and_cancel_delete_while_suspended() {
    struct ExclHost(Arc<AtomicUsize>);
    #[async_trait]
    impl ToolHost for ExclHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["bash".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "bash").then(|| ToolDefinition::new("bash", "shell", json!({})))
        }
        fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
            ToolRiskMetadata::elevated()
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("ok".into())
        }
    }

    struct TwoSeqCallsModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for TwoSeqCallsModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![
                        ToolCallSpec {
                            call_id: "s1".into(),
                            name: "bash".into(),
                            raw_arguments: r#"{"cmd":"1"}"#.into(),
                        },
                        ToolCallSpec {
                            call_id: "s2".into(),
                            name: "bash".into(),
                            raw_arguments: r#"{"cmd":"2"}"#.into(),
                        },
                    ],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "both sequential done".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            }
        }
    }

    let wait_pending = |rt: Arc<HarnessRuntime>, sid: String, expected: &'static str| async move {
        let dl = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if rt
                .list_pending_approvals(&sid)
                .iter()
                .any(|p| p.call_id == expected)
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < dl,
                "timed out waiting for {expected}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };

    // (a) Sequential two-call approval in one turn.
    let count = Arc::new(AtomicUsize::new(0));
    let rt = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::WorkspaceWrite,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(TwoSeqCallsModel(AtomicUsize::new(0))),
    )
    .with_tool_provider(Arc::new(ExclHost(Arc::clone(&count))))
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("seq-ok", "default", None, None, None)
        .await
        .unwrap();
    let rt_t = Arc::clone(&rt);
    let h = tokio::spawn(async move {
        rt_t.send_message_with_attachments_for_tenant("seq-ok", "default", "run 2", None, &[])
            .await
    });
    wait_pending(Arc::clone(&rt), "seq-ok".into(), "s1").await;
    rt.resolve_approval_for_tenant("seq-ok", "default", "s1", ApprovalDecision::ApproveOnce)
        .await
        .unwrap();
    wait_pending(Arc::clone(&rt), "seq-ok".into(), "s2").await;
    rt.resolve_approval_for_tenant("seq-ok", "default", "s2", ApprovalDecision::ApproveOnce)
        .await
        .unwrap();
    let res = h.await.unwrap().unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert_eq!(res.turn, 1);
    assert_eq!(count.load(Ordering::SeqCst), 2);

    // (b) Cancel while suspended on s1 aborts cleanly < 500ms.
    let rt_c = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::WorkspaceWrite,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(TwoSeqCallsModel(AtomicUsize::new(0))),
    )
    .with_tool_provider(Arc::new(ExclHost(Arc::new(AtomicUsize::new(0)))))
    .into_arc();
    rt_c.create_session_header_if_absent_for_tenant("seq-cancel", "default", None, None, None)
        .await
        .unwrap();
    let rt_ct = Arc::clone(&rt_c);
    let hc = tokio::spawn(async move {
        rt_ct
            .send_message_with_attachments_for_tenant("seq-cancel", "default", "run", None, &[])
            .await
    });
    wait_pending(Arc::clone(&rt_c), "seq-cancel".into(), "s1").await;
    let t0 = std::time::Instant::now();
    assert!(
        rt_c.cancel_session_for_tenant("seq-cancel", "default")
            .await
    );
    let cancelled_res = hc.await.unwrap().unwrap();
    assert_eq!(cancelled_res.reason, TurnEndReason::Aborted);
    assert!(t0.elapsed() < Duration::from_millis(500));
    assert!(rt_c.list_pending_approvals("seq-cancel").is_empty());

    // (c) Delete while suspended on s1 unblocks cleanly with zero leaked slots.
    let rt_d = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::WorkspaceWrite,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(TwoSeqCallsModel(AtomicUsize::new(0))),
    )
    .with_tool_provider(Arc::new(ExclHost(Arc::new(AtomicUsize::new(0)))))
    .into_arc();
    rt_d.create_session_header_if_absent_for_tenant("seq-del", "default", None, None, None)
        .await
        .unwrap();
    let rt_dt = Arc::clone(&rt_d);
    let hd = tokio::spawn(async move {
        rt_dt
            .send_message_with_attachments_for_tenant("seq-del", "default", "run", None, &[])
            .await
    });
    wait_pending(Arc::clone(&rt_d), "seq-del".into(), "s1").await;
    let t1 = std::time::Instant::now();
    assert!(rt_d
        .delete_session_for_tenant("seq-del", "default")
        .await
        .unwrap());
    let _ = hd.await.unwrap();
    assert!(t1.elapsed() < Duration::from_millis(500));
    assert_eq!(rt_d.cached_slot_count().await, 0);
}

#[tokio::test]
async fn approval_broker_fails_closed_on_storage_error_and_missing_deleted_header() {
    struct FaultyStore {
        fail_read_header: AtomicBool,
        inner: InMemorySessionPersistence,
    }
    #[async_trait]
    impl SessionPersistencePort for FaultyStore {
        async fn append_events(
            &self,
            session_id: &str,
            events: &[SessionEventEnvelope],
        ) -> CoreResult<()> {
            self.inner.append_events(session_id, events).await
        }
        async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
            self.inner.load_events(session_id).await
        }
        async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
            self.inner.list_session_ids().await
        }
        async fn read_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
            if self.fail_read_header.load(Ordering::SeqCst) {
                return Err(CoreError::Storage("sqlite database is locked".into()));
            }
            self.inner.read_header(session_id).await
        }
    }

    let make_view = |sid: &str, cid: &str| ToolExecutionView {
        session_id: sid.into(),
        call_id: cid.into(),
        root_call_id: cid.into(),
        parent_token: None,
        token: ToolExecutionToken(1),
        name: "bash".into(),
        risk: ToolRiskMetadata::elevated(),
        arguments: Arc::new(json!({})),
        cancel: None,
    };

    // 1. Storage error on read_header -> MUST fail closed (Cancel), zero waiters/pending.
    let ledger = ApprovalLedger::new();
    let store = Arc::new(FaultyStore {
        fail_read_header: AtomicBool::new(true),
        inner: InMemorySessionPersistence::new(),
    });
    let broker = ApprovalBroker::new(ledger.clone(), Arc::clone(&store) as _, None);
    let dec_err = broker
        .request_approval(&make_view("s-err", "c-err"), "needs approval")
        .await;
    assert_eq!(dec_err, PreToolDecision::Cancel);
    assert!(ledger.list_pending("s-err").is_empty());
    assert!(!ledger.has_waiter("s-err", "c-err"));

    // 2. Missing/deleted header (Ok(None)) -> MUST fail closed (Cancel), never fall back to "default".
    store.fail_read_header.store(false, Ordering::SeqCst);
    let dec_missing = broker
        .request_approval(&make_view("s-deleted", "c-del"), "needs approval")
        .await;
    assert_eq!(dec_missing, PreToolDecision::Cancel);
    assert!(ledger.list_pending("s-deleted").is_empty());
    assert!(!ledger.has_waiter("s-deleted", "c-del"));

    // 3. Tenant-scoped active turn whose header was deleted mid-turn -> MUST fail closed (Cancel).
    let actors = Arc::new(crate::runtime::actor_registry::SessionActorRegistry::new(
        16,
        Duration::from_secs(60),
    ));
    let slot = actors.slot_for("s-scoped-del").await;
    let _active = crate::runtime::actor_registry::ActiveTurnGuard::enter(
        slot,
        agistack_core::agent::loop_driver::LoopCancellation::new(),
        "tenant-a".into(),
        true,
    )
    .await;
    let broker_with_actors =
        ApprovalBroker::new(ledger.clone(), store as _, None).with_actors(actors);
    let dec_scoped = broker_with_actors
        .request_approval(&make_view("s-scoped-del", "c-scoped"), "needs approval")
        .await;
    assert_eq!(dec_scoped, PreToolDecision::Cancel);
    assert!(!ledger.has_waiter("s-scoped-del", "c-scoped"));
}
