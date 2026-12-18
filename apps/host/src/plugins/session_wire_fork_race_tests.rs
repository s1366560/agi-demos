//! Multi-thread regression tests for DEFECT-6 (`wire.*` + EventLog isolation),
//! DEFECT-7 (12-turn parent `DELETE` vs `POST /fork` + reclaim), and
//! `cancel_session_for_tenant` isolation.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, StopReason, TokenUsage,
    TurnEndReason,
};
use agistack_core::ports::CoreResult;
use agistack_harness::{HarnessConfig, HarnessRuntime};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EffectStack, EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext,
};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::{Barrier, Notify};

use crate::plugins::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID as AGENT};
use crate::plugins::test_support::TestLlmCapabilityFactory;
use crate::wiring::SqliteAttachmentAdapter;
use agistack_llm_router::LLM_PLUGIN_ID as LLM;
use agistack_subagent_team_plugin::SubagentTeamFactory;

pub(super) struct YieldingEchoModel;

#[async_trait]
impl SurfaceModelPort for YieldingEchoModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        tokio::task::yield_now().await;
        let last_user = messages
            .iter()
            .rev()
            .find_map(|m| {
                m.content.iter().find_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
            })
            .unwrap_or("ok");
        let reply = format!("echo:{last_user}");
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: reply.clone(),
            }],
            tool_calls: vec![],
            stream: vec![CompactStreamFrame::TextDelta { text: reply }],
            usage: Some(TokenUsage {
                prompt_tokens: 16,
                completion_tokens: 8,
                cached_tokens: 0,
                cache_write_tokens: 0,
            }),
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

pub(super) async fn send_http(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    caller: &PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(AGENT, method, path)
        .unwrap_or_else(|| panic!("route {AGENT} {method} {path} not registered"));
    if let Some(perm) = &matched.info.permission {
        if let Err(detail) = kernel
            .permissions()
            .check_principal_permission(caller, perm)
        {
            return (403, json!({ "error": "forbidden", "detail": detail }));
        }
    }
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: AGENT.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal: caller.clone(),
        trace_id: "wire-fork-race".to_string(),
    };
    let resp = (matched.handler)(req).await;
    (
        resp.status,
        serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null),
    )
}

fn role_principal(kernel: &HostKernel, tenant: &str, role: &str) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant.to_string(),
        user_id: format!("usr-{tenant}-{role}"),
        email: format!("{role}@{tenant}.test"),
        role: role.to_string(),
        permissions: kernel.permissions().effective_permissions_for_role(role),
        auth_method: "jwt".to_string(),
    }
}

pub(super) struct TestRig {
    dir: std::path::PathBuf,
    pub(super) kernel: HostKernel,
    pub(super) harness: Arc<HarnessRuntime>,
    pub(super) tenant_a: PrincipalContext,
    pub(super) tenant_b: PrincipalContext,
    pub(super) default_member: PrincipalContext,
}

impl TestRig {
    pub(super) async fn with_model(
        prefix: &str,
        model: Arc<dyn SurfaceModelPort>,
        with_team: bool,
    ) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
        let kernel = HostKernel::new("cloud");
        let harness =
            HarnessRuntime::new(HarnessConfig::default(), Arc::new(sqlite.sessions()), model)
                .with_attachments(Arc::new(SqliteAttachmentAdapter(sqlite.attachments())))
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
            Arc::clone(&harness),
            "full_access".into(),
        )));
        let mut boot = vec![LLM.to_string(), AGENT.to_string()];
        if with_team {
            pm.register_native_plugin(Arc::new(SubagentTeamFactory));
            boot.push("agistack.subagent-team".to_string());
        }
        pm.bootstrap_all(&boot).await;

        let tenant_a = role_principal(&kernel, "tenant-a", "member");
        let tenant_b = role_principal(&kernel, "tenant-b", "member");
        let default_member = role_principal(&kernel, "default", "member");
        Self {
            dir,
            kernel,
            harness,
            tenant_a,
            tenant_b,
            default_member,
        }
    }

    pub(super) async fn new(prefix: &str) -> Self {
        Self::with_model(prefix, Arc::new(YieldingEchoModel), false).await
    }

    pub(super) async fn seed_tenant_a(&self, sid: &str, title: &str) {
        let (st, body) = send_http(
            &self.kernel,
            "POST",
            "/sessions",
            &self.tenant_a,
            Some(json!({ "session_id": sid, "title": title, "workspace_root": "/ws/a" })),
        )
        .await;
        assert_eq!(st, 200, "failed seeding {sid}: {body}");
    }

    pub(super) async fn assert_zero_default_rows(&self, context: &str) {
        let headers = self.harness.list_session_headers().await.unwrap();
        let leaked: Vec<_> = headers
            .into_iter()
            .filter(|h| h.tenant_id.trim().is_empty() || h.tenant_id == "default")
            .collect();
        assert!(
            leaked.is_empty(),
            "{context}: found 'default' rows in SQLite: {leaked:?}"
        );
    }

    pub(super) async fn teardown(self) {
        self.kernel.dispose().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn wait_for_wire(frames: &Mutex<Vec<String>>, marker: &str) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !frames.lock().unwrap().iter().any(|p| p.contains(marker)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("subscriber did not receive {marker}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defect6_wire_bridge_and_event_log_never_leak_across_delete_and_reclaim() {
    let rig = TestRig::new("agistack-wire-iso").await;
    let effects = EffectStack::new();
    let frames_a = Arc::new(Mutex::new(Vec::<String>::new()));
    let frames_b = Arc::new(Mutex::new(Vec::<String>::new()));
    let frames_def = Arc::new(Mutex::new(Vec::<String>::new()));

    for (scope, sink) in [
        ("tenant-a", Arc::clone(&frames_a)),
        ("tenant-b", Arc::clone(&frames_b)),
        ("default", Arc::clone(&frames_def)),
    ] {
        rig.kernel.events().subscribe(
            format!("test-sub-{scope}"),
            "wire.*",
            scope,
            Arc::new(move |env: EventEnvelope| {
                let sink_c = Arc::clone(&sink);
                Box::pin(async move {
                    if let Ok(mut g) = sink_c.lock() {
                        g.push(env.payload.to_string());
                    }
                })
            }),
            &effects,
        );
    }

    for round in 0..20usize {
        let sid = format!("wire-r{round}");
        rig.seed_tenant_a(&sid, &format!("WireA-{round}")).await;
        let canary = format!("WIRE_CANARY_A_R{round}");
        // Deletes may legitimately win every race. Put a known A frame in a
        // session that will be reclaimed, then keep all concurrent writers.
        if round == 0 {
            let (status, _) = send_http(
                &rig.kernel,
                "POST",
                &format!("/sessions/{sid}/messages"),
                &rig.tenant_a,
                Some(json!({"message": "WIRE_CANARY_A_BEFORE_DELETE"})),
            )
            .await;
            assert_eq!(status, 200);
            // WireDispatcher rechecks session ownership after the HTTP reply.
            // A delete before delivery correctly suppresses a queued frame.
            wait_for_wire(&frames_a, "WIRE_CANARY_A_BEFORE_DELETE").await;
        }

        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::with_capacity(8);
        for idx in 0..8usize {
            let k = rig.kernel.clone();
            let caller_a = rig.tenant_a.clone();
            let reclaimer = if round % 2 == 0 {
                rig.tenant_b.clone()
            } else {
                rig.default_member.clone()
            };
            let sid_c = sid.clone();
            let canary_c = canary.clone();
            let bar = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                bar.wait().await;
                if idx < 2 {
                    let path = format!("/sessions/{sid_c}/messages");
                    send_http(
                        &k,
                        "POST",
                        &path,
                        &caller_a,
                        Some(json!({ "message": canary_c })),
                    )
                    .await
                } else if idx < 5 {
                    if idx % 2 == 1 {
                        tokio::task::yield_now().await;
                    }
                    let path = format!("/sessions/{sid_c}");
                    send_http(&k, "DELETE", &path, &caller_a, None).await
                } else {
                    tokio::task::yield_now().await;
                    send_http(
                        &k,
                        "POST",
                        "/sessions",
                        &reclaimer,
                        Some(json!({ "session_id": sid_c, "title": "Reclaimed" })),
                    )
                    .await
                }
            }));
        }

        let results = tokio::time::timeout(Duration::from_secs(10), async {
            let mut out = Vec::with_capacity(8);
            for h in handles {
                out.push(h.await.unwrap());
            }
            out
        })
        .await
        .expect("wire isolation round must not deadlock");

        for (status, body) in results {
            assert!(
                status < 500,
                "unexpected 5xx in wire round {round}: {status} {body}"
            );
        }
    }

    // Confirm tenant-b subscriber actively receives its own legitimate wire frames.
    let (st_b, _) = send_http(
        &rig.kernel,
        "POST",
        "/sessions",
        &rig.tenant_b,
        Some(json!({ "session_id": "wire-legit-b", "title": "LegitB" })),
    )
    .await;
    assert_eq!(st_b, 200);
    let (st_msg_b, _) = send_http(
        &rig.kernel,
        "POST",
        "/sessions/wire-legit-b/messages",
        &rig.tenant_b,
        Some(json!({ "message": "LEGIT_B_FRAME" })),
    )
    .await;
    assert_eq!(st_msg_b, 200);

    wait_for_wire(&frames_b, "LEGIT_B_FRAME").await;

    let got_b = frames_b.lock().unwrap().clone();
    let got_def = frames_def.lock().unwrap().clone();
    assert!(
        !frames_a
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("LEGIT_B_FRAME")),
        "tenant-a live subscriber received Tenant B plaintext wire frames"
    );
    assert!(
        !got_b.iter().any(|p| p.contains("WIRE_CANARY_A_")),
        "tenant-b live subscriber received Tenant A plaintext wire frames: {got_b:?}"
    );
    assert!(
        !got_def.iter().any(|p| p.contains("WIRE_CANARY_A_")),
        "default live subscriber received Tenant A plaintext wire frames: {got_def:?}"
    );

    for foreign_tenant in ["default", "tenant-b"] {
        let entries = rig
            .kernel
            .events()
            .recent_events(Some(foreign_tenant), 2048);
        let leaks: Vec<_> = entries
            .into_iter()
            .filter(|e| e.payload_preview.contains("WIRE_CANARY_A_"))
            .collect();
        assert!(
            leaks.is_empty(),
            "event audit_log for '{foreign_tenant}' exposed Tenant A wire frames: {leaks:?}"
        );
    }

    effects.dispose().await;
    rig.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defect7_multi_turn_parent_delete_vs_fork_and_reclaim_never_injects_or_500s() {
    let rig = TestRig::new("agistack-fork-race").await;

    // Empty parent fork must return 409 Conflict (never 500).
    rig.seed_tenant_a("empty-parent", "Empty").await;
    let (empty_st, empty_body) = send_http(
        &rig.kernel,
        "POST",
        "/sessions/empty-parent/fork",
        &rig.tenant_a,
        Some(json!({ "child_session_id": "empty-child" })),
    )
    .await;
    assert_eq!(
        empty_st, 409,
        "forking empty parent must return 409, got {empty_st} {empty_body}"
    );

    let pad = "x".repeat(256);
    for round in 0..20usize {
        let parent = format!("p12-r{round}");
        rig.seed_tenant_a(&parent, &format!("Parent-{round}")).await;
        for turn in 0..12usize {
            let path = format!("/sessions/{parent}/messages");
            let (st, body) = send_http(
                &rig.kernel,
                "POST",
                &path,
                &rig.tenant_a,
                Some(json!({ "message": format!("A_TURN_{round}_{turn}_{pad}") })),
            )
            .await;
            assert_eq!(st, 200, "seed turn {turn} failed: {body}");
        }

        let barrier = Arc::new(Barrier::new(11));
        let mut handles = Vec::with_capacity(11);
        for idx in 0..11usize {
            let k = rig.kernel.clone();
            let caller_a = rig.tenant_a.clone();
            let caller_b = rig.tenant_b.clone();
            let parent_c = parent.clone();
            let bar = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                bar.wait().await;
                if idx < 4 {
                    let path = format!("/sessions/{parent_c}/fork");
                    let child_id = format!("fork-a-r{round}-{idx}");
                    send_http(
                        &k,
                        "POST",
                        &path,
                        &caller_a,
                        Some(json!({ "child_session_id": child_id })),
                    )
                    .await
                } else if idx < 7 {
                    let path = format!("/sessions/{parent_c}");
                    send_http(&k, "DELETE", &path, &caller_a, None).await
                } else {
                    tokio::task::yield_now().await;
                    send_http(
                        &k,
                        "POST",
                        "/sessions",
                        &caller_b,
                        Some(json!({
                            "session_id": parent_c,
                            "title": "ReclaimedB",
                            "workspace_root": format!("/ws/b-secret-r{round}")
                        })),
                    )
                    .await
                }
            }));
        }

        let results = tokio::time::timeout(Duration::from_secs(10), async {
            let mut out = Vec::with_capacity(11);
            for h in handles {
                out.push(h.await.unwrap());
            }
            out
        })
        .await
        .expect("12-turn fork race must not deadlock");

        for (status, body) in results {
            assert!(
                matches!(status, 200 | 403 | 404 | 409),
                "unexpected status in fork round {round}: {status} {body}"
            );
        }
    }

    rig.assert_zero_default_rows("defect7 fork race").await;
    let headers = rig.harness.list_session_headers().await.unwrap();
    for h in headers {
        if h.session_id.starts_with("fork-a-") {
            assert_eq!(
                h.tenant_id, "tenant-a",
                "Tenant A fork child committed under wrong tenant: {h:?}"
            );
            assert!(
                !h.workspace_root
                    .as_deref()
                    .unwrap_or("")
                    .starts_with("/ws/b-secret"),
                "Tenant A fork child inherited Tenant B workspace: {h:?}"
            );
            let loaded = rig.harness.load_session(&h.session_id).await.unwrap();
            assert!(
                (loaded.events().len() as u64) >= h.inherited_event_count,
                "corrupted fork header {}: inherited={} actual={}",
                h.session_id,
                h.inherited_event_count,
                loaded.events().len()
            );
        }
    }

    rig.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_session_for_tenant_protects_reclaimed_other_tenant_active_turn() {
    struct GatedModel {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl SurfaceModelPort for GatedModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "beta turn completed".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let model = Arc::new(GatedModel {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let rig = TestRig::with_model("agistack-cancel-iso", model, false).await;

    let (st, _) = send_http(
        &rig.kernel,
        "POST",
        "/sessions",
        &rig.tenant_b,
        Some(json!({ "session_id": "shared-sid", "title": "BetaActive" })),
    )
    .await;
    assert_eq!(st, 200);

    let rt_turn = Arc::clone(&rig.harness);
    let turn_handle = tokio::spawn(async move {
        rt_turn
            .send_message_with_attachments_for_tenant(
                "shared-sid",
                "tenant-b",
                "beta active work",
                None,
                &[],
            )
            .await
    });

    entered.notified().await;

    assert!(
        !rig.harness
            .cancel_session_for_tenant("shared-sid", "tenant-a")
            .await,
        "Tenant A must not cancel Tenant B's active turn"
    );
    assert!(
        !rig.harness
            .delete_session_for_tenant("shared-sid", "tenant-a")
            .await
            .unwrap(),
        "Tenant A delete must fail closed without touching Tenant B"
    );

    release.notify_one();
    let res = turn_handle.await.unwrap().unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);

    let rt_turn2 = Arc::clone(&rig.harness);
    let turn_handle2 = tokio::spawn(async move {
        rt_turn2
            .send_message_with_attachments_for_tenant(
                "shared-sid",
                "tenant-b",
                "beta cancellable work",
                None,
                &[],
            )
            .await
    });
    entered.notified().await;
    assert!(
        rig.harness
            .cancel_session_for_tenant("shared-sid", "tenant-b")
            .await,
        "Tenant B must be able to cancel its own active turn"
    );
    release.notify_one();
    let _ = turn_handle2.await.unwrap();

    rig.teardown().await;
}
