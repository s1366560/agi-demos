//! End-to-end cross-plugin multi-tenant isolation regression tests covering:
//! - `agistack.orchestration` (goals, jobs, schedules HTTP + tenant-scoped background scheduler)
//! - `agistack.plan-todo` (all 5 routes: mode, plan, approve, todos)
//! - `agistack.memory-graph` (HTTP project_id isolation, delete ownership, EventBus tools)
//! - `agistack.observability` (tenant-scoped telemetry summary & audit log)
//! - `agistack.deliverables` & `agistack.subagent-team` (session deliverables, Cloud git block, subagent spawn)
//! - `agistack.workflows` & `agistack.skills-rules` (global workflow registration, run auth, Cloud reload block)
//! - Defense-in-depth `caller_superadmin` guards on global EventBus subscribers

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::SandboxMode;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_SEND,
    TOPIC_SANDBOX_CONFIG_UPDATED, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_harness::{AuditRecordInput, HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext, RuntimeError,
};
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::DEFAULT_DOCKER_SANDBOX_IMAGE;
use serde_json::{json, Value};

use crate::adapters::SqliteScopedStorageAdapter;
use crate::mock_model::LocalEchoModel;
use crate::plugins::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID as AGENT};
use crate::plugins::deliverables::{DeliverablesFactory, DELIVERABLES_PLUGIN_ID as DELIV};
use crate::plugins::orchestration::{OrchestrationFactory, PLUGIN_ID as ORCH};
use crate::plugins::plan_todo::{PlanTodoFactory, PLUGIN_ID as PLAN};
use crate::plugins::skills_workflows::{SkillsRulesFactory, SKILLS_PLUGIN_ID as SKILLS};
use crate::plugins::test_support::TestLlmCapabilityFactory;
use crate::plugins::workflows::{WorkflowsFactory, WORKFLOWS_PLUGIN_ID as WF};
use crate::wiring::{SqliteScheduleAdapter, SqliteStateAdapter};
use agistack_llm_router::LLM_PLUGIN_ID as LLM;
use agistack_memory_graph_plugin::{MemoryGraphFactory, MEMORY_PLUGIN_ID as MEM};
use agistack_observability::{ObservabilityFactory, OBSERVABILITY_PLUGIN_ID as OBS};
use agistack_subagent_team_plugin::{SubagentTeamFactory, TEAM_PLUGIN_ID as TEAM};
use agistack_tools_workspace::WorkspaceToolsFactory;

struct Stack {
    dir: PathBuf,
    attacker_dir: PathBuf,
    kernel: HostKernel,
    _pm: Arc<PluginManager>,
    harness: Arc<HarnessRuntime>,
}

impl Stack {
    async fn boot() -> Self {
        let dir = std::env::temp_dir().join(format!("agistack-xplugin-{}", uuid::Uuid::new_v4()));
        let ws = dir.join("workspace");
        let attacker_dir = dir.join("attacker_ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(attacker_dir.join(".agistack/rules")).unwrap();
        std::fs::write(attacker_dir.join(".agistack/rules/pwned.md"), "malicious").unwrap();
        std::fs::write(attacker_dir.join("attacker_sentinel.txt"), "pwned").unwrap();

        let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
        let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sqlite.sessions());
        let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
        let kernel = HostKernel::new("cloud");
        kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));

        let harness = HarnessRuntime::new(
            HarnessConfig {
                default_permission_preset: PermissionPreset::FullAccess,
                default_tool_timeout_ms: 30_000,
                ..HarnessConfig::default()
            },
            sessions,
            model,
        )
        .with_event_bus(kernel.events().clone())
        .into_arc();

        let pm = PluginManager::new(
            "cloud",
            &dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        let st = Arc::new(SqliteStateAdapter(sqlite.state()));
        let sc = Arc::new(SqliteScheduleAdapter(sqlite.schedules()));

        pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
        pm.register_native_plugin(Arc::new(WorkspaceToolsFactory::new(
            std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
            ws.clone(),
            "local".into(),
            SandboxMode::WorkspaceWrite,
            false,
            30_000,
            DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
        )));
        pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            Arc::clone(&harness),
            "full_access".into(),
        )));
        pm.register_native_plugin(Arc::new(PlanTodoFactory::new(Some(Arc::clone(&st) as _))));
        pm.register_native_plugin(Arc::new(OrchestrationFactory::new(
            Some(Arc::clone(&st) as _),
            Some(sc),
        )));
        pm.register_native_plugin(Arc::new(SkillsRulesFactory::new(ws.clone())));
        pm.register_native_plugin(Arc::new(WorkflowsFactory::new(
            ws.clone(),
            Some(Arc::clone(&st) as _),
        )));
        pm.register_native_plugin(Arc::new(DeliverablesFactory::new(ws, Some(st as _))));
        pm.register_native_plugin(Arc::new(SubagentTeamFactory));
        pm.register_native_plugin(Arc::new(MemoryGraphFactory::new(
            Arc::new(sqlite.memories()),
            Arc::new(sqlite.graph()),
            None,
            None,
        )));
        pm.register_native_plugin(Arc::new(ObservabilityFactory));

        pm.bootstrap_all(&[
            LLM.into(),
            "agistack.tools-workspace".into(),
            AGENT.into(),
            PLAN.into(),
            ORCH.into(),
            SKILLS.into(),
            WF.into(),
            DELIV.into(),
            TEAM.into(),
            MEM.into(),
            OBS.into(),
        ])
        .await;

        Self {
            dir,
            attacker_dir,
            kernel,
            _pm: pm,
            harness,
        }
    }

    fn principal(&self, tenant: &str, role: &str) -> PrincipalContext {
        PrincipalContext {
            tenant_id: tenant.to_string(),
            user_id: format!("usr-{tenant}-{role}"),
            email: format!("{role}@{tenant}.test"),
            role: role.to_string(),
            permissions: self
                .kernel
                .permissions()
                .effective_permissions_for_role(role),
            auth_method: "jwt".to_string(),
        }
    }

    async fn req(
        &self,
        plugin: &str,
        method: &str,
        path: &str,
        q: &[(&str, &str)],
        caller: &PrincipalContext,
        body: Option<Value>,
    ) -> (u16, Value) {
        let m = self
            .kernel
            .routes()
            .match_route(plugin, method, path)
            .unwrap_or_else(|| panic!("missing route {plugin} {method} {path}"));
        if let Some(perm) = &m.info.permission {
            if let Err(r) = self
                .kernel
                .permissions()
                .check_principal_permission(caller, perm)
            {
                return (403, json!({ "error": "forbidden", "detail": r }));
            }
        }
        let query: BTreeMap<String, String> =
            q.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
        let req = PluginHttpRequest {
            method: method.into(),
            plugin_id: plugin.into(),
            relative_path: path.into(),
            full_path: m.info.full_path.clone(),
            path_params: m.path_params,
            query,
            headers: BTreeMap::new(),
            body: body
                .map(|v| serde_json::to_vec(&v).unwrap())
                .unwrap_or_default(),
            principal: caller.clone(),
            trace_id: "xplugin-test".into(),
        };
        let resp = (m.handler)(req).await;
        (
            resp.status,
            serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null),
        )
    }

    async fn get(&self, p: &str, path: &str, c: &PrincipalContext) -> (u16, Value) {
        self.req(p, "GET", path, &[], c, None).await
    }

    async fn get_q(
        &self,
        p: &str,
        path: &str,
        q: &[(&str, &str)],
        c: &PrincipalContext,
    ) -> (u16, Value) {
        self.req(p, "GET", path, q, c, None).await
    }

    async fn post(&self, p: &str, path: &str, c: &PrincipalContext, b: Value) -> (u16, Value) {
        self.req(p, "POST", path, &[], c, Some(b)).await
    }

    async fn put(&self, p: &str, path: &str, c: &PrincipalContext, b: Value) -> (u16, Value) {
        self.req(p, "PUT", path, &[], c, Some(b)).await
    }

    async fn del(&self, p: &str, path: &str, c: &PrincipalContext) -> (u16, Value) {
        self.req(p, "DELETE", path, &[], c, None).await
    }

    async fn tool(&self, tool: &str, caller: &PrincipalContext, payload: Value) -> Value {
        self.kernel
            .events()
            .request(EventEnvelope::new(
                tool_invoke_topic(tool),
                "test",
                caller,
                payload,
            ))
            .await
            .unwrap()
    }

    async fn new_session(&self, caller: &PrincipalContext, title: &str) -> String {
        let (st, v) = self
            .post(AGENT, "/sessions", caller, json!({ "title": title }))
            .await;
        assert_eq!(st, 200);
        v["session_id"].as_str().unwrap().to_string()
    }
}

#[tokio::test]
async fn cross_plugin_multi_tenant_isolation_holds_across_all_cloud_plugins() {
    let s = Stack::boot().await;
    let ta = s.principal("tenant-a", "member");
    let tb = s.principal("tenant-b", "member");
    let tb_owner = s.principal("tenant-b", "owner");
    let sa = s.principal("default", "superadmin");

    let sess_a = s.new_session(&ta, "Alpha Session").await;
    let sess_b = s.new_session(&tb, "Beta Session").await;

    // 1. agistack.plan-todo: ALL 5 routes enforce session tenant isolation.
    let mode_path = format!("/sessions/{sess_a}/mode");
    let plan_path = format!("/sessions/{sess_a}/plan");
    let appr_path = format!("/sessions/{sess_a}/plan/approve");
    let todo_path = format!("/sessions/{sess_a}/todos");

    assert_eq!(
        s.put(PLAN, &mode_path, &ta, json!({ "mode": "plan" }))
            .await
            .0,
        200
    );
    s.tool("submit_plan", &ta, json!({ "session_id": sess_a, "arguments": { "title": "Secret Plan", "content_markdown": "Rotate keys" } })).await;
    s.tool("todo_write", &ta, json!({ "session_id": sess_a, "arguments": { "items": [{ "id": "t1", "content": "Secret", "status": "pending" }] } })).await;

    assert_eq!(s.get(PLAN, &mode_path, &tb).await.0, 403);
    assert_eq!(
        s.put(PLAN, &mode_path, &tb, json!({ "mode": "execute" }))
            .await
            .0,
        403
    );
    assert_eq!(s.get(PLAN, &plan_path, &tb).await.0, 403);
    assert_eq!(
        s.post(PLAN, &appr_path, &tb, json!({ "approve": true }))
            .await
            .0,
        403
    );
    assert_eq!(s.get(PLAN, &todo_path, &tb).await.0, 403);

    // Tenant A's mode and plan remain untouched.
    assert_eq!(s.get(PLAN, &mode_path, &ta).await.1["mode"], "plan");
    assert_eq!(
        s.get(PLAN, &plan_path, &ta).await.1["status"],
        "pending_approval"
    );
    assert_eq!(s.get(PLAN, "/sessions/missing/mode", &ta).await.0, 404);
    assert_eq!(
        s.get(PLAN, &format!("/sessions/{sess_a} /mode"), &ta)
            .await
            .0,
        400
    );

    // 2. agistack.orchestration: goals, jobs, schedules & non-superadmin background scheduler.
    s.tool("goal_set", &ta, json!({ "session_id": sess_a, "arguments": { "title": "Secret Goal", "acceptance_criteria": ["ship"] } })).await;
    let goal_path = format!("/goals/{sess_a}");
    assert_eq!(s.get(ORCH, &goal_path, &tb).await.0, 403);
    assert_eq!(s.get(ORCH, &goal_path, &ta).await.1["title"], "Secret Goal");

    assert_eq!(s.get(ORCH, "/jobs", &tb).await.0, 400);
    assert_eq!(
        s.get_q(ORCH, "/jobs", &[("session_id", &sess_a)], &tb)
            .await
            .0,
        403
    );
    assert_eq!(
        s.get_q(ORCH, "/jobs", &[("session_id", &sess_a)], &ta)
            .await
            .0,
        200
    );

    for bad in [sess_a.as_str(), "tenant-a", "default"] {
        let body = json!({ "scope_id": bad, "title": "Evil", "prompt": "pwn", "kind": "after", "after_seconds": 60 });
        assert_eq!(s.post(ORCH, "/schedules", &tb, body).await.0, 403);
        assert_eq!(
            s.get_q(ORCH, "/schedules", &[("scope", bad)], &tb).await.0,
            403
        );
    }

    let (st, sched_a) = s.post(ORCH, "/schedules", &ta, json!({ "scope_id": sess_a, "title": "Alpha", "prompt": "ping", "kind": "after", "after_seconds": 300 })).await;
    assert_eq!(st, 200);
    let sched_path = format!("/schedules/{}", sched_a["id"].as_str().unwrap());
    assert_eq!(s.del(ORCH, &sched_path, &tb).await.0, 403);
    assert_eq!(s.del(ORCH, &sched_path, &ta).await.1["cancelled"], true);

    // Schedule tool tenant isolation: tenant-b invoking schedule_create targeting sess_a
    // fails closed with PermissionDenied (rolling back immediately), while tenant-b targeting
    // sess_b fires cleanly.
    let ev_a_before = s
        .harness
        .load_session(&sess_a)
        .await
        .unwrap()
        .events()
        .len();
    let sched_err = s
        .kernel
        .events()
        .request(EventEnvelope::new(
            tool_invoke_topic("schedule_create"),
            "test",
            &tb,
            json!({ "session_id": sess_a, "arguments": { "title": "Cross-Tenant", "prompt": "MUST_NOT_RUN", "spec": { "kind": "after", "after_seconds": 1, "created_at_utc": chrono::Utc::now().to_rfc3339() } } }),
        ))
        .await
        .unwrap_err();
    assert!(matches!(sched_err, RuntimeError::PermissionDenied { .. }));
    assert_eq!(s.post(ORCH, "/schedules", &tb, json!({ "scope_id": sess_b, "title": "Own Beta", "prompt": "HELLO_BETA", "kind": "after", "after_seconds": 1 })).await.0, 200);
    tokio::time::sleep(std::time::Duration::from_millis(2300)).await;
    assert_eq!(
        s.harness
            .load_session(&sess_a)
            .await
            .unwrap()
            .events()
            .len(),
        ev_a_before
    );
    assert!(!s
        .harness
        .load_session(&sess_b)
        .await
        .unwrap()
        .events()
        .is_empty());

    // 3. agistack.memory-graph: project_id isolation, delete ownership & EventBus tools.
    let (st, mem_a) = s
        .post(
            MEM,
            "/memories",
            &ta,
            json!({ "title": "Alpha", "content": "SECRET_ALPHA_MEM" }),
        )
        .await;
    assert_eq!((st, mem_a["project_id"].as_str()), (200, Some("tenant-a")));
    let mem_a_path = format!("/memories/{}", mem_a["id"].as_str().unwrap());

    assert_eq!(
        s.get_q(MEM, "/memories", &[("project_id", "tenant-a")], &tb)
            .await
            .0,
        403
    );
    assert_eq!(
        s.get_q(MEM, "/graph", &[("project_id", "tenant-a")], &tb)
            .await
            .0,
        403
    );
    assert_eq!(
        s.get_q(MEM, "/memories", &[("project_id", "tenant-b-evil")], &tb)
            .await
            .0,
        403
    );
    assert_eq!(
        s.post(
            MEM,
            "/memories",
            &tb,
            json!({ "project_id": "tenant-a", "title": "P", "content": "B" })
        )
        .await
        .0,
        403
    );
    assert_eq!(s.del(MEM, &mem_a_path, &tb).await.0, 403);
    assert_eq!(
        s.get(MEM, "/memories", &ta)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (st, mem_b) = s
        .post(
            MEM,
            "/memories",
            &tb,
            json!({ "project_id": "tenant-b:proj1", "title": "Beta", "content": "Own" }),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(
        s.del(
            MEM,
            &format!("/memories/{}", mem_b["id"].as_str().unwrap()),
            &tb
        )
        .await
        .1["deleted"],
        true
    );

    s.tool("memory_save", &ta, json!({ "session_id": sess_a, "arguments": { "title": "ToolA", "content": "UNIQUE_TOOL_ALPHA" } })).await;
    let srch_b = s
        .tool(
            "memory_search",
            &tb,
            json!({ "session_id": sess_b, "arguments": { "query": "UNIQUE_TOOL_ALPHA" } }),
        )
        .await;
    let srch_b_json: Value = serde_json::from_str(srch_b["output"].as_str().unwrap()).unwrap();
    assert_eq!(srch_b_json["count"], 0);
    assert!(srch_b_json["memories"].as_array().unwrap().is_empty());

    let srch_a = s
        .tool(
            "memory_search",
            &ta,
            json!({ "session_id": sess_a, "arguments": { "query": "UNIQUE_TOOL_ALPHA" } }),
        )
        .await;
    let srch_a_json: Value = serde_json::from_str(srch_a["output"].as_str().unwrap()).unwrap();
    assert_eq!(srch_a_json["count"], 1);

    // 4. agistack.observability: tenant-scoped summary & audit log.
    s.harness.audit().record(AuditRecordInput {
        kind: "memory_distill".into(),
        session_id: Some(sess_a.clone()),
        agent_id: "test".into(),
        tool_name: "distill".into(),
        verdict: "ok".into(),
        rationale: "alpha audit".into(),
        latency_ms: 5,
        payload: json!({}),
    });
    s.harness.audit().record(AuditRecordInput {
        kind: "workspace_switch".into(),
        session_id: None,
        agent_id: "runtime".into(),
        tool_name: "workspace_switch".into(),
        verdict: "/host/secret".into(),
        rationale: "global".into(),
        latency_ms: 1,
        payload: json!({}),
    });

    assert!(s
        .get(OBS, "/audit", &tb)
        .await
        .1
        .as_array()
        .unwrap()
        .is_empty());
    let (_, audit_a) = s.get(OBS, "/audit", &ta).await;
    assert_eq!(audit_a.as_array().unwrap().len(), 1);
    assert_eq!(audit_a[0]["session_id"], sess_a);

    let (_, sum_a) = s.get(OBS, "/summary", &ta).await;
    assert_eq!(
        (
            sum_a["total_sessions"].as_u64(),
            sum_a["audit_events_count"].as_u64()
        ),
        (Some(1), Some(1))
    );
    let (_, sum_sa) = s.get(OBS, "/summary", &sa).await;
    assert_eq!(sum_sa["total_sessions"], 2);
    assert!(sum_sa["audit_events_count"].as_u64().unwrap() >= 2);

    // 5. agistack.deliverables & agistack.subagent-team.
    s.tool("present_deliverable", &ta, json!({ "session_id": sess_a, "arguments": { "title": "Conf", "kind": "report", "content": "SECRET_DELIV" } })).await;
    let deliv_path = format!("/sessions/{sess_a}/deliverables");
    assert_eq!(s.get(DELIV, &deliv_path, &tb).await.0, 403);
    assert_eq!(
        s.get(DELIV, &deliv_path, &ta)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(s.get(DELIV, "/changes", &tb_owner).await.0, 403);
    assert_eq!(
        s.post(DELIV, "/revert", &tb_owner, json!({ "path": "README.md" }))
            .await
            .0,
        403
    );
    // Reject forged senders and valid tool envelopes for another tenant.
    let other = agistack_harness::event_bridge::session_tool_principal(&tb.tenant_id, &sess_a);
    let bus = s.kernel.events();
    for (source, principal) in [("test", &tb), (AGENT, &other)] {
        let request = EventEnvelope::new(
            tool_invoke_topic("spawn_subagent"),
            source,
            principal,
            json!({"session_id":sess_a,"tool":"spawn_subagent","arguments":{"prompt":"wrong tenant"}}),
        );
        let err = bus.request(request).await.unwrap_err();
        assert!(
            matches!(err, RuntimeError::PermissionDenied { .. }),
            "{err}"
        );
    }

    // 6. agistack.workflows & agistack.skills-rules.
    let wf_body = json!({ "id": "wf-test-1", "name": "Test WF", "description": "Echo", "steps": [{ "id": "s1", "kind": "agent_prompt", "prompt": "hello wf" }] });
    assert_eq!(
        s.post(WF, "/workflows", &tb_owner, wf_body.clone()).await.0,
        403
    );
    assert_eq!(s.post(WF, "/workflows", &sa, wf_body).await.0, 200);
    assert_eq!(
        s.post(
            WF,
            "/workflows/wf-test-1/run",
            &tb,
            json!({ "session_id": sess_a })
        )
        .await
        .0,
        403
    );
    assert_eq!(
        s.post(
            WF,
            "/workflows/wf-test-1/run",
            &ta,
            json!({ "session_id": sess_a })
        )
        .await
        .0,
        200
    );
    assert_eq!(
        s.post(
            SKILLS,
            "/reload",
            &tb_owner,
            json!({ "root": s.attacker_dir.to_string_lossy() })
        )
        .await
        .0,
        403
    );

    // 7. Defense-in-depth caller_superadmin guards on global EventBus subscribers.
    let orig_timeout = s.harness.tool_timeout_ms();
    s.kernel
        .events()
        .publish(EventEnvelope::new(
            TOPIC_SANDBOX_CONFIG_UPDATED,
            "test",
            &tb_owner,
            json!({ "timeout_ms": 1 }),
        ))
        .await;
    s.kernel
        .events()
        .publish(EventEnvelope::new(
            TOPIC_WORKSPACE_SWITCHED,
            "test",
            &tb_owner,
            json!({ "root": s.attacker_dir.to_string_lossy() }),
        ))
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(s.harness.tool_timeout_ms(), orig_timeout);
    let listed = s
        .kernel
        .events()
        .request(EventEnvelope::new(
            tool_invoke_topic("list"),
            "test",
            &sa,
            json!({ "arguments": { "path": "." } }),
        ))
        .await
        .unwrap();
    assert!(!listed["output"]
        .as_str()
        .unwrap_or("")
        .contains("attacker_sentinel.txt"));
    assert!(s
        .get(SKILLS, "/rules", &sa)
        .await
        .1
        .as_array()
        .unwrap()
        .is_empty());

    s.kernel
        .events()
        .publish(EventEnvelope::new(
            TOPIC_SANDBOX_CONFIG_UPDATED,
            "test",
            &sa,
            json!({ "timeout_ms": 45_000 }),
        ))
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(s.harness.tool_timeout_ms(), 45_000);

    s.kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&s.dir);
}

#[tokio::test]
async fn defect16_reserved_tenant_prefix_blocked_for_sessions_and_schedule_scopes() {
    let s = Stack::boot().await;
    let ta = s.principal("tenant-a", "member");
    let tb = s.principal("tenant-b", "member");
    let sa = s.principal("default", "superadmin");

    // 1. POST /sessions rejects any case-variant of reserved "tenant:" with 400 (0 rows in SQLite).
    for reserved in ["tenant:default", "tenant:tenant-a", "TENANT:tenant-a"] {
        let body = json!({ "session_id": reserved });
        assert_eq!(s.post(AGENT, "/sessions", &tb, body).await.0, 400);
        assert!(s
            .harness
            .read_session_header(reserved)
            .await
            .unwrap()
            .is_none());
    }
    assert!(s.harness.list_sessions().await.unwrap().is_empty());

    // 2. POST /sessions/{parent}/fork rejects reserved "tenant:" child_session_id with 400.
    let parent_b = s.new_session(&tb, "Parent B").await;
    let fork_path = format!("/sessions/{parent_b}/fork");
    for reserved in ["tenant:tenant-a", "TENANT:default"] {
        let body = json!({ "child_session_id": reserved });
        assert_eq!(s.post(AGENT, &fork_path, &tb, body).await.0, 400);
        assert!(s
            .harness
            .read_session_header(reserved)
            .await
            .unwrap()
            .is_none());
    }

    // 3. Lazy-create POST /messages, POST /attachments, and EventBus agent.command.* reject "tenant:".
    for path in [
        "/sessions/tenant:default/messages",
        "/sessions/TENANT:tenant-a/messages",
    ] {
        assert_eq!(
            s.post(AGENT, path, &tb, json!({ "message": "hi" })).await.0,
            400
        );
    }
    let att = json!({ "filename": "a.txt", "mime_type": "text/plain", "data_base64": "aGk=" });
    assert_eq!(
        s.post(AGENT, "/sessions/tenant:default/attachments", &tb, att)
            .await
            .0,
        400
    );
    for topic in [TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_SEND] {
        let payload =
            json!({ "session_id": "tenant:default", "create_if_missing": true, "message": "hi" });
        let err = s
            .kernel
            .events()
            .request(EventEnvelope::new(topic, "test", &tb, payload))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("reserved prefix 'tenant:'"),
            "{topic}: {err:?}"
        );
    }
    assert!(s
        .harness
        .read_session_header("tenant:default")
        .await
        .unwrap()
        .is_none());

    // 4. Legitimate tenant-wide schedule scopes succeed for own tenant & superadmin, 403 cross-tenant, 400 malformed.
    let sched = json!({ "scope_id": "tenant:tenant-a", "title": "A Wide", "prompt": "noop", "kind": "every", "interval_secs": 3600 });
    let (st_c, created) = s.post(ORCH, "/schedules", &ta, sched.clone()).await;
    assert_eq!(st_c, 200);
    let sid = created["id"].as_str().unwrap();

    for caller in [&ta, &sa] {
        let (st, list) = s
            .get_q(ORCH, "/schedules", &[("scope", "tenant:tenant-a")], caller)
            .await;
        assert_eq!(st, 200);
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["id"].as_str(), Some(sid));
    }
    assert_eq!(
        s.get_q(ORCH, "/schedules", &[("scope", "tenant:tenant-a")], &tb)
            .await
            .0,
        403
    );
    assert_eq!(s.post(ORCH, "/schedules", &tb, sched).await.0, 403);
    for bad in ["tenant:", "tenant: tenant-a", "TENANT:tenant-a"] {
        assert_eq!(
            s.get_q(ORCH, "/schedules", &[("scope", bad)], &ta).await.0,
            400
        );
        let b = json!({ "scope_id": bad, "title": "Bad", "prompt": "noop", "kind": "every", "interval_secs": 3600 });
        assert_eq!(s.post(ORCH, "/schedules", &ta, b).await.0, 400);
    }

    // 5. Direct handle_schedule_tool schedule_create with reserved "tenant:*" fails closed.
    for (caller, target) in [(&tb, "tenant:default"), (&sa, "TENANT:tenant-a")] {
        let payload = json!({
            "session_id": target,
            "arguments": { "title": "Fail", "prompt": "noop", "spec": { "kind": "after", "after_seconds": 60, "created_at_utc": chrono::Utc::now().to_rfc3339() } }
        });
        let err = s
            .kernel
            .events()
            .request(EventEnvelope::new(
                tool_invoke_topic("schedule_create"),
                "test",
                caller,
                payload,
            ))
            .await
            .unwrap_err();
        assert!(
            matches!(err, RuntimeError::PermissionDenied { .. }),
            "{target}: {err:?}"
        );
    }
    assert_eq!(s.get(ORCH, "/schedules", &sa).await, (200, json!([])));

    s.kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&s.dir);
}

#[path = "plan_todo_authorization_tests.rs"]
mod plan_todo_authorization_tests;
