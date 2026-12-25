use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, EpochHeader, SessionEventPayload, StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::subagent::{SubagentCapabilities, SubagentProvider};
use agistack_core::ports::CoreResult;
use agistack_core::DerivedModelMessage;
use async_trait::async_trait;

use crate::runtime::turn_quota::tests::SyntheticTurnQuotaPort;
use crate::runtime::turn_quota::TurnQuotaConfig;
use crate::runtime::{HarnessConfig, HarnessRuntime};

#[tokio::test]
async fn low_capacity_parent_child_sync_and_async_complete_within_budget_without_leaks() {
    for (label, use_sync_wait) in [("sync_wait_true", true), ("async_spawn_then_wait", false)] {
        let quota = SyntheticTurnQuotaPort::new();
        quota.set_limit("tenant-low", 1);

        let active_model_execs = Arc::new(AtomicUsize::new(0));
        let peak_model_execs = Arc::new(AtomicUsize::new(0));
        let child_ran = Arc::new(AtomicBool::new(false));

        struct ParentChildModel {
            sync_wait: bool,
            parent_step: AtomicUsize,
            active_execs: Arc<AtomicUsize>,
            peak_execs: Arc<AtomicUsize>,
            child_ran: Arc<AtomicBool>,
        }
        #[async_trait]
        impl SurfaceModelPort for ParentChildModel {
            async fn generate_step(
                &self,
                _h: &EpochHeader,
                messages: &[DerivedModelMessage],
            ) -> CoreResult<ModelStepOutput> {
                let cur = self.active_execs.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak_execs.fetch_max(cur, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(25)).await;
                let is_child = messages.iter().any(|m| {
                    m.content.iter().any(
                        |b| matches!(b, ContentBlock::Text { text } if text.contains("CHILD_TASK")),
                    )
                });
                let out = if is_child {
                    self.child_ran.store(true, Ordering::SeqCst);
                    ModelStepOutput {
                        content: vec![ContentBlock::Text {
                            text: "CHILD_OK_42".into(),
                        }],
                        tool_calls: vec![],
                        stream: vec![],
                        usage: None,
                        stop_reason: Some(StopReason::EndTurn),
                        resolved_route: None,
                    }
                } else {
                    let step = self.parent_step.fetch_add(1, Ordering::SeqCst);
                    if self.sync_wait {
                        match step {
                            0 => ModelStepOutput {
                                content: vec![],
                                tool_calls: vec![ToolCallSpec {
                                    call_id: "c-sync-spawn".into(),
                                    name: "spawn_subagent".into(),
                                    raw_arguments: r#"{"prompt":"CHILD_TASK","role":"worker","mode":"spawn","wait":true}"#.into(),
                                }],
                                stream: vec![],
                                usage: None,
                                stop_reason: Some(StopReason::ToolUse),
                                resolved_route: None,
                            },
                            _ => ModelStepOutput {
                                content: vec![ContentBlock::Text {
                                    text: "PARENT_SYNC_DONE".into(),
                                }],
                                tool_calls: vec![],
                                stream: vec![],
                                usage: None,
                                stop_reason: Some(StopReason::EndTurn),
                                resolved_route: None,
                            },
                        }
                    } else {
                        match step {
                            0 => ModelStepOutput {
                                content: vec![],
                                tool_calls: vec![ToolCallSpec {
                                    call_id: "c-async-spawn".into(),
                                    name: "spawn_subagent".into(),
                                    raw_arguments: r#"{"prompt":"CHILD_TASK","role":"worker","mode":"spawn","wait":false}"#.into(),
                                }],
                                stream: vec![],
                                usage: None,
                                stop_reason: Some(StopReason::ToolUse),
                                resolved_route: None,
                            },
                            1 => ModelStepOutput {
                                content: vec![],
                                tool_calls: vec![ToolCallSpec {
                                    call_id: "c-async-wait".into(),
                                    name: "wait_subagent".into(),
                                    raw_arguments: r#"{"target":"lead/worker"}"#.into(),
                                }],
                                stream: vec![],
                                usage: None,
                                stop_reason: Some(StopReason::ToolUse),
                                resolved_route: None,
                            },
                            _ => ModelStepOutput {
                                content: vec![ContentBlock::Text {
                                    text: "PARENT_ASYNC_DONE".into(),
                                }],
                                tool_calls: vec![],
                                stream: vec![],
                                usage: None,
                                stop_reason: Some(StopReason::EndTurn),
                                resolved_route: None,
                            },
                        }
                    }
                };
                self.active_execs.fetch_sub(1, Ordering::SeqCst);
                Ok(out)
            }
        }

        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                default_tool_timeout_ms: 5_000,
                ..HarnessConfig::default()
            },
            Arc::new(InMemorySessionPersistence::new()),
            Arc::new(ParentChildModel {
                sync_wait: use_sync_wait,
                parent_step: AtomicUsize::new(0),
                active_execs: Arc::clone(&active_model_execs),
                peak_execs: Arc::clone(&peak_model_execs),
                child_ran: Arc::clone(&child_ran),
            }),
        )
        .with_turn_quota(Arc::new(quota.clone()))
        .with_turn_quota_config(TurnQuotaConfig {
            ttl_ms: 5_000,
            slot_wait_timeout_ms: 5_000,
        })
        .into_arc();

        let parent_sid = format!("parent-{label}");
        rt.create_session_header_if_absent_for_tenant(&parent_sid, "tenant-low", None, None, None)
            .await
            .unwrap();
        let res = rt
            .send_message_with_attachments_for_tenant(
                &parent_sid,
                "tenant-low",
                "delegate task",
                None,
                &[],
            )
            .await
            .unwrap();

        assert_eq!(res.reason, TurnEndReason::Completed, "{label}");
        assert!(child_ran.load(Ordering::SeqCst), "{label}");
        let log = rt.load_session(&parent_sid).await.unwrap();
        let saw_child_result = log.iter_events().any(|e| {
            matches!(&e.payload, SessionEventPayload::ToolResult { content, is_error: false, .. } if format!("{content:?}").contains("CHILD_OK_42"))
        });
        assert!(
            saw_child_result,
            "{label}: parent must observe child result"
        );

        // Strict budget constraint: never > 1 concurrent reservation or active execution.
        assert_eq!(quota.peak_active("tenant-low"), 1, "{label}");
        assert_eq!(peak_model_execs.load(Ordering::SeqCst), 1, "{label}");

        // Distinct reservations for parent seg-0, child, and fresh parent seg-1 resume.
        let history = quota.history();
        assert!(history.len() >= 3, "{label}: {history:?}");
        let unique_ids: BTreeSet<&str> = history.iter().map(|(_, id, _)| id.as_str()).collect();
        let unique_keys: BTreeSet<&str> = history.iter().map(|(_, _, k)| k.as_str()).collect();
        assert_eq!(unique_ids.len(), history.len(), "{label}");
        assert_eq!(unique_keys.len(), history.len(), "{label}");
        assert!(history.iter().any(|(_, _, k)| k.contains(":seg-1")));
        assert!(history.iter().any(|(_, _, k)| k.contains(":sub-")));

        // Zero duplicate settlements and zero leaked slots.
        assert_eq!(quota.duplicate_releases(), 0, "{label}");
        assert_eq!(quota.active_count("tenant-low"), 0, "{label}");
    }
}

#[tokio::test]
async fn low_capacity_external_subagent_counts_in_quota_without_parent_deadlock() {
    struct FakeExternalProvider {
        ran: Arc<AtomicBool>,
    }
    #[async_trait]
    impl SubagentProvider for FakeExternalProvider {
        fn provider_name(&self) -> &str {
            "ext-worker"
        }

        async fn run_external(
            &self,
            _child_session_id: &str,
            _prompt: &[ContentBlock],
            _capabilities: &SubagentCapabilities,
        ) -> CoreResult<(String, String)> {
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.ran.store(true, Ordering::SeqCst);
            Ok(("EXT_RESULT_77".into(), "completed".into()))
        }
    }

    struct ExternalParentModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for ExternalParentModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-ext".into(),
                        name: "spawn_subagent".into(),
                        raw_arguments: r#"{"prompt":"run external","role":"ext","mode":"external","external_backend":"ext-worker","wait":true}"#.into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "PARENT_EXT_DONE".into(),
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

    let quota = SyntheticTurnQuotaPort::new();
    quota.set_limit("tenant-ext", 1);
    let ext_ran = Arc::new(AtomicBool::new(false));
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            default_tool_timeout_ms: 5_000,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(ExternalParentModel(AtomicUsize::new(0))),
    )
    .with_turn_quota(Arc::new(quota.clone()))
    .with_turn_quota_config(TurnQuotaConfig {
        ttl_ms: 5_000,
        slot_wait_timeout_ms: 5_000,
    })
    .into_arc();
    rt.register_subagent_provider(Arc::new(FakeExternalProvider {
        ran: Arc::clone(&ext_ran),
    }));

    rt.create_session_header_if_absent_for_tenant("parent-ext", "tenant-ext", None, None, None)
        .await
        .unwrap();
    let res = rt
        .send_message_with_attachments_for_tenant("parent-ext", "tenant-ext", "go", None, &[])
        .await
        .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert!(ext_ran.load(Ordering::SeqCst));
    assert_eq!(quota.peak_active("tenant-ext"), 1);
    assert!(quota.history().len() >= 3);
    assert_eq!(quota.duplicate_releases(), 0);
    assert_eq!(quota.active_count("tenant-ext"), 0);
}

#[tokio::test]
async fn parent_resume_reauthorizes_live_state_and_blocks_if_suspended_or_quota_zero_during_wait() {
    for (label, suspend_instead_of_zero) in
        [("tenant_suspended", true), ("quota_dropped_zero", false)]
    {
        let tenant = format!("tenant-rev-{label}");
        let quota = SyntheticTurnQuotaPort::new();
        quota.set_limit(&tenant, 1);
        let parent_steps = Arc::new(AtomicUsize::new(0));
        let child_ran = Arc::new(AtomicBool::new(false));

        struct MutateDuringChildModel {
            tenant: String,
            suspend_instead_of_zero: bool,
            quota: SyntheticTurnQuotaPort,
            parent_steps: Arc<AtomicUsize>,
            child_ran: Arc<AtomicBool>,
        }
        #[async_trait]
        impl SurfaceModelPort for MutateDuringChildModel {
            async fn generate_step(
                &self,
                _h: &EpochHeader,
                messages: &[DerivedModelMessage],
            ) -> CoreResult<ModelStepOutput> {
                let is_child = messages.iter().any(|m| {
                    m.content.iter().any(|b| {
                        matches!(b, ContentBlock::Text { text } if text.contains("CHILD_REVOKE"))
                    })
                });
                if is_child {
                    self.child_ran.store(true, Ordering::SeqCst);
                    if self.suspend_instead_of_zero {
                        self.quota.suspend(&self.tenant);
                    } else {
                        self.quota.set_limit(&self.tenant, 0);
                    }
                    return Ok(ModelStepOutput {
                        content: vec![ContentBlock::Text {
                            text: "CHILD_DONE".into(),
                        }],
                        tool_calls: vec![],
                        stream: vec![],
                        usage: None,
                        stop_reason: Some(StopReason::EndTurn),
                        resolved_route: None,
                    });
                }
                let step = self.parent_steps.fetch_add(1, Ordering::SeqCst);
                if step == 0 {
                    Ok(ModelStepOutput {
                        content: vec![],
                        tool_calls: vec![ToolCallSpec {
                            call_id: "c-rev".into(),
                            name: "spawn_subagent".into(),
                            raw_arguments: r#"{"prompt":"CHILD_REVOKE","role":"worker","mode":"spawn","wait":true}"#.into(),
                        }],
                        stream: vec![],
                        usage: None,
                        stop_reason: Some(StopReason::ToolUse),
                        resolved_route: None,
                    })
                } else {
                    panic!("parent must NOT run post-wait LLM step after live authorization loss")
                }
            }
        }

        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                default_tool_timeout_ms: 5_000,
                ..HarnessConfig::default()
            },
            Arc::new(InMemorySessionPersistence::new()),
            Arc::new(MutateDuringChildModel {
                tenant: tenant.clone(),
                suspend_instead_of_zero,
                quota: quota.clone(),
                parent_steps: Arc::clone(&parent_steps),
                child_ran: Arc::clone(&child_ran),
            }),
        )
        .with_turn_quota(Arc::new(quota.clone()))
        .with_turn_quota_config(TurnQuotaConfig {
            ttl_ms: 5_000,
            slot_wait_timeout_ms: 2_000,
        })
        .into_arc();

        let sid = format!("parent-rev-{label}");
        rt.create_session_header_if_absent_for_tenant(&sid, &tenant, None, None, None)
            .await
            .unwrap();
        let res = rt
            .send_message_with_attachments_for_tenant(&sid, &tenant, "go", None, &[])
            .await;
        assert!(child_ran.load(Ordering::SeqCst), "{label}");
        assert_eq!(parent_steps.load(Ordering::SeqCst), 1, "{label}");
        match res {
            Ok(out) => assert_eq!(out.reason, TurnEndReason::Aborted, "{label}"),
            Err(err) => assert!(
                err.is_cancelled()
                    || err.to_string().contains("TENANT_SUSPENDED")
                    || err.to_string().contains("QUOTA_EXCEEDED"),
                "{label}: unexpected error: {err}"
            ),
        }
        assert_eq!(quota.active_count(&tenant), 0, "{label}");
        assert_eq!(quota.duplicate_releases(), 0, "{label}");
    }
}

#[tokio::test]
async fn user_cancellation_mid_tool_preserves_post_tool_drain_terminal_events_and_releases_quota() {
    use agistack_core::agent::loop_driver::LoopCancellation;
    use agistack_core::ports::{CoreError, ToolHost, ToolResult};
    use agistack_core::tool_definition::ToolDefinition;
    use serde_json::json;
    use tokio::sync::Notify;

    struct CancellableBlockTool {
        entered: Arc<Notify>,
    }
    #[async_trait]
    impl ToolHost for CancellableBlockTool {
        fn list_tools(&self) -> Vec<String> {
            vec!["wait_cancel_probe".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "wait_cancel_probe").then(|| {
                ToolDefinition::new(
                    "wait_cancel_probe",
                    "blocks until cancelled",
                    json!({"type": "object"}),
                )
            })
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            Ok("ok".into())
        }
        async fn call_with_cancel(
            &self,
            _call_id: &str,
            _tool: &str,
            _input: &str,
            cancel: Option<&LoopCancellation>,
        ) -> CoreResult<ToolResult> {
            self.entered.notify_waiters();
            if let Some(tok) = cancel {
                let _ = tok
                    .until_cancelled(tokio::time::sleep(Duration::from_secs(10)))
                    .await;
                return Err(CoreError::Cancelled("user cancelled mid-tool".into()));
            }
            Ok(ToolResult::text("done"))
        }
    }

    struct SpawnThenSlowModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for SpawnThenSlowModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let is_child = messages.iter().any(|m| {
                m.content.iter().any(
                    |b| matches!(b, ContentBlock::Text { text } if text.contains("CANCEL_CHILD")),
                )
            });
            if is_child {
                tokio::time::sleep(Duration::from_millis(50)).await;
                return Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "child-ok".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                });
            }
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![
                        ToolCallSpec {
                            call_id: "c-spawn-drain".into(),
                            name: "spawn_subagent".into(),
                            raw_arguments: r#"{"prompt":"CANCEL_CHILD","role":"worker","mode":"spawn","wait":false}"#.into(),
                        },
                        ToolCallSpec {
                            call_id: "c-slow-cancel".into(),
                            name: "wait_cancel_probe".into(),
                            raw_arguments: "{}".into(),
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
                        text: "followup-ok".into(),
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

    let quota = SyntheticTurnQuotaPort::new();
    quota.set_limit("tenant-cancel", 1);
    let entered = Arc::new(Notify::new());
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(SpawnThenSlowModel(AtomicUsize::new(0))),
    )
    .with_tool_provider(Arc::new(CancellableBlockTool {
        entered: Arc::clone(&entered),
    }))
    .with_turn_quota(Arc::new(quota.clone()))
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-cancel", "tenant-cancel", None, None, None)
        .await
        .unwrap();
    let rt_bg = Arc::clone(&rt);
    let handle = tokio::spawn(async move {
        rt_bg
            .send_message_with_attachments_for_tenant("s-cancel", "tenant-cancel", "run", None, &[])
            .await
    });
    entered.notified().await;
    assert!(
        rt.cancel_session_for_tenant("s-cancel", "tenant-cancel")
            .await
    );

    let aborted = handle
        .await
        .unwrap()
        .expect("aborted turn must finalize cleanly");
    assert_eq!(aborted.reason, TurnEndReason::Aborted);

    // Post-tool cleanup drained SubagentCatalogAdded and appended StepEnd + TurnEnd(Aborted).
    let log = rt.load_session("s-cancel").await.unwrap();
    let has_catalog = log
        .iter_events()
        .any(|e| matches!(e.payload, SessionEventPayload::SubagentCatalogAdded { .. }));
    let has_step_end = log
        .iter_events()
        .any(|e| matches!(e.payload, SessionEventPayload::StepEnd { turn: 1, step: 1 }));
    let has_turn_end = log.iter_events().any(|e| {
        matches!(
            e.payload,
            SessionEventPayload::TurnEnd {
                turn: 1,
                reason: TurnEndReason::Aborted
            }
        )
    });
    assert!(
        has_catalog,
        "on_after_tool_batch must drain SubagentCatalogAdded after cancel"
    );
    assert!(has_step_end, "aborted turn must persist StepEnd");
    assert!(has_turn_end, "aborted turn must persist TurnEnd(Aborted)");

    // Quota reservation released cleanly with zero duplicates/leaks; next valid turn succeeds.
    assert_eq!(quota.active_count("tenant-cancel"), 0);
    assert_eq!(quota.duplicate_releases(), 0);
    let next = rt
        .send_message_with_attachments_for_tenant("s-cancel", "tenant-cancel", "after", None, &[])
        .await
        .unwrap();
    assert_eq!(next.reason, TurnEndReason::Completed);
    assert_eq!(quota.active_count("tenant-cancel"), 0);
    assert_eq!(quota.duplicate_releases(), 0);
}
