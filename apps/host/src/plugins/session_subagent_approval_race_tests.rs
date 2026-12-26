//! Multi-thread & deterministic regression tests for FINDING-2, FINDING-4,
//! DEFECT-8 (`tools.pipeline`/`prompt.assemble`/distill EventLog isolation),
//! and DEFECT-9 (bidirectional cross-tenant `session_lineage` isolation).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, StopReason, ToolCallSpec,
};
use agistack_core::ports::CoreResult;
use agistack_harness::event_contracts::{
    TOPIC_AGENT_SUBAGENT_SPAWN, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_PIPELINE,
};
use agistack_harness::guards::PendingApproval;
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Barrier;

use super::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID as AGENT};
use super::plan_todo::{PlanTodoFactory, PLUGIN_ID as PLAN_TODO_PLUGIN_ID};
use super::session_wire_fork_race_tests::{send_http, TestRig};
use super::test_support::TestLlmCapabilityFactory;
use agistack_guest_adapters::memory_graph::{MemoryGraphFactory, MEMORY_PLUGIN_ID};
use agistack_llm_router::LLM_PLUGIN_ID as LLM;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding2_subagent_spawn_vs_delete_and_reclaim_plus_in_turn_spawn_no_deadlock() {
    // Part A: Multi-thread TOPIC_AGENT_SUBAGENT_SPAWN vs Parent DELETE + Reclaim (15 rounds).
    let rig = TestRig::new("agistack-subagent-race").await;

    for round in 0..15usize {
        let parent = format!("parent-sa-r{round}");
        rig.seed_tenant_a(&parent, &format!("SubParent-{round}"))
            .await;
        if round % 2 == 1 {
            for t in 0..2usize {
                let path = format!("/sessions/{parent}/messages");
                let (st, body) = send_http(
                    &rig.kernel,
                    "POST",
                    &path,
                    &rig.tenant_a,
                    Some(json!({ "message": format!("PARENT_HISTORY_A_{round}_{t}") })),
                )
                .await;
                assert_eq!(st, 200, "seed subagent parent turn failed: {body}");
            }
        }

        let barrier = Arc::new(Barrier::new(10));
        let mut spawn_handles = Vec::new();
        let mut other_handles = Vec::new();
        for idx in 0..10usize {
            let k = rig.kernel.clone();
            let caller_a = rig.tenant_a.clone();
            let caller_b = rig.tenant_b.clone();
            let parent_c = parent.clone();
            let bar = Arc::clone(&barrier);
            if idx < 3 {
                spawn_handles.push(tokio::spawn(async move {
                    bar.wait().await;
                    let env = EventEnvelope::new(
                        TOPIC_AGENT_SUBAGENT_SPAWN,
                        "agistack.subagent-team",
                        &caller_a,
                        json!({
                            "parent_session_id": parent_c,
                            "prompt": format!("SUBAGENT_SECRET_A_R{round}_{idx}"),
                        }),
                    );
                    k.events().request(env).await
                }));
            } else if idx < 6 {
                other_handles.push(tokio::spawn(async move {
                    bar.wait().await;
                    let path = format!("/sessions/{parent_c}");
                    send_http(&k, "DELETE", &path, &caller_a, None).await
                }));
            } else {
                other_handles.push(tokio::spawn(async move {
                    bar.wait().await;
                    tokio::task::yield_now().await;
                    let res = send_http(
                        &k,
                        "POST",
                        "/sessions",
                        &caller_b,
                        Some(json!({ "session_id": parent_c, "title": "BetaReclaim" })),
                    )
                    .await;
                    if res.0 == 200 && round % 2 == 1 {
                        let path = format!("/sessions/{parent_c}/messages");
                        let _ = send_http(
                            &k,
                            "POST",
                            &path,
                            &caller_b,
                            Some(json!({ "message": format!("BETA_SECRET_HISTORY_R{round}") })),
                        )
                        .await;
                    }
                    res
                }));
            }
        }

        let outcomes = tokio::time::timeout(Duration::from_secs(10), async {
            let mut spawns = Vec::new();
            for h in spawn_handles {
                spawns.push(h.await.unwrap());
            }
            for h in other_handles {
                let (st, body) = h.await.unwrap();
                assert!(
                    st < 500,
                    "unexpected 5xx in subagent round {round}: {st} {body}"
                );
            }
            spawns
        })
        .await
        .expect("subagent delete/reclaim race must not deadlock");

        for val in outcomes.into_iter().flatten() {
            let final_text = val.get("final_text").and_then(Value::as_str).unwrap_or("");
            assert!(
                !final_text.contains("BETA_SECRET_HISTORY"),
                "Tenant A subagent leaked Tenant B history: {val}"
            );
            if let Some(child_id) = val.get("child_session_id").and_then(Value::as_str) {
                let child_hdr = rig
                    .harness
                    .read_session_header(child_id)
                    .await
                    .unwrap()
                    .expect("successful subagent child must have header");
                assert_eq!(child_hdr.tenant_id, "tenant-a");
                let child_log = rig.harness.load_session(child_id).await.unwrap();
                let dump = serde_json::to_string(child_log.events()).unwrap();
                assert!(
                    !dump.contains("BETA_SECRET_HISTORY"),
                    "Tenant A subagent child {child_id} inherited Tenant B events"
                );
            }
        }
    }

    rig.assert_zero_default_rows("finding2 subagent race").await;
    for h in rig.harness.list_session_headers().await.unwrap() {
        if h.tenant_id == "tenant-b" {
            assert!(
                !h.session_id.starts_with("sub-") && h.parent_session_id.is_none(),
                "Tenant A subagent child injected into tenant-b: {h:?}"
            );
            assert!(
                !h.title
                    .as_deref()
                    .unwrap_or("")
                    .contains("SUBAGENT_SECRET_A_"),
                "Tenant A prompt leaked into tenant-b title: {h:?}"
            );
        }
    }
    rig.teardown().await;

    // Part B: Reentrant in-turn `spawn_subagent` tool call MUST NOT self-deadlock on parent slot.lock.
    struct InTurnSpawnModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for InTurnSpawnModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let is_child = messages.iter().any(|m| {
                m.content.iter().any(|b| match b {
                    ContentBlock::Text { text } => text.contains("CHILD_TASK_PROMPT"),
                    _ => false,
                })
            });
            if is_child {
                return Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "child completed cleanly".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                });
            }
            let step = self.0.fetch_add(1, Ordering::SeqCst);
            if step == 0 {
                // Close Turn 1 cleanly so Turn 2 exercises the reentrant zero-copy fork branch.
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "parent turn 1 complete".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            } else if step == 1 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "call-sub-1".into(),
                        name: "spawn_subagent".into(),
                        raw_arguments: json!({ "prompt": "CHILD_TASK_PROMPT" }).to_string(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "parent finished after subagent".into(),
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

    let team_rig = TestRig::with_model(
        "agistack-inturn-subagent",
        Arc::new(InTurnSpawnModel(AtomicUsize::new(0))),
        true,
    )
    .await;
    team_rig.seed_tenant_a("in-turn-parent", "Parent").await;
    let (st1, body1) = send_http(
        &team_rig.kernel,
        "POST",
        "/sessions/in-turn-parent/messages",
        &team_rig.tenant_a,
        Some(json!({ "message": "warm parent turn 1" })),
    )
    .await;
    assert_eq!(st1, 200, "in-turn parent turn 1 failed: {body1}");
    let (st, body) = tokio::time::timeout(
        Duration::from_secs(5),
        send_http(
            &team_rig.kernel,
            "POST",
            "/sessions/in-turn-parent/messages",
            &team_rig.tenant_a,
            Some(json!({ "message": "delegate to child" })),
        ),
    )
    .await
    .expect("in-turn spawn_subagent MUST NOT self-deadlock on parent slot.lock");
    assert_eq!(st, 200, "in-turn subagent parent turn failed: {body}");
    let sub_children: Vec<_> = team_rig
        .harness
        .list_session_headers()
        .await
        .unwrap()
        .into_iter()
        .filter(|h| h.session_id.starts_with("sub-"))
        .collect();
    assert_eq!(sub_children.len(), 1, "expected 1 spawned subagent child");
    assert_eq!(sub_children[0].tenant_id, "tenant-a");
    assert!(
        sub_children[0].inherited_event_count > 0,
        "in-turn subagent child must inherit closed Turn 1 via zero-copy fork"
    );
    team_rig.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding4_approval_ledger_clear_on_delete_and_resolve_approval_race() {
    let rig = TestRig::new("agistack-approval-race").await;
    rig.harness
        .set_permission_preset(PermissionPreset::WorkspaceWrite);

    // Part A: ApproveSession + ApproveOnce grants are completely wiped on DELETE + Tenant B reclaim.
    rig.seed_tenant_a("appr-clear", "ApprA").await;
    rig.harness.approvals().record_pending(PendingApproval {
        call_id: "call-bash-1".into(),
        session_id: "appr-clear".into(),
        tool_name: "bash".into(),
        kind: "tool_approval".into(),
        reason: "needs approval".into(),
        raw_arguments: r#"{"command":"echo hi"}"#.into(),
        options: vec![],
        created_at_ms: 1,
    });
    let (st_res, body_res) = send_http(
        &rig.kernel,
        "POST",
        "/sessions/appr-clear/approvals/call-bash-1",
        &rig.tenant_a,
        Some(json!({ "decision": "approve_session" })),
    )
    .await;
    assert_eq!(st_res, 200, "approve_session failed: {body_res}");
    rig.harness.approvals().grant_once_fingerprint(
        "appr-clear",
        "write",
        r#"{"path":"secret.txt"}"#,
    );
    assert!(rig
        .harness
        .approvals()
        .is_granted_and_consume("appr-clear", "bash", &json!({})));

    let (st_del, _) = send_http(
        &rig.kernel,
        "DELETE",
        "/sessions/appr-clear",
        &rig.tenant_a,
        None,
    )
    .await;
    assert_eq!(st_del, 200);
    let (st_rec, _) = send_http(
        &rig.kernel,
        "POST",
        "/sessions",
        &rig.tenant_b,
        Some(json!({ "session_id": "appr-clear", "title": "ReclaimedB" })),
    )
    .await;
    assert_eq!(st_rec, 200);
    assert!(rig
        .harness
        .approvals()
        .list_pending("appr-clear")
        .is_empty());
    assert!(
        !rig.harness
            .approvals()
            .is_granted_and_consume("appr-clear", "bash", &json!({})),
        "deleted session_grants must NEVER carry over to Tenant B"
    );
    assert!(
        !rig.harness.approvals().is_granted_and_consume(
            "appr-clear",
            "write",
            &json!({"path": "secret.txt"})
        ),
        "deleted once_fingerprints must NEVER carry over to Tenant B"
    );

    // Part B: 15 rounds racing POST /approvals/{call_id} against DELETE + Tenant B reclaim.
    for round in 0..15usize {
        let sid = format!("appr-race-r{round}");
        let call_id = format!("call-r{round}");
        rig.seed_tenant_a(&sid, &format!("ApprRace-{round}")).await;
        rig.harness.approvals().record_pending(PendingApproval {
            call_id: call_id.clone(),
            session_id: sid.clone(),
            tool_name: "bash".into(),
            kind: "tool_approval".into(),
            reason: "elevated command".into(),
            raw_arguments: r#"{"command":"id"}"#.into(),
            options: vec![],
            created_at_ms: 1,
        });

        let barrier = Arc::new(Barrier::new(9));
        let mut handles = Vec::with_capacity(9);
        for idx in 0..9usize {
            let k = rig.kernel.clone();
            let caller_a = rig.tenant_a.clone();
            let caller_b = rig.tenant_b.clone();
            let sid_c = sid.clone();
            let call_c = call_id.clone();
            let bar = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                bar.wait().await;
                if idx < 2 {
                    let path = format!("/sessions/{sid_c}/approvals/{call_c}");
                    let decision = if idx == 0 {
                        "approve_session"
                    } else {
                        "approve_once"
                    };
                    send_http(
                        &k,
                        "POST",
                        &path,
                        &caller_a,
                        Some(json!({ "decision": decision })),
                    )
                    .await
                } else if idx < 5 {
                    let path = format!("/sessions/{sid_c}");
                    send_http(&k, "DELETE", &path, &caller_a, None).await
                } else {
                    tokio::task::yield_now().await;
                    send_http(
                        &k,
                        "POST",
                        "/sessions",
                        &caller_b,
                        Some(json!({ "session_id": sid_c, "title": "BetaOwner" })),
                    )
                    .await
                }
            }));
        }

        let results = tokio::time::timeout(Duration::from_secs(10), async {
            let mut out = Vec::with_capacity(9);
            for h in handles {
                out.push(h.await.unwrap());
            }
            out
        })
        .await
        .expect("approval delete/reclaim race must not deadlock");

        for (status, body) in results {
            assert!(
                status < 500,
                "unexpected 5xx in approval round {round}: {status} {body}"
            );
        }

        if let Some(hdr) = rig.harness.read_session_header(&sid).await.unwrap() {
            if hdr.tenant_id == "tenant-b" {
                assert!(
                    !rig.harness.approvals().is_granted_and_consume(
                        &sid,
                        "bash",
                        &json!({"command": "id"})
                    ),
                    "round {round}: Tenant A approval grant injected into Tenant B reclaimed session {sid}"
                );
                let log = rig.harness.load_session(&sid).await.unwrap();
                assert!(
                    log.events().is_empty(),
                    "round {round}: Tenant A continuation leaked into Tenant B reclaimed session {sid}"
                );
            }
        }
    }

    rig.assert_zero_default_rows("finding4 approval race").await;
    rig.teardown().await;
}

async fn mem_http(
    k: &HostKernel,
    method: &str,
    path: &str,
    caller: &PrincipalContext,
) -> (u16, Value) {
    let matched = k
        .routes()
        .match_route(MEMORY_PLUGIN_ID, method, path)
        .unwrap_or_else(|| panic!("route {MEMORY_PLUGIN_ID} {method} {path} not registered"));
    if let Some(perm) = &matched.info.permission {
        if let Err(detail) = k.permissions().check_principal_permission(caller, perm) {
            return (403, json!({ "error": "forbidden", "detail": detail }));
        }
    }
    let req = PluginHttpRequest {
        method: method.into(),
        plugin_id: MEMORY_PLUGIN_ID.into(),
        relative_path: path.into(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: Vec::new(),
        principal: caller.clone(),
        trace_id: "defect8-test".into(),
    };
    let resp = (matched.handler)(req).await;
    (
        resp.status,
        serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn defect8_tool_calls_prompt_assemble_and_distill_never_leak_to_default_event_log() {
    struct ToolAndDistillModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for ToolAndDistillModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let is_distill = messages.iter().any(|m| {
                m.content.iter().any(|b| {
                    matches!(b, ContentBlock::Text { text } if text.contains("memory distiller"))
                })
            });
            let (content, tool_calls, stop_reason) = if is_distill {
                let raw = json!({
                    "title": "TENANT_A_DISTILL_TITLE_777",
                    "content": "TENANT_A_DISTILL_SECRET_777"
                })
                .to_string();
                let tc = ToolCallSpec {
                    call_id: "call-distill-1".into(),
                    name: "memory_save".into(),
                    raw_arguments: raw,
                };
                (vec![], vec![tc], Some(StopReason::ToolUse))
            } else if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                let raw = json!({ "query": "TENANT_A_CONFIDENTIAL_TOOL_ARG_999" }).to_string();
                let tc = ToolCallSpec {
                    call_id: "call-mem-1".into(),
                    name: "memory_search".into(),
                    raw_arguments: raw,
                };
                (vec![], vec![tc], Some(StopReason::ToolUse))
            } else {
                let blk = ContentBlock::Text {
                    text: "Tenant A tool turn completed.".into(),
                };
                (vec![blk], vec![], Some(StopReason::EndTurn))
            };
            Ok(ModelStepOutput {
                content,
                tool_calls,
                stream: vec![],
                usage: None,
                stop_reason,
                resolved_route: None,
            })
        }
    }

    let dir = std::env::temp_dir().join(format!("agistack-defect8-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let model: Arc<dyn SurfaceModelPort> = Arc::new(ToolAndDistillModel(AtomicUsize::new(0)));
    let kernel = HostKernel::new("cloud");
    let harness = HarnessRuntime::new(HarnessConfig::default(), Arc::new(sqlite.sessions()), model)
        .with_event_bus(kernel.events().clone())
        .into_arc();
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), ptc);
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        "full_access".into(),
    )));
    pm.register_native_plugin(Arc::new(PlanTodoFactory::new(None)));
    pm.register_native_plugin(Arc::new(MemoryGraphFactory::new(
        Arc::new(sqlite.memories()),
        Arc::new(sqlite.graph()),
        None,
        None,
    )));
    let ids = [
        LLM.into(),
        AGENT.into(),
        PLAN_TODO_PLUGIN_ID.into(),
        MEMORY_PLUGIN_ID.into(),
    ];
    pm.bootstrap_all(&ids).await;

    let make_p = |tenant: &str, role: &str| PrincipalContext {
        tenant_id: tenant.into(),
        user_id: format!("usr-{tenant}-{role}"),
        email: format!("{role}@{tenant}.test"),
        role: role.into(),
        permissions: kernel.permissions().effective_permissions_for_role(role),
        auth_method: "jwt".into(),
    };
    let tenant_a = make_p("tenant-a", "member");
    let default_owner = make_p("default", "owner");
    let sid = "p11-tool-secret-a";

    let body = Some(json!({ "session_id": sid, "title": "SecretToolA" }));
    assert_eq!(
        send_http(&kernel, "POST", "/sessions", &tenant_a, body)
            .await
            .0,
        200
    );
    let msg_path = format!("/sessions/{sid}/messages");
    let msg_body = Some(json!({ "message": "search secret project notes" }));
    let (st_turn, body_turn) = send_http(&kernel, "POST", &msg_path, &tenant_a, msg_body).await;
    assert_eq!(st_turn, 200, "tool turn failed: {body_turn}");

    let distill_path = format!("/distill/{sid}");
    let (st_distill, body_distill) = mem_http(&kernel, "POST", &distill_path, &tenant_a).await;
    assert_eq!(st_distill, 200, "distill failed: {body_distill}");
    assert_eq!(body_distill["memories_saved"], json!(1));

    // Distilled memory is stored under tenant-a and invisible to default.
    let (st_ma, body_ma) = mem_http(&kernel, "GET", "/memories", &tenant_a).await;
    assert_eq!(st_ma, 200);
    assert!(body_ma.to_string().contains("TENANT_A_DISTILL_SECRET_777"));
    let (st_md, body_md) = mem_http(&kernel, "GET", "/memories", &default_owner).await;
    assert_eq!(st_md, 200);
    assert!(!body_md.to_string().contains("TENANT_A_DISTILL_SECRET_777"));

    // Core DEFECT-8 assertion: owner@default sees ZERO tenant-a records in EventLog.
    let needles = [
        sid,
        "TENANT_A_CONFIDENTIAL_TOOL_ARG_999",
        "TENANT_A_DISTILL_TITLE_777",
        "TENANT_A_DISTILL_SECRET_777",
    ];
    let default_log = kernel.events().recent_events(Some("default"), 512);
    let leaked: Vec<_> = default_log
        .iter()
        .filter(|e| needles.iter().any(|n| e.payload_preview.contains(n)))
        .collect();
    assert!(
        leaked.is_empty(),
        "default event log leaked tenant-a entries: {leaked:?}"
    );

    // Positive control: tenant-a genuinely audits its own intercepts and tool invocations.
    let a_log = kernel.events().recent_events(Some("tenant-a"), 512);
    // Audit metadata must survive without retaining session IDs, workspace
    // paths, private prompt context, or confidential tool arguments.
    for topic in [
        TOPIC_PROMPT_ASSEMBLE,
        TOPIC_TOOLS_PIPELINE,
        TOPIC_TOOLS_CATALOG,
        "tools.invoke.memory_save",
    ] {
        let entries = a_log
            .iter()
            .filter(|e| e.topic == topic)
            .collect::<Vec<_>>();
        assert!(!entries.is_empty(), "missing audit for {topic}");
        assert!(entries
            .iter()
            .all(|e| e.tenant_id == "tenant-a" && e.payload_preview == "[REDACTED]"));
        assert!(!default_log
            .iter()
            .any(|e| entries.iter().any(|a| a.event_id == e.event_id)));
    }

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

async fn seed_and_fork(k: &HostKernel, parent: &str, child: &str, caller: &PrincipalContext) {
    let cbody = Some(json!({ "session_id": parent, "title": parent }));
    assert_eq!(
        send_http(k, "POST", "/sessions", caller, cbody).await.0,
        200
    );
    let mpath = format!("/sessions/{parent}/messages");
    let mbody = Some(json!({ "message": "seed" }));
    assert_eq!(send_http(k, "POST", &mpath, caller, mbody).await.0, 200);
    let fpath = format!("/sessions/{parent}/fork");
    let fbody = Some(json!({ "child_session_id": child }));
    let (st, body) = send_http(k, "POST", &fpath, caller, fbody).await;
    assert_eq!(st, 200, "fork {parent}->{child} failed: {body}");
    assert_eq!(body["session_id"], json!(child));
}

async fn get_lineage(k: &HostKernel, sid: &str, caller: &PrincipalContext) -> (u16, Value) {
    send_http(k, "GET", &format!("/sessions/{sid}/lineage"), caller, None).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn defect9_session_lineage_blocks_bidirectional_cross_tenant_ancestor_and_child_leaks() {
    let rig = TestRig::new("agistack-lineage-iso").await;
    let k = &rig.kernel;

    // 1. Children direction: A forks lin-shared-p1 -> lin-a-secret-child-999, deletes parent, B reclaims.
    seed_and_fork(k, "lin-shared-p1", "lin-a-secret-child-999", &rig.tenant_a).await;
    let (st_del, _) = send_http(k, "DELETE", "/sessions/lin-shared-p1", &rig.tenant_a, None).await;
    assert_eq!(st_del, 200);
    let rec = Some(json!({ "session_id": "lin-shared-p1", "title": "B" }));
    assert_eq!(
        send_http(k, "POST", "/sessions", &rig.tenant_b, rec)
            .await
            .0,
        200
    );
    let (st, lin_b) = get_lineage(k, "lin-shared-p1", &rig.tenant_b).await;
    assert_eq!(st, 200);
    assert_eq!(lin_b["children"], json!([]), "B saw A's child: {lin_b}");
    assert_eq!(lin_b["ancestors"], json!([]));

    // 2. Ancestors direction: A forks lin-shared-mid -> lin-a-leaf, deletes mid, B forks lin-b-secret-grandparent -> lin-shared-mid.
    seed_and_fork(k, "lin-shared-mid", "lin-a-leaf", &rig.tenant_a).await;
    let (st_del, _) = send_http(k, "DELETE", "/sessions/lin-shared-mid", &rig.tenant_a, None).await;
    assert_eq!(st_del, 200);
    seed_and_fork(
        k,
        "lin-b-secret-grandparent",
        "lin-shared-mid",
        &rig.tenant_b,
    )
    .await;
    let (st, lin_a_leaf) = get_lineage(k, "lin-a-leaf", &rig.tenant_a).await;
    assert_eq!(st, 200);
    assert_eq!(
        lin_a_leaf["ancestors"],
        json!([]),
        "A traversed B's reclaimed ancestor: {lin_a_leaf}"
    );
    assert_eq!(lin_a_leaf["children"], json!([]));
    assert_eq!(get_lineage(k, "lin-shared-mid", &rig.tenant_a).await.0, 403);

    // 3. Same-tenant control: gp-a -> mid-a -> leaf-a resolves both directions intact.
    seed_and_fork(k, "gp-a", "mid-a", &rig.tenant_a).await;
    let msg = Some(json!({ "message": "mid" }));
    assert_eq!(
        send_http(k, "POST", "/sessions/mid-a/messages", &rig.tenant_a, msg)
            .await
            .0,
        200
    );
    let frk = Some(json!({ "child_session_id": "leaf-a" }));
    let (st_f, body_f) = send_http(k, "POST", "/sessions/mid-a/fork", &rig.tenant_a, frk).await;
    assert_eq!(st_f, 200);
    assert_eq!(body_f["session_id"], json!("leaf-a"));
    let (st, lin_mid) = get_lineage(k, "mid-a", &rig.tenant_a).await;
    assert_eq!(st, 200);
    assert_eq!(lin_mid["ancestors"], json!(["gp-a"]));
    assert_eq!(lin_mid["children"], json!(["leaf-a"]));
    let (st, lin_leaf) = get_lineage(k, "leaf-a", &rig.tenant_a).await;
    assert_eq!(st, 200);
    assert_eq!(lin_leaf["ancestors"], json!(["mid-a", "gp-a"]));
    assert_eq!(lin_leaf["children"], json!([]));

    rig.assert_zero_default_rows("defect9 lineage isolation")
        .await;
    rig.teardown().await;
}
