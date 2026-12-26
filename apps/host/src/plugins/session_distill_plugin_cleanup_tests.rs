//! Regression tests closing Iteration 7 converged security defects:
//! - DEFECT-10 (Distill TOCTOU): `distill_session_memory_for_tenant` under
//!   concurrent `DELETE` / cross-tenant reclaim never leaks to `"default"` or
//!   `"tenant-b"` and never returns HTTP `5xx`.
//! - DEFECT-10 (Audit Wipe) & DEFECT-11 / DEFECT-12 (Plugin Cache Wipe):
//!   `DELETE /sessions/{sid}` wipes `audit_events` + `AuditLogService` and
//!   synchronously notifies `agistack.plan-todo`, `agistack.deliverables`, and
//!   `agistack.orchestration` via `TOPIC_AGENT_SESSION_DELETED`, verified both
//!   before and after full simulated host restart (plus forged-event rejection).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, StopReason, ToolCallSpec,
};
use agistack_core::ports::{CoreResult, GraphStore, MemoryRepository};
use agistack_harness::event_contracts::TOPIC_AGENT_SESSION_DELETED;
use agistack_harness::{HarnessConfig, HarnessRuntime};
use agistack_orchestration_plugin::JobsService;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::{Barrier, Notify};

use super::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID as AGENT};
use super::deliverables::{DeliverablesFactory, DELIVERABLES_PLUGIN_ID as DELIV};
use super::orchestration::{OrchestrationFactory, PLUGIN_ID as ORCH};
use super::plan_todo::{PlanTodoFactory, PLUGIN_ID as PLAN};
use super::test_support::TestLlmCapabilityFactory;
use crate::adapters::SqliteScopedStorageAdapter;
use crate::wiring::{SqliteAuditAdapter, SqliteScheduleAdapter, SqliteStateAdapter};
use agistack_guest_adapters::memory_graph::{MemoryGraphFactory, MEMORY_PLUGIN_ID as MEMORY};
use agistack_llm_router::LLM_PLUGIN_ID as LLM;
use agistack_observability::{ObservabilityFactory, OBSERVABILITY_PLUGIN_ID as OBS};

async fn call_plugin(
    k: &HostKernel,
    plugin_id: &str,
    method: &str,
    path: &str,
    query: &[(&str, &str)],
    caller: &PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    let matched = k
        .routes()
        .match_route(plugin_id, method, path)
        .unwrap_or_else(|| panic!("route {plugin_id} {method} {path} not registered"));
    if let Some(perm) = &matched.info.permission {
        if let Err(detail) = k.permissions().check_principal_permission(caller, perm) {
            return (403, json!({ "error": "forbidden", "detail": detail }));
        }
    }
    let req = PluginHttpRequest {
        method: method.into(),
        plugin_id: plugin_id.into(),
        relative_path: path.into(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: query
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal: caller.clone(),
        trace_id: "cleanup-test".into(),
    };
    let resp = (matched.handler)(req).await;
    (
        resp.status,
        serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null),
    )
}

async fn get(k: &HostKernel, p: &str, path: &str, c: &PrincipalContext) -> (u16, Value) {
    call_plugin(k, p, "GET", path, &[], c, None).await
}

async fn get_q(
    k: &HostKernel,
    p: &str,
    path: &str,
    q: &[(&str, &str)],
    c: &PrincipalContext,
) -> (u16, Value) {
    call_plugin(k, p, "GET", path, q, c, None).await
}

async fn create_sess(k: &HostKernel, c: &PrincipalContext, sid: &str) -> u16 {
    call_plugin(
        k,
        AGENT,
        "POST",
        "/sessions",
        &[],
        c,
        Some(json!({ "session_id": sid })),
    )
    .await
    .0
}

async fn send_msg(k: &HostKernel, c: &PrincipalContext, sid: &str, msg: &str) -> u16 {
    call_plugin(
        k,
        AGENT,
        "POST",
        &format!("/sessions/{sid}/messages"),
        &[],
        c,
        Some(json!({ "message": msg })),
    )
    .await
    .0
}

async fn del_sess(k: &HostKernel, c: &PrincipalContext, sid: &str) -> (u16, Value) {
    call_plugin(
        k,
        AGENT,
        "DELETE",
        &format!("/sessions/{sid}"),
        &[],
        c,
        None,
    )
    .await
}

async fn distill_http(k: &HostKernel, c: &PrincipalContext, sid: &str) -> (u16, Value) {
    call_plugin(k, MEMORY, "POST", &format!("/distill/{sid}"), &[], c, None).await
}

fn principal(k: &HostKernel, tenant: &str, role: &str) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant.into(),
        user_id: format!("usr-{tenant}-{role}"),
        email: format!("{role}@{tenant}.test"),
        role: role.into(),
        permissions: k.permissions().effective_permissions_for_role(role),
        auth_method: "jwt".into(),
    }
}

fn tc(id: &str, name: &str, args: Value) -> ToolCallSpec {
    ToolCallSpec {
        call_id: id.into(),
        name: name.into(),
        raw_arguments: args.to_string(),
    }
}

struct CloudStack {
    kernel: HostKernel,
    harness: Arc<HarnessRuntime>,
    _pm: Arc<PluginManager>,
    sqlite: SqliteStore,
    orch_jobs: JobsService,
}

impl CloudStack {
    async fn boot(dir: &Path, model: Arc<dyn SurfaceModelPort>) -> Self {
        let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
        let kernel = HostKernel::new("cloud");
        kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));
        let harness =
            HarnessRuntime::new(HarnessConfig::default(), Arc::new(sqlite.sessions()), model)
                .with_event_bus(kernel.events().clone())
                .with_audit_persistence(Arc::new(SqliteAuditAdapter(sqlite.state())))
                .unwrap()
                .into_arc();
        let pm = PluginManager::new(
            "cloud",
            dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        let st = Arc::new(SqliteStateAdapter(sqlite.state()));
        let sched = Arc::new(SqliteScheduleAdapter(sqlite.schedules()));
        let orch = Arc::new(OrchestrationFactory::new(
            Some(Arc::clone(&st) as _),
            Some(sched),
        ));
        let orch_jobs = orch.jobs();

        pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
        pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            Arc::clone(&harness),
            "full_access".into(),
        )));
        pm.register_native_plugin(Arc::new(PlanTodoFactory::new(Some(Arc::clone(&st) as _))));
        pm.register_native_plugin(orch);
        pm.register_native_plugin(Arc::new(DeliverablesFactory::new(
            dir.to_path_buf(),
            Some(st),
        )));
        pm.register_native_plugin(Arc::new(MemoryGraphFactory::new(
            Arc::new(sqlite.memories()),
            Arc::new(sqlite.graph()),
            None,
            None,
        )));
        pm.register_native_plugin(Arc::new(ObservabilityFactory));

        let ids = [LLM, AGENT, PLAN, ORCH, DELIV, MEMORY, OBS].map(str::to_string);
        pm.bootstrap_all(&ids).await;
        Self {
            kernel,
            harness,
            _pm: pm,
            sqlite,
            orch_jobs,
        }
    }
}

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defect10_distill_delete_and_reclaim_race_never_leaks_to_default_or_tenant_b() {
    struct GatedDistillModel {
        gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    }

    #[async_trait]
    impl SurfaceModelPort for GatedDistillModel {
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
            if !is_distill {
                return Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "recorded secret turn".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                });
            }
            let gate_pair = self.gate.lock().unwrap().take();
            if let Some((entered, release)) = gate_pair {
                entered.notify_one();
                release.notified().await;
            }
            let secret = messages
                .iter()
                .flat_map(|m| m.content.iter())
                .find_map(|b| match b {
                    ContentBlock::Text { text } if text.contains("RACE_DISTILL_SECRET") => {
                        Some(text.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| "RACE_DISTILL_SECRET_DEFAULT".into());
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![
                    tc(
                        "c-mem",
                        "memory_save",
                        json!({ "title": "Distilled Secret", "content": secret }),
                    ),
                    tc(
                        "c-gr",
                        "graph_upsert",
                        json!({
                            "source": "SecretVaultA",
                            "relation": "STORES",
                            "target": "RACE_DISTILL_SECRET_EDGE"
                        }),
                    ),
                ],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        }
    }

    let dir = temp_dir("agistack-defect10-race");
    let model = Arc::new(GatedDistillModel {
        gate: Mutex::new(None),
    });
    let stack = CloudStack::boot(&dir, Arc::clone(&model) as _).await;
    let k = &stack.kernel;
    let ta = principal(k, "tenant-a", "member");
    let tb = principal(k, "tenant-b", "member");

    // 1. Deleted session fails closed for both untyped & tenant-fenced distill.
    let e1 = stack
        .harness
        .distill_session_memory("missing-sid")
        .await
        .unwrap_err();
    assert!(e1.to_string().contains("was deleted"), "got: {e1}");
    let e2 = stack
        .harness
        .distill_session_memory_for_tenant("missing-sid", "tenant-a")
        .await
        .unwrap_err();
    assert!(e2.to_string().contains("was deleted"), "got: {e2}");

    // 2. Foreign-reclaimed session fails closed with "tenant ownership changed".
    assert_eq!(create_sess(k, &tb, "owned-b").await, 200);
    let e3 = stack
        .harness
        .distill_session_memory_for_tenant("owned-b", "tenant-a")
        .await
        .unwrap_err();
    assert!(
        e3.to_string().contains("tenant ownership changed"),
        "got: {e3}"
    );

    // 3. Deterministic mid-LLM delete-only (404) & delete+reclaim (403) TOCTOU checks.
    for reclaim_by_b in [false, true] {
        let sid = if reclaim_by_b {
            "mid-reclaim"
        } else {
            "mid-delete"
        };
        assert_eq!(create_sess(k, &ta, sid).await, 200);
        assert_eq!(
            send_msg(k, &ta, sid, &format!("RACE_DISTILL_SECRET_{sid}")).await,
            200
        );

        let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        *model.gate.lock().unwrap() = Some((Arc::clone(&entered), Arc::clone(&release)));
        let (kd, ad, sd) = (k.clone(), ta.clone(), sid.to_string());
        let task = tokio::spawn(async move { distill_http(&kd, &ad, &sd).await });

        entered.notified().await;
        let (dst, dbody) = del_sess(k, &ta, sid).await;
        assert_eq!((dst, dbody["deleted"].as_bool()), (200, Some(true)));
        if reclaim_by_b {
            assert_eq!(create_sess(k, &tb, sid).await, 200);
        }
        release.notify_one();
        let (st, body) = task.await.unwrap();
        assert_eq!(
            st,
            if reclaim_by_b { 403 } else { 404 },
            "mid-LLM {sid}: {body}"
        );
        assert!(stack.harness.audit().list(None, Some(sid), 10).is_empty());
    }

    // 4. Multi-thread Barrier race (20 rounds): POST /distill vs DELETE + Tenant B reclaim.
    for round in 0..20usize {
        let sid = format!("distill-race-{round}");
        assert_eq!(create_sess(k, &ta, &sid).await, 200);
        assert_eq!(
            send_msg(k, &ta, &sid, &format!("RACE_DISTILL_SECRET_{round}")).await,
            200
        );

        let bar = Arc::new(Barrier::new(3));
        let (b1, b2, b3) = (Arc::clone(&bar), Arc::clone(&bar), Arc::clone(&bar));
        let (k1, k2, k3) = (k.clone(), k.clone(), k.clone());
        let (a1, a2, pb) = (ta.clone(), ta.clone(), tb.clone());
        let (s1, s2, s3) = (sid.clone(), sid.clone(), sid.clone());

        let t1 = tokio::spawn(async move {
            b1.wait().await;
            distill_http(&k1, &a1, &s1).await
        });
        let t2 = tokio::spawn(async move {
            b2.wait().await;
            del_sess(&k2, &a2, &s2).await
        });
        let t3 = tokio::spawn(async move {
            b3.wait().await;
            create_sess(&k3, &pb, &s3).await
        });

        let ((st1, b1v), (st2, _), st3) = tokio::join!(
            async { t1.await.unwrap() },
            async { t2.await.unwrap() },
            async { t3.await.unwrap() }
        );
        assert!(
            matches!(st1, 200 | 403 | 404),
            "round {round} distill 5xx: {st1} {b1v}"
        );
        assert_eq!(st2, 200);
        assert!(matches!(st3, 200 | 409));
    }

    // Assert ZERO leaks into "default" or "tenant-b" across memories, graph, and EventBus log.
    let (mems, graph) = (stack.sqlite.memories(), stack.sqlite.graph());
    for tid in ["default", "tenant-b"] {
        assert!(
            mems.list_by_project(tid, 100, 0).await.unwrap().is_empty(),
            "mem leak {tid}"
        );
        let (nodes, edges) = graph.project_slice(tid).await.unwrap();
        assert!(nodes.is_empty() && edges.is_empty(), "graph leak {tid}");
        let leaks: Vec<_> = k
            .events()
            .recent_events(Some(tid), 512)
            .into_iter()
            .filter(|e| {
                e.user_id == "session-distill"
                    || e.payload_preview.contains("RACE_DISTILL_SECRET")
                    || e.payload_preview.contains("SecretVaultA")
            })
            .collect();
        assert!(leaks.is_empty(), "EventLog leak into {tid}: {leaks:?}");
    }

    stack.kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn defect10_and_11_delete_reclaim_wipes_audit_and_all_plugin_caches_including_restart() {
    struct SeedAndCaptureModel {
        step: AtomicUsize,
        prompts: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl SurfaceModelPort for SeedAndCaptureModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let flat = messages
                .iter()
                .flat_map(|m| m.content.iter())
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            self.prompts.lock().unwrap().push(flat.clone());
            if flat.contains("memory distiller") {
                return Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![tc(
                        "c-skip",
                        "skip_distillation",
                        json!({ "rationale": "TENANT_A_SECRET_AUDIT_RATIONALE_999" }),
                    )],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                });
            }
            if flat.contains("SEED_ALL_PLUGIN_STATE_A")
                && self.step.fetch_add(1, Ordering::SeqCst) == 0
            {
                return Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![
                        tc(
                            "c-plan",
                            "submit_plan",
                            json!({
                                "title": "TENANT_A_SECRET_PLAN_TITLE",
                                "content_markdown": "TENANT_A_SECRET_PLAN_BODY_555"
                            }),
                        ),
                        tc(
                            "c-todo",
                            "todo_write",
                            json!({ "items": [{
                            "id": "t1",
                            "content": "TENANT_A_SECRET_TODO_ITEM",
                            "status": "in_progress"
                        }] }),
                        ),
                        tc(
                            "c-deliv",
                            "present_deliverable",
                            json!({
                                "title": "TENANT_A_SECRET_DELIVERABLE",
                                "kind": "markdown",
                                "content": "TENANT_A_SECRET_DELIV_CONTENT_666"
                            }),
                        ),
                        tc(
                            "c-goal",
                            "goal_set",
                            json!({
                                "title": "TENANT_A_SECRET_GOAL_TITLE",
                                "acceptance_criteria": ["TENANT_A_SECRET_GOAL_CRITERIA_777"]
                            }),
                        ),
                    ],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                });
            }
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "turn ok".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let dir = temp_dir("agistack-defect10-11-restart");
    let sid = "reclaim-all-plugins-1";

    // Boot 1: seed every surface, verify forged delete ignored, delete, reclaim, verify clean.
    {
        let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
        let model = Arc::new(SeedAndCaptureModel {
            step: AtomicUsize::new(0),
            prompts: Arc::clone(&prompts),
        });
        let stack = CloudStack::boot(&dir, model).await;
        let k = &stack.kernel;
        let ta = principal(k, "tenant-a", "member");
        let tb = principal(k, "tenant-b", "member");

        assert_eq!(create_sess(k, &ta, sid).await, 200);
        let mode_req = Some(json!({ "mode": "plan" }));
        assert_eq!(
            call_plugin(
                k,
                PLAN,
                "PUT",
                &format!("/sessions/{sid}/mode"),
                &[],
                &ta,
                mode_req
            )
            .await
            .0,
            200
        );
        assert_eq!(send_msg(k, &ta, sid, "SEED_ALL_PLUGIN_STATE_A").await, 200);
        stack.orch_jobs.register_job(sid, "TENANT_A_SECRET_JOB");
        let sched_body = json!({
            "scope_id": sid,
            "title": "TENANT_A_SECRET_SCHEDULE",
            "prompt": "do not fire after delete",
            "kind": "every",
            "interval_secs": 3600
        });
        assert_eq!(
            call_plugin(k, ORCH, "POST", "/schedules", &[], &ta, Some(sched_body))
                .await
                .0,
            200
        );
        assert_eq!(distill_http(k, &ta, sid).await.0, 200);

        // Positive control: verify Tenant A sees every seeded surface.
        assert_seeded_present(k, &ta, sid).await;

        // Forged `TOPIC_AGENT_SESSION_DELETED` from an untrusted plugin MUST be ignored.
        k.events()
            .publish(EventEnvelope::new(
                TOPIC_AGENT_SESSION_DELETED,
                "evil.forged-plugin",
                &ta,
                json!({ "session_id": sid, "tenant_id": "tenant-a" }),
            ))
            .await;
        assert_seeded_present(k, &ta, sid).await;

        // Genuine DELETE by Tenant A wipes SQLite + AuditLogService + all 3 plugins synchronously.
        let (dst, dbody) = del_sess(k, &ta, sid).await;
        assert_eq!((dst, dbody["deleted"].as_bool()), (200, Some(true)));
        assert!(k
            .events()
            .recent_events(Some("default"), 256)
            .iter()
            .all(|e| e.topic != TOPIC_AGENT_SESSION_DELETED));
        assert!(k
            .events()
            .recent_events(Some("tenant-a"), 256)
            .iter()
            .any(|e| e.topic == TOPIC_AGENT_SESSION_DELETED && e.source_plugin == AGENT));

        // Tenant B reclaims `sid` -> verify 100% clean BEFORE restart.
        assert_eq!(create_sess(k, &tb, sid).await, 200);
        prompts.lock().unwrap().clear();
        assert_clean_reclaimed_session(k, &tb, sid, &prompts).await;
        stack.kernel.dispose().await;
    }

    // Boot 2: Full simulated restart against the exact same on-disk SQLite DB.
    {
        let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
        let model = Arc::new(SeedAndCaptureModel {
            step: AtomicUsize::new(10),
            prompts: Arc::clone(&prompts),
        });
        let stack = CloudStack::boot(&dir, model).await;
        let k = &stack.kernel;
        let tb = principal(k, "tenant-b", "member");
        let sa = principal(k, "default", "superadmin");

        assert_clean_reclaimed_session(k, &tb, sid, &prompts).await;
        assert_eq!(
            get_q(k, ORCH, "/schedules", &[("scope", sid)], &sa).await,
            (200, json!([]))
        );
        stack.kernel.dispose().await;
    }

    let _ = std::fs::remove_dir_all(&dir);
}

async fn assert_seeded_present(k: &HostKernel, ta: &PrincipalContext, sid: &str) {
    assert_eq!(
        get(k, PLAN, &format!("/sessions/{sid}/mode"), ta).await.1["mode"],
        "plan"
    );
    assert_eq!(
        get(k, PLAN, &format!("/sessions/{sid}/plan"), ta).await.1["title"],
        "TENANT_A_SECRET_PLAN_TITLE"
    );
    assert_eq!(
        get(k, PLAN, &format!("/sessions/{sid}/todos"), ta)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        get(k, DELIV, &format!("/sessions/{sid}/deliverables"), ta)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        get(k, ORCH, &format!("/goals/{sid}"), ta).await.1["title"],
        "TENANT_A_SECRET_GOAL_TITLE"
    );
    assert_eq!(
        get_q(k, ORCH, "/jobs", &[("session_id", sid)], ta)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        get_q(k, ORCH, "/schedules", &[("scope", sid)], ta)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        get_q(k, OBS, "/audit", &[("limit", "100")], ta)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

async fn assert_clean_reclaimed_session(
    k: &HostKernel,
    tb: &PrincipalContext,
    sid: &str,
    prompts: &Arc<Mutex<Vec<String>>>,
) {
    assert_eq!(
        get(k, PLAN, &format!("/sessions/{sid}/mode"), tb).await,
        (200, json!({ "mode": "execute" }))
    );
    assert_eq!(
        get(k, PLAN, &format!("/sessions/{sid}/plan"), tb).await,
        (200, Value::Null)
    );
    assert_eq!(
        get(k, PLAN, &format!("/sessions/{sid}/todos"), tb).await,
        (200, json!([]))
    );
    assert_eq!(
        get(k, DELIV, &format!("/sessions/{sid}/deliverables"), tb).await,
        (200, json!([]))
    );
    assert_eq!(
        get(k, ORCH, &format!("/goals/{sid}"), tb).await,
        (200, Value::Null)
    );
    assert_eq!(
        get_q(k, ORCH, "/jobs", &[("session_id", sid)], tb).await,
        (200, json!([]))
    );
    assert_eq!(
        get_q(k, ORCH, "/schedules", &[("scope", sid)], tb).await,
        (200, json!([]))
    );
    assert_eq!(
        get_q(k, OBS, "/audit", &[("limit", "100")], tb).await,
        (200, json!([]))
    );
    let (sum_st, sum_val) = get(k, OBS, "/summary", tb).await;
    assert_eq!(
        (sum_st, sum_val["audit_events_count"].as_u64()),
        (200, Some(0))
    );

    assert_eq!(send_msg(k, tb, sid, "TENANT_B_CLEAN_TURN").await, 200);
    let all_prompts = prompts.lock().unwrap().join("\n");
    for forbidden in [
        "PLAN MODE",
        "TENANT_A_SECRET_GOAL_TITLE",
        "TENANT_A_SECRET_GOAL_CRITERIA_777",
        "TENANT_A_SECRET_PLAN_TITLE",
        "TENANT_A_SECRET_PLAN_BODY_555",
        "TENANT_A_SECRET_TODO_ITEM",
        "TENANT_A_SECRET_DELIVERABLE",
        "TENANT_A_SECRET_AUDIT_RATIONALE_999",
    ] {
        assert!(
            !all_prompts.contains(forbidden),
            "leaked Tenant A marker '{forbidden}'"
        );
    }
}

#[path = "orchestration_private_tests.rs"]
mod orchestration_private_tests;
