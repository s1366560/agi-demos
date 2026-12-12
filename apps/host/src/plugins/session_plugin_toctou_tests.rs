//! Iteration 9 regression tests closing all 4 converged findings:
//! 1. BLOCKING-1: Serialized `POST /sessions` & custom-`child_id` `POST /fork`
//!    against `DELETE /sessions/{sid}` under production plugin registration order.
//! 2. DEFECT-12: Deterministic tenant schedule squatting (`schedule_list` /
//!    `schedule_cancel`), `tenant:` namespace isolation, & same-name delete safety.
//! 3. DEFECT-13 + DEFECT-14: High-contention 4x `PUT /mode` + 4x `POST /schedules`
//!    vs `DELETE` + Tenant B reclaim + full simulated restart.
//! 4. DEFECT-15: `POST /plan/approve` vs `DELETE` never resurrects deleted sessions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason, ToolCallSpec,
};
use agistack_core::ports::CoreResult;
use agistack_harness::event_contracts::{tool_invoke_topic, TOPIC_AGENT_CMD_SEND};
use agistack_harness::{HarnessConfig, HarnessRuntime, JobsService};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext, RuntimeError,
};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Barrier;

use super::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID as AGENT};
use super::deliverables_team::{DeliverablesFactory, DELIVERABLES_PLUGIN_ID as DELIV};
use super::llm_and_tools::SharedModelSlot;
use super::memory_observability::{MemoryGraphFactory, MEMORY_PLUGIN_ID as MEMORY};
use super::observability::{ObservabilityFactory, OBSERVABILITY_PLUGIN_ID as OBS};
use super::orchestration::{OrchestrationFactory, PLUGIN_ID as ORCH};
use super::plan_todo::{PlanTodoFactory, PLUGIN_ID as PLAN};
use super::SqliteScopedStorageAdapter;
use crate::wiring::{SqliteAuditAdapter, SqliteScheduleAdapter, SqliteStateAdapter};

struct TestStack {
    kernel: HostKernel,
    harness: Arc<HarnessRuntime>,
    _pm: Arc<PluginManager>,
    orch_jobs: JobsService,
}

impl TestStack {
    async fn boot(dir: &Path, model: Arc<dyn SurfaceModelPort>) -> Self {
        let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
        let kernel = HostKernel::new("cloud");
        kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));
        let slot = SharedModelSlot {
            inner: Arc::new(RwLock::new((
                "local".into(),
                "mock".into(),
                Arc::clone(&model),
                false,
            ))),
        };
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

        // Production registration order: PlanTodo -> Orchestration -> Deliverables.
        pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            Arc::clone(&harness),
            slot,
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

        pm.bootstrap_all(&[AGENT, PLAN, ORCH, DELIV, MEMORY, OBS].map(str::to_string))
            .await;
        Self {
            kernel,
            harness,
            _pm: pm,
            orch_jobs,
        }
    }
}

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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

async fn req(
    k: &HostKernel,
    plugin: &str,
    method: &str,
    path: &str,
    q: &[(&str, &str)],
    caller: &PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    let m = k
        .routes()
        .match_route(plugin, method, path)
        .unwrap_or_else(|| panic!("route {plugin} {method} {path} not registered"));
    if let Some(perm) = &m.info.permission {
        if let Err(detail) = k.permissions().check_principal_permission(caller, perm) {
            return (403, json!({ "error": "forbidden", "detail": detail }));
        }
    }
    let http = PluginHttpRequest {
        method: method.into(),
        plugin_id: plugin.into(),
        relative_path: path.into(),
        full_path: m.info.full_path.clone(),
        path_params: m.path_params,
        query: q.iter().map(|(a, b)| ((*a).into(), (*b).into())).collect(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal: caller.clone(),
        trace_id: "toctou-test".into(),
    };
    let resp = (m.handler)(http).await;
    (
        resp.status,
        serde_json::from_slice(&resp.body).unwrap_or(Value::Null),
    )
}

async fn get(k: &HostKernel, p: &str, path: &str, c: &PrincipalContext) -> (u16, Value) {
    req(k, p, "GET", path, &[], c, None).await
}

async fn get_q(
    k: &HostKernel,
    p: &str,
    path: &str,
    q: &[(&str, &str)],
    c: &PrincipalContext,
) -> (u16, Value) {
    req(k, p, "GET", path, q, c, None).await
}

async fn post(k: &HostKernel, p: &str, path: &str, c: &PrincipalContext, b: Value) -> (u16, Value) {
    req(k, p, "POST", path, &[], c, Some(b)).await
}

async fn put(k: &HostKernel, p: &str, path: &str, c: &PrincipalContext, b: Value) -> (u16, Value) {
    req(k, p, "PUT", path, &[], c, Some(b)).await
}

async fn del(k: &HostKernel, p: &str, path: &str, c: &PrincipalContext) -> (u16, Value) {
    req(k, p, "DELETE", path, &[], c, None).await
}

async fn create_sess(k: &HostKernel, c: &PrincipalContext, sid: &str) -> u16 {
    post(k, AGENT, "/sessions", c, json!({ "session_id": sid }))
        .await
        .0
}

async fn send_msg(k: &HostKernel, c: &PrincipalContext, sid: &str, msg: &str) -> u16 {
    post(
        k,
        AGENT,
        &format!("/sessions/{sid}/messages"),
        c,
        json!({ "message": msg }),
    )
    .await
    .0
}

async fn invoke_tool(
    k: &HostKernel,
    tool: &str,
    caller: &PrincipalContext,
    sid: &str,
    args: Value,
) -> Result<Value, RuntimeError> {
    k.events()
        .request(EventEnvelope::new(
            tool_invoke_topic(tool),
            "agistack.agent-runtime",
            caller,
            json!({ "session_id": sid, "arguments": args }),
        ))
        .await
}

async fn set_mode(k: &HostKernel, c: &PrincipalContext, sid: &str, mode: &str) -> u16 {
    put(
        k,
        PLAN,
        &format!("/sessions/{sid}/mode"),
        c,
        json!({ "mode": mode }),
    )
    .await
    .0
}

fn tc(id: &str, name: &str, args: Value) -> ToolCallSpec {
    ToolCallSpec {
        call_id: id.into(),
        name: name.into(),
        raw_arguments: args.to_string(),
    }
}

fn tool_step(tool_calls: Vec<ToolCallSpec>) -> CoreResult<ModelStepOutput> {
    Ok(ModelStepOutput {
        content: vec![],
        tool_calls,
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::ToolUse),
        resolved_route: None,
    })
}

struct SeedToolModel {
    counter: AtomicUsize,
}

#[async_trait]
impl SurfaceModelPort for SeedToolModel {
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
        let has_tool = messages.iter().any(|m| m.role == DerivedRole::Tool);
        if flat.contains("memory distiller") {
            return tool_step(vec![tc(
                "c-skip",
                "skip_distillation",
                json!({ "rationale": "TENANT_A_TOCTOU_AUDIT_SECRET" }),
            )]);
        }
        if flat.contains("SEED_ALL_SURFACES") && !has_tool {
            let n = self.counter.fetch_add(1, Ordering::SeqCst);
            return tool_step(vec![
                tc(
                    &format!("p-{n}"),
                    "submit_plan",
                    json!({ "title": format!("SECRET_PLAN_{n}"), "content_markdown": "body" }),
                ),
                tc(
                    &format!("t-{n}"),
                    "todo_write",
                    json!({ "items": [{ "id": "1", "content": format!("SECRET_TODO_{n}"), "status": "pending" }] }),
                ),
                tc(
                    &format!("d-{n}"),
                    "present_deliverable",
                    json!({ "title": format!("SECRET_DELIV_{n}"), "kind": "markdown", "content": "secret" }),
                ),
                tc(
                    &format!("g-{n}"),
                    "goal_set",
                    json!({ "title": format!("SECRET_GOAL_{n}"), "acceptance_criteria": ["c1"] }),
                ),
            ]);
        }
        if flat.contains("SEED_PLAN_ONLY") && !has_tool {
            let n = self.counter.fetch_add(1, Ordering::SeqCst);
            return tool_step(vec![tc(
                &format!("po-{n}"),
                "submit_plan",
                json!({ "title": format!("APPROVE_PLAN_{n}"), "content_markdown": "steps" }),
            )]);
        }
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text { text: "ack".into() }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

async fn assert_zero_leaks(k: &HostKernel, tb: &PrincipalContext, sid: &str) {
    assert_eq!(
        get(k, DELIV, &format!("/sessions/{sid}/deliverables"), tb).await,
        (200, json!([]))
    );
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
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking1_delete_vs_reclaim_and_custom_fork_never_leaks_plugin_caches() {
    let dir = temp_dir("agistack-blocking1-race");
    let model = Arc::new(SeedToolModel {
        counter: AtomicUsize::new(0),
    });
    let stack = TestStack::boot(&dir, model).await;
    let k = &stack.kernel;
    let ta = principal(k, "tenant-a", "member");
    let tb = principal(k, "tenant-b", "member");

    let parent_b = "parent-b-fork-src";
    assert_eq!(create_sess(k, &tb, parent_b).await, 200);
    assert_eq!(send_msg(k, &tb, parent_b, "seed parent turn").await, 200);

    for round in 0..20usize {
        let sid = format!("reclaim-b1-{round}");
        assert_eq!(create_sess(k, &ta, &sid).await, 200);
        assert_eq!(set_mode(k, &ta, &sid, "plan").await, 200);
        assert_eq!(send_msg(k, &ta, &sid, "SEED_ALL_SURFACES").await, 200);
        stack
            .orch_jobs
            .register_job(&sid, format!("SECRET_JOB_{round}"));
        let sched = json!({
            "scope_id": sid, "title": format!("SECRET_SCHED_{round}"),
            "prompt": "noop", "kind": "every", "interval_secs": 3600
        });
        assert_eq!(post(k, ORCH, "/schedules", &ta, sched).await.0, 200);
        assert_eq!(
            req(
                k,
                MEMORY,
                "POST",
                &format!("/distill/{sid}"),
                &[],
                &ta,
                None
            )
            .await
            .0,
            200
        );

        let bar = Arc::new(Barrier::new(2));
        let (b1, b2) = (Arc::clone(&bar), Arc::clone(&bar));
        let (k1, k2) = (k.clone(), k.clone());
        let (ta_c, tb_c) = (ta.clone(), tb.clone());
        let (s1, s2) = (sid.clone(), sid.clone());
        let use_fork = round % 2 == 1;

        let t_del = tokio::spawn(async move {
            b1.wait().await;
            del(&k1, AGENT, &format!("/sessions/{s1}"), &ta_c).await
        });
        let t_rec = tokio::spawn(async move {
            b2.wait().await;
            let st = if use_fork {
                post(
                    &k2,
                    AGENT,
                    &format!("/sessions/{parent_b}/fork"),
                    &tb_c,
                    json!({ "child_session_id": s2 }),
                )
                .await
                .0
            } else {
                create_sess(&k2, &tb_c, &s2).await
            };
            if st == 200 {
                assert_zero_leaks(&k2, &tb_c, &s2).await;
            }
            st
        });

        let ((del_st, del_body), rec_st) = tokio::join!(async { t_del.await.unwrap() }, async {
            t_rec.await.unwrap()
        });
        assert_eq!((del_st, del_body["deleted"].as_bool()), (200, Some(true)));
        assert!(matches!(rec_st, 200 | 409), "round {round} status {rec_st}");
        if rec_st == 409 {
            assert_eq!(create_sess(k, &tb, &sid).await, 200);
            assert_zero_leaks(k, &tb, &sid).await;
        }
    }

    stack.kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn defect12_tenant_schedule_namespace_blocks_squatting_and_preserves_tenant_wide_on_delete() {
    let dir = temp_dir("agistack-defect12-squat");
    let sched_a_id: String;
    let sched_def_id: String;

    // Boot 1: Tenant A & "default" create tenant-wide schedules; Tenant B squats sessions named "tenant-a" & "default".
    {
        let model = Arc::new(SeedToolModel {
            counter: AtomicUsize::new(0),
        });
        let stack = TestStack::boot(&dir, model).await;
        let k = &stack.kernel;
        let ta = principal(k, "tenant-a", "member");
        let tb = principal(k, "tenant-b", "member");
        let tdef = principal(k, "default", "member");

        let (st_a, va) = post(k, ORCH, "/schedules", &ta, json!({
            "title": "TENANT_A_CONFIDENTIAL_CRON_888", "prompt": "a", "kind": "every", "interval_secs": 3600
        })).await;
        assert_eq!(st_a, 200);
        sched_a_id = va["id"].as_str().unwrap().to_string();

        let (st_d, vd) = post(k, ORCH, "/schedules", &tdef, json!({
            "title": "DEFAULT_CONFIDENTIAL_CRON_999", "prompt": "d", "kind": "every", "interval_secs": 3600
        })).await;
        assert_eq!(st_d, 200);
        sched_def_id = vd["id"].as_str().unwrap().to_string();

        for (victim_sid, victim_id) in [
            ("tenant-a", sched_a_id.as_str()),
            ("default", sched_def_id.as_str()),
        ] {
            assert_eq!(create_sess(k, &tb, victim_sid).await, 200);
            let list_out = invoke_tool(k, "schedule_list", &tb, victim_sid, json!({}))
                .await
                .unwrap();
            assert_eq!(list_out["output"].as_str().unwrap(), "[]");

            let err = invoke_tool(
                k,
                "schedule_cancel",
                &tb,
                victim_sid,
                json!({ "schedule_id": victim_id }),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, RuntimeError::PermissionDenied { .. }),
                "got {err:?}"
            );

            assert_eq!(
                get_q(k, ORCH, "/schedules", &[("scope", victim_sid)], &tb).await,
                (200, json!([]))
            );
            let ns = format!("tenant:{victim_sid}");
            assert_eq!(
                get_q(k, ORCH, "/schedules", &[("scope", ns.as_str())], &tb)
                    .await
                    .0,
                403
            );
            assert_eq!(
                del(k, AGENT, &format!("/sessions/{victim_sid}"), &tb)
                    .await
                    .0,
                200
            );
        }

        // Tenant A deletes a session literally named "tenant-a": session schedule purged, tenant-wide preserved!
        assert_eq!(create_sess(k, &ta, "tenant-a").await, 200);
        let sess_out = invoke_tool(k, "schedule_create", &ta, "tenant-a", json!({
            "title": "SESSION_SCOPED_ONLY", "prompt": "ephemeral",
            "spec": { "kind": "every", "every_seconds": 3600, "anchor_utc": chrono::Utc::now().to_rfc3339() }
        })).await.unwrap();
        let sess_sched_id = serde_json::from_str::<Value>(sess_out["output"].as_str().unwrap())
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ne!(sess_sched_id, sched_a_id);
        assert_eq!(del(k, AGENT, "/sessions/tenant-a", &ta).await.0, 200);

        let (st_la, la) = get(k, ORCH, "/schedules", &ta).await;
        assert_eq!(st_la, 200);
        let arr_a = la.as_array().unwrap();
        assert_eq!(arr_a.len(), 1);
        assert_eq!(
            (arr_a[0]["id"].as_str(), arr_a[0]["active"].as_bool()),
            (Some(sched_a_id.as_str()), Some(true))
        );
        stack.kernel.dispose().await;
    }

    // Boot 2: Restart against same on-disk SQLite DB -> victim schedules remain active: true!
    {
        let model = Arc::new(SeedToolModel {
            counter: AtomicUsize::new(0),
        });
        let stack = TestStack::boot(&dir, model).await;
        let k = &stack.kernel;
        let ta = principal(k, "tenant-a", "member");
        let tdef = principal(k, "default", "member");

        let (st_a, la) = get(k, ORCH, "/schedules", &ta).await;
        assert_eq!(st_a, 200);
        assert_eq!(la.as_array().unwrap().len(), 1);
        assert_eq!(
            (la[0]["id"].as_str(), la[0]["active"].as_bool()),
            (Some(sched_a_id.as_str()), Some(true))
        );
        assert!(la[0]["next_fire_at_ms"].is_i64());

        let (st_d, ld) = get(k, ORCH, "/schedules", &tdef).await;
        assert_eq!(st_d, 200);
        assert_eq!(ld.as_array().unwrap().len(), 1);
        assert_eq!(
            (ld[0]["id"].as_str(), ld[0]["active"].as_bool()),
            (Some(sched_def_id.as_str()), Some(true))
        );
        stack.kernel.dispose().await;
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defect13_and_14_high_contention_mode_and_schedule_vs_delete_leaves_zero_orphans_or_ghosts()
{
    let dir = temp_dir("agistack-defect13-14-burst");
    let rounds = 30usize;

    // Boot 1: 30 rounds racing 4x PUT /mode + 4x POST /schedules against DELETE, then Tenant B reclaims.
    {
        let model = Arc::new(SeedToolModel {
            counter: AtomicUsize::new(0),
        });
        let stack = TestStack::boot(&dir, model).await;
        let k = &stack.kernel;
        let ta = principal(k, "tenant-a", "member");
        let tb = principal(k, "tenant-b", "member");
        let sa = principal(k, "default", "superadmin");

        for round in 0..rounds {
            let sid = format!("burst-i9-{round}");
            assert_eq!(create_sess(k, &ta, &sid).await, 200);

            let bar = Arc::new(Barrier::new(9));
            let mut handles = Vec::with_capacity(9);
            for _ in 0..4 {
                let (b, kc, pc, sc) = (Arc::clone(&bar), k.clone(), ta.clone(), sid.clone());
                handles.push(tokio::spawn(async move {
                    b.wait().await;
                    let st = put(
                        &kc,
                        PLAN,
                        &format!("/sessions/{sc}/mode"),
                        &pc,
                        json!({ "mode": "plan" }),
                    )
                    .await
                    .0;
                    assert!(matches!(st, 200 | 403 | 404), "mode 5xx: {st}");
                }));
            }
            for idx in 0..4 {
                let (b, kc, pc, sc) = (Arc::clone(&bar), k.clone(), ta.clone(), sid.clone());
                handles.push(tokio::spawn(async move {
                    b.wait().await;
                    let body = json!({
                        "scope_id": sc, "title": format!("BURST_{round}_{idx}"),
                        "prompt": "noop", "kind": "every", "interval_secs": 3600
                    });
                    let st = post(&kc, ORCH, "/schedules", &pc, body).await.0;
                    assert!(matches!(st, 200 | 403 | 404), "sched 5xx: {st}");
                }));
            }
            {
                let (b, kc, pc, sc) = (Arc::clone(&bar), k.clone(), ta.clone(), sid.clone());
                handles.push(tokio::spawn(async move {
                    b.wait().await;
                    let (st, body) = del(&kc, AGENT, &format!("/sessions/{sc}"), &pc).await;
                    assert_eq!((st, body["deleted"].as_bool()), (200, Some(true)));
                }));
            }
            for h in handles {
                h.await.unwrap();
            }

            assert_eq!(create_sess(k, &tb, &sid).await, 200);
            assert_eq!(
                get(k, PLAN, &format!("/sessions/{sid}/mode"), &tb).await,
                (200, json!({ "mode": "execute" }))
            );
            assert_eq!(
                get_q(k, ORCH, "/schedules", &[("scope", sid.as_str())], &sa).await,
                (200, json!([]))
            );
            assert_eq!(
                invoke_tool(k, "schedule_list", &tb, &sid, json!({}))
                    .await
                    .unwrap()["output"],
                "[]"
            );
        }
        stack.kernel.dispose().await;
    }

    // Boot 2: Full simulated restart against same agistack.db -> ZERO ghost mode:plan rows, ZERO orphaned schedules!
    {
        let model = Arc::new(SeedToolModel {
            counter: AtomicUsize::new(0),
        });
        let stack = TestStack::boot(&dir, model).await;
        let k = &stack.kernel;
        let tb = principal(k, "tenant-b", "member");
        let sa = principal(k, "default", "superadmin");

        for round in 0..rounds {
            let sid = format!("burst-i9-{round}");
            assert_eq!(
                get(k, PLAN, &format!("/sessions/{sid}/mode"), &tb).await,
                (200, json!({ "mode": "execute" })),
                "post-restart ghost plan mode on {sid}"
            );
            assert_eq!(
                get_q(k, ORCH, "/schedules", &[("scope", sid.as_str())], &sa).await,
                (200, json!([])),
                "post-restart orphaned schedule visible to superadmin on {sid}"
            );
            assert_eq!(
                invoke_tool(k, "schedule_list", &tb, &sid, json!({}))
                    .await
                    .unwrap()["output"],
                "[]",
                "post-restart orphaned schedule exfiltrated via schedule_list on {sid}"
            );
        }
        stack.kernel.dispose().await;
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defect15_plan_approve_vs_delete_never_resurrects_deleted_session() {
    let dir = temp_dir("agistack-defect15-approve");
    let model = Arc::new(SeedToolModel {
        counter: AtomicUsize::new(0),
    });
    let stack = TestStack::boot(&dir, model).await;
    let k = &stack.kernel;
    let ta = principal(k, "tenant-a", "member");

    let err = k
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.plan-todo",
            &ta,
            json!({ "session_id": "never-existed-approve", "message": "resume", "require_existing": true }),
        ))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not found"), "unexpected: {err}");
    assert!(stack
        .harness
        .read_session_header("never-existed-approve")
        .await
        .unwrap()
        .is_none());

    for round in 0..20usize {
        let sid = format!("approve-del-i9-{round}");
        assert_eq!(create_sess(k, &ta, &sid).await, 200);
        assert_eq!(set_mode(k, &ta, &sid, "plan").await, 200);
        assert_eq!(send_msg(k, &ta, &sid, "SEED_PLAN_ONLY").await, 200);

        let bar = Arc::new(Barrier::new(2));
        let (b1, b2) = (Arc::clone(&bar), Arc::clone(&bar));
        let (k1, k2) = (k.clone(), k.clone());
        let (a1, a2) = (ta.clone(), ta.clone());
        let (s1, s2) = (sid.clone(), sid.clone());

        let t_appr = tokio::spawn(async move {
            b1.wait().await;
            post(
                &k1,
                PLAN,
                &format!("/sessions/{s1}/plan/approve"),
                &a1,
                json!({ "approve": true }),
            )
            .await
        });
        let t_del = tokio::spawn(async move {
            b2.wait().await;
            del(&k2, AGENT, &format!("/sessions/{s2}"), &a2).await
        });

        let ((appr_st, appr_body), (del_st, del_body)) =
            tokio::join!(async { t_appr.await.unwrap() }, async {
                t_del.await.unwrap()
            });
        assert!(
            matches!(appr_st, 200 | 403 | 404),
            "round {round} approve {appr_st}: {appr_body}"
        );
        assert_eq!((del_st, del_body["deleted"].as_bool()), (200, Some(true)));

        assert!(
            stack
                .harness
                .read_session_header(&sid)
                .await
                .unwrap()
                .is_none(),
            "round {round} deleted session {sid} resurrected in SQLite"
        );
        assert_eq!(
            get(k, AGENT, &format!("/sessions/{sid}/events"), &ta)
                .await
                .0,
            404
        );
    }

    stack.kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
