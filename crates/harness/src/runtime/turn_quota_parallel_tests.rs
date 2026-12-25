use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{LoopCancellation, ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::ptc::{PtcOutcome, PtcRequest, PtcRuntimePort, PtcToolInvoker};
use agistack_core::agent::session::{
    ContentBlock, EpochHeader, SessionLog, StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::{ToolExecutionPipeline, ToolRiskMetadata};
use agistack_core::ports::{CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_core::DerivedModelMessage;
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::Notify;

use crate::composite_tools::CompositeToolHost;
use crate::runtime::turn_quota::tests::SyntheticTurnQuotaPort;
use crate::runtime::turn_quota::{
    await_with_parent_yield, run_tool_work, scope_turn_quota, TurnQuotaConfig, TurnQuotaPort,
};
use crate::runtime::{HarnessConfig, HarnessRuntime};

struct ReadOnlyProbeTool {
    quota: SyntheticTurnQuotaPort,
    tenant_id: String,
    entered: Arc<Notify>,
    proceed: Arc<Notify>,
    saw_active_reservation: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolHost for ReadOnlyProbeTool {
    fn list_tools(&self) -> Vec<String> {
        vec!["readonly_probe".into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "readonly_probe").then(|| {
            ToolDefinition::new(
                "readonly_probe",
                "Synthetic read-only tool probing quota invariants",
                json!({ "type": "object", "properties": {} }),
            )
        })
    }

    fn guarantees_read_only(&self, name: &str) -> bool {
        name == "readonly_probe"
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        if name == "readonly_probe" {
            ToolRiskMetadata::read_only()
        } else {
            ToolRiskMetadata::fail_closed()
        }
    }

    async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
        Ok("ok".into())
    }

    async fn call_with_cancel(
        &self,
        _call_id: &str,
        _tool: &str,
        _input: &str,
        _cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ToolResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        let active_at_start = self.quota.active_count(&self.tenant_id);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.proceed.notified()).await;
        let active_at_end = self.quota.active_count(&self.tenant_id);
        self.saw_active_reservation
            .store(active_at_start >= 1 && active_at_end >= 1, Ordering::SeqCst);
        Ok(ToolResult::text(json!({ "ok": true }).to_string()))
    }
}

struct ParallelSpawnAndReadPtc {
    probe_entered: Arc<Notify>,
    probe_proceed: Arc<Notify>,
}

#[async_trait]
impl PtcRuntimePort for ParallelSpawnAndReadPtc {
    fn runtime_name(&self) -> &'static str {
        "synthetic-parallel-ptc"
    }

    async fn execute(
        &self,
        _request: &PtcRequest,
        invoker: &dyn PtcToolInvoker,
    ) -> CoreResult<PtcOutcome> {
        let spawn_fut = invoker.invoke_tool(
            "ptc-spawn-1",
            "spawn_subagent",
            json!({
                "prompt": "PTC_CHILD_WORK",
                "role": "worker",
                "mode": "spawn",
                "wait": true
            }),
        );
        let probe_fut = async {
            let res = invoker
                .invoke_tool("ptc-probe-1", "readonly_probe", json!({}))
                .await;
            res
        };
        let release_probe = async {
            self.probe_entered.notified().await;
            // Give spawn_subagent time to enter await_with_parent_yield while readonly_probe runs.
            tokio::time::sleep(Duration::from_millis(60)).await;
            self.probe_proceed.notify_one();
        };
        let (spawn_res, probe_res, ()) = tokio::join!(spawn_fut, probe_fut, release_probe);
        let probe_rec = probe_res?;
        let mut records = vec![probe_rec];
        let mut spawn_ok = false;
        if let Ok(spawn_rec) = spawn_res {
            spawn_ok = true;
            records.push(spawn_rec);
        }
        Ok(PtcOutcome {
            output: json!({ "spawn_ok": spawn_ok }),
            output_truncated: false,
            tool_calls_used: records.len(),
            fuel_used: 10,
            tool_records: records,
            spill_id: None,
        })
    }
}

struct RunCodeParentAndChildModel {
    parent_step: AtomicUsize,
    child_ran: Arc<AtomicBool>,
}

#[async_trait]
impl SurfaceModelPort for RunCodeParentAndChildModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let is_child = messages.iter().any(|m| {
            m.role == agistack_core::DerivedRole::User
                && m.content.iter().any(
                    |b| matches!(b, ContentBlock::Text { text } if text.trim() == "PTC_CHILD_WORK"),
                )
        });
        if is_child {
            self.child_ran.store(true, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(40)).await;
            return Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "ptc-child-done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            });
        }
        if self.parent_step.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "c-run-code".into(),
                    name: "run_code".into(),
                    raw_arguments: json!({
                        "source": "return true;",
                        "allowed_tools": ["spawn_subagent", "readonly_probe"]
                    })
                    .to_string(),
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        } else {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "ptc-parent-done".into(),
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

#[tokio::test]
async fn ptc_parallel_spawn_and_readonly_tool_keeps_parent_reservation_and_honors_cap() {
    // 1. With capacity 2, run_code holds the parent slot continuously while sibling readonly_probe
    //    and spawn_subagent(wait=true) run concurrently; the child uses slot 2 within budget.
    for (tenant, limit, expect_child_ran) in [
        ("tenant-ptc-cap2", 2u64, true),
        ("tenant-ptc-cap1", 1u64, false),
    ] {
        let quota = SyntheticTurnQuotaPort::new();
        quota.set_limit(tenant, limit);

        let probe_entered = Arc::new(Notify::new());
        let probe_proceed = Arc::new(Notify::new());
        let saw_active = Arc::new(AtomicBool::new(false));
        let probe_calls = Arc::new(AtomicUsize::new(0));
        let child_ran = Arc::new(AtomicBool::new(false));

        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                ..HarnessConfig::default()
            },
            Arc::new(InMemorySessionPersistence::new()),
            Arc::new(RunCodeParentAndChildModel {
                parent_step: AtomicUsize::new(0),
                child_ran: Arc::clone(&child_ran),
            }),
        )
        .with_tool_provider(Arc::new(ReadOnlyProbeTool {
            quota: quota.clone(),
            tenant_id: tenant.into(),
            entered: Arc::clone(&probe_entered),
            proceed: Arc::clone(&probe_proceed),
            saw_active_reservation: Arc::clone(&saw_active),
            calls: Arc::clone(&probe_calls),
        }))
        .with_ptc(Arc::new(ParallelSpawnAndReadPtc {
            probe_entered,
            probe_proceed,
        }))
        .with_turn_quota(Arc::new(quota.clone()))
        .with_turn_quota_config(TurnQuotaConfig {
            ttl_ms: 5_000,
            slot_wait_timeout_ms: 150,
        })
        .into_arc();

        let sid = format!("s-{tenant}");
        rt.create_session_header_if_absent_for_tenant(&sid, tenant, None, None, None)
            .await
            .unwrap();
        let res = rt
            .send_message_with_attachments_for_tenant(&sid, tenant, "run parallel ptc", None, &[])
            .await
            .unwrap();
        assert_eq!(res.reason, TurnEndReason::Completed, "tenant={tenant}");
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1, "tenant={tenant}");
        assert!(
            saw_active.load(Ordering::SeqCst),
            "parent must keep an active reservation while run_code and readonly_probe execute (tenant={tenant})"
        );
        assert_eq!(
            child_ran.load(Ordering::SeqCst),
            expect_child_ran,
            "tenant={tenant}"
        );
        assert!(
            quota.peak_active(tenant) <= limit as usize,
            "peak active {} exceeded cap {} for {}",
            quota.peak_active(tenant),
            limit,
            tenant
        );
        // Parent never suspended its reservation during run_code, so only :seg-0 was ever used.
        assert!(
            !quota
                .history()
                .iter()
                .any(|(t, _, key)| t == tenant && key.contains(":seg-1")),
            "parent must not suspend/yield quota mid-run_code for {tenant}"
        );
        assert_eq!(quota.active_count(tenant), 0, "tenant={tenant}");
        assert_eq!(quota.duplicate_releases(), 0, "tenant={tenant}");
    }
}

#[tokio::test]
async fn parallel_sibling_tool_blocks_parent_yield_until_all_parent_work_is_waiting() {
    let quota = SyntheticTurnQuotaPort::new();
    quota.set_limit("tenant-par", 1);

    let rt = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(RunCodeParentAndChildModel {
            parent_step: AtomicUsize::new(0),
            child_ran: Arc::new(AtomicBool::new(false)),
        }),
    )
    .with_turn_quota(Arc::new(quota.clone()))
    .with_turn_quota_config(TurnQuotaConfig {
        ttl_ms: 5_000,
        slot_wait_timeout_ms: 2_000,
    })
    .into_arc();

    let cancel = LoopCancellation::new();
    let guard = rt
        .acquire_turn_quota("tenant-par", "s-par", Some("attempt-par"), 0, &cancel)
        .await
        .unwrap()
        .expect("turn quota guard");
    let handle = guard.handle();

    let sibling_started = Arc::new(Notify::new());
    let release_sibling = Arc::new(Notify::new());
    let wait_entered = Arc::new(Notify::new());
    let finish_child = Arc::new(Notify::new());

    let q_for_sibling = quota.clone();
    let s_started = Arc::clone(&sibling_started);
    let s_release = Arc::clone(&release_sibling);
    let w_entered = Arc::clone(&wait_entered);
    let c_finish = Arc::clone(&finish_child);
    let q_for_child = quota.clone();
    let rt_for_child = Arc::clone(&rt);

    let parent_fut =
        scope_turn_quota(Some(handle), async move {
            let sibling_tool = run_tool_work(None, async move {
                s_started.notify_one();
                s_release.notified().await;
                assert_eq!(
                    q_for_sibling.active_count("tenant-par"),
                    1,
                    "parent reservation must remain active while sibling tool executes"
                );
                Ok::<_, agistack_core::ports::CoreError>(())
            });

            let wait_tool = run_tool_work(None, async move {
                await_with_parent_yield("s-par", Some("tenant-par"), None, async move {
                    w_entered.notify_one();
                    c_finish.notified().await;
                    Ok(())
                })
                .await
            });

            let orchestrator =
                async move {
                    sibling_started.notified().await;
                    wait_entered.notified().await;
                    // While sibling_tool is still running, parent must NOT have yielded its slot.
                    assert_eq!(q_for_child.active_count("tenant-par"), 1);
                    assert!(
                q_for_child
                    .reserve_turn("tenant-par", "session/child-probe", "probe-while-sibling", 5_000)
                    .await
                    .is_err(),
                "cap=1 must reject concurrent child while sibling parent tool is still running"
            );

                    // Once sibling finishes, the entire parent is waiting -> slot is yielded for child.
                    release_sibling.notify_one();
                    let child_cancel = LoopCancellation::new();
                    let child_guard = rt_for_child
                        .acquire_turn_quota(
                            "tenant-par",
                            "child-par",
                            Some("child-par"),
                            1,
                            &child_cancel,
                        )
                        .await
                        .unwrap()
                        .expect("child acquires yielded slot once sibling finishes");
                    assert_eq!(q_for_child.active_count("tenant-par"), 1);
                    assert_eq!(q_for_child.peak_active("tenant-par"), 1);
                    child_guard.release().await;
                    finish_child.notify_one();
                };

            let (sibling_res, wait_res, ()) = tokio::join!(sibling_tool, wait_tool, orchestrator);
            sibling_res.unwrap();
            wait_res.unwrap();
        });

    parent_fut.await;
    // Parent re-acquired a fresh :seg-1 reservation on wake and holds it until release.
    assert_eq!(quota.active_count("tenant-par"), 1);
    assert!(
        quota
            .history()
            .iter()
            .any(|(t, _, key)| t == "tenant-par" && key.contains(":seg-1")),
        "parent must acquire a fresh segment reservation upon waking from whole-parent yield"
    );
    guard.release().await;
    assert_eq!(quota.active_count("tenant-par"), 0);
    assert_eq!(quota.peak_active("tenant-par"), 1);
    assert_eq!(quota.duplicate_releases(), 0);
}

#[tokio::test]
async fn nested_ptc_tool_call_enforces_active_parent_quota_via_composite_tool_host() {
    let quota = SyntheticTurnQuotaPort::new();
    quota.set_limit("tenant-nested", 1);

    let rt = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(RunCodeParentAndChildModel {
            parent_step: AtomicUsize::new(0),
            child_ran: Arc::new(AtomicBool::new(false)),
        }),
    )
    .with_turn_quota(Arc::new(quota.clone()))
    .with_turn_quota_config(TurnQuotaConfig {
        ttl_ms: 150,
        slot_wait_timeout_ms: 200,
    })
    .into_arc();

    let cancel = LoopCancellation::new();
    let guard = rt
        .acquire_turn_quota("tenant-nested", "s-nested", Some("a-nested"), 0, &cancel)
        .await
        .unwrap()
        .expect("guard");
    let handle = guard.handle();

    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let proceed = Arc::new(Notify::new());
    let composite = CompositeToolHost::new(
        "s-nested",
        SessionLog::new("s-nested"),
        Arc::new(ToolExecutionPipeline::new(
            agistack_core::SpillPolicyConfig::default(),
        )),
    )
    .with_provider(Arc::new(ReadOnlyProbeTool {
        quota: quota.clone(),
        tenant_id: "tenant-nested".into(),
        entered,
        proceed,
        saw_active_reservation: Arc::new(AtomicBool::new(false)),
        calls: Arc::clone(&calls),
    }));

    // Force renewal loss and wait for lease expiration; nested dispatch directly on
    // CompositeToolHost (the path used by ToolPtcDispatch) must fail closed without invoking tool.
    quota.set_fail_renew("tenant-nested", true);
    tokio::time::sleep(Duration::from_millis(220)).await;

    let err = scope_turn_quota(Some(handle), async {
        composite
            .call_with_cancel("ptc-nested-1", "readonly_probe", "{}", Some(&cancel))
            .await
    })
    .await
    .unwrap_err();
    assert!(
        err.is_cancelled() || err.to_string().contains("QUOTA_LEASE_LOST"),
        "expected fail-closed quota/cancel error, got: {err}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "tool provider must never execute when parent quota reservation is lost"
    );

    guard.release().await;
    assert_eq!(quota.active_count("tenant-nested"), 0);
    assert_eq!(quota.duplicate_releases(), 0);
}
