//! Multi-thread `DELETE`-vs-write and cross-tenant reclaim race regression tests
//! closing DEFECT-4 (silent `'default'` resurrection) and DEFECT-5 (cross-tenant
//! transcript and attachment injection into a reclaimed `session_id`).

use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, SessionPersistencePort,
    StopReason, TokenUsage,
};
use agistack_core::ports::CoreResult;
use agistack_harness::event_contracts::TOPIC_AGENT_CMD_SEND;
use agistack_harness::{HarnessConfig, HarnessRuntime};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext, RuntimeError,
};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use base64::Engine;
use serde_json::{json, Value};
use tokio::sync::{watch, Barrier};

use crate::plugins::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID as AGENT};
use crate::plugins::llm_and_tools::LLM_PLUGIN_ID as LLM;
use crate::plugins::test_support::TestLlmCapabilityFactory;
use crate::wiring::SqliteAttachmentAdapter;

/// Echo model that yields across tokio worker threads before returning so
/// concurrent `DELETE` and cross-tenant reclaim requests actively race in-flight turns.
struct YieldingEchoModel;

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

async fn send_plugin_http_with_query(
    kernel: &HostKernel,
    plugin: &str,
    method: &str,
    path: &str,
    query: BTreeMap<String, String>,
    caller: &PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(plugin, method, path)
        .unwrap_or_else(|| panic!("route {plugin} {method} {path} not registered"));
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
        plugin_id: plugin.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query,
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal: caller.clone(),
        trace_id: "delete-race-test".to_string(),
    };
    let resp = (matched.handler)(req).await;
    (
        resp.status,
        serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null),
    )
}

async fn send_plugin_http(
    kernel: &HostKernel,
    plugin: &str,
    method: &str,
    path: &str,
    caller: &PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    send_plugin_http_with_query(kernel, plugin, method, path, BTreeMap::new(), caller, body).await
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

struct TestRig {
    dir: std::path::PathBuf,
    sqlite: SqliteStore,
    kernel: HostKernel,
    harness: Arc<HarnessRuntime>,
    tenant_a: PrincipalContext,
    tenant_b: PrincipalContext,
    default_member: PrincipalContext,
}

impl TestRig {
    async fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
        let model: Arc<dyn SurfaceModelPort> = Arc::new(YieldingEchoModel);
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
        pm.bootstrap_all(&[LLM.to_string(), AGENT.to_string()])
            .await;

        let tenant_a = role_principal(&kernel, "tenant-a", "member");
        let tenant_b = role_principal(&kernel, "tenant-b", "member");
        let default_member = role_principal(&kernel, "default", "member");
        Self {
            dir,
            sqlite,
            kernel,
            harness,
            tenant_a,
            tenant_b,
            default_member,
        }
    }

    async fn seed_tenant_a(&self, sid: &str, title: &str) {
        let (st, body) = send_plugin_http(
            &self.kernel,
            AGENT,
            "POST",
            "/sessions",
            &self.tenant_a,
            Some(json!({ "session_id": sid, "title": title })),
        )
        .await;
        assert_eq!(st, 200, "failed seeding {sid}: {body}");
    }

    async fn assert_zero_default_rows(&self, context: &str) {
        let headers = self.harness.list_session_headers().await.unwrap();
        let leaked: Vec<_> = headers
            .into_iter()
            .filter(|h| h.tenant_id.trim().is_empty() || h.tenant_id == "default")
            .collect();
        assert!(
            leaked.is_empty(),
            "{context}: found resurrected 'default' rows in SQLite: {leaked:?}"
        );
    }

    async fn teardown(self) {
        self.kernel.dispose().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defect4_delete_vs_put_meta_12_way_race_never_resurrects_default_tenant() {
    let rig = TestRig::new("agistack-del-meta-race").await;

    for round in 0..20usize {
        let sid = format!("del-meta-r{round}");
        rig.seed_tenant_a(&sid, &format!("ORIG_A_R{round}")).await;

        let barrier = Arc::new(Barrier::new(12));
        let mut handles = Vec::with_capacity(12);
        for idx in 0..12usize {
            let k = rig.kernel.clone();
            let caller = rig.tenant_a.clone();
            let sid_c = sid.clone();
            let bar = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                bar.wait().await;
                if idx < 4 {
                    let path = format!("/sessions/{sid_c}");
                    send_plugin_http(&k, AGENT, "DELETE", &path, &caller, None).await
                } else {
                    let path = format!("/sessions/{sid_c}/meta");
                    send_plugin_http(
                        &k,
                        AGENT,
                        "PUT",
                        &path,
                        &caller,
                        Some(json!({
                            "title": format!("SECRET_META_A_R{round}_{idx}"),
                            "workspace_root": format!("/ws/secret-a-{idx}"),
                            "pinned": true
                        })),
                    )
                    .await
                }
            }));
        }

        for h in handles {
            let (status, body) = h.await.unwrap();
            assert!(
                status < 500,
                "round {round}: unexpected 5xx in DELETE vs PUT /meta: {status} {body}"
            );
        }

        rig.assert_zero_default_rows(&format!("meta round {round}"))
            .await;

        let get_path = format!("/sessions/{sid}");
        let (default_st, default_body) = send_plugin_http(
            &rig.kernel,
            AGENT,
            "GET",
            &get_path,
            &rig.default_member,
            None,
        )
        .await;
        assert!(
            matches!(default_st, 403 | 404),
            "round {round}: member@default must never get 200 on GET /sessions/{{id}}, got {default_st} {default_body}"
        );

        let (list_st, list_body) = send_plugin_http(
            &rig.kernel,
            AGENT,
            "GET",
            "/sessions",
            &rig.default_member,
            None,
        )
        .await;
        assert_eq!(list_st, 200);
        let leaked_in_list = list_body
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| row.get("session_id").and_then(Value::as_str) == Some(sid.as_str()));
        assert!(
            !leaked_in_list,
            "round {round}: member@default saw {sid} in GET /sessions: {list_body}"
        );
    }

    rig.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defect4_delete_vs_post_messages_8_way_race_never_resurrects_default_or_leaks_fts5() {
    let rig = TestRig::new("agistack-del-msg-race").await;

    for round in 0..20usize {
        let sid = format!("del-msg-r{round}");
        let canary = format!("CANARY_SECRET_ALPHA_R{round}");
        rig.seed_tenant_a(&sid, &format!("ORIG_MSG_R{round}")).await;

        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::with_capacity(8);
        for idx in 0..8usize {
            let k = rig.kernel.clone();
            let caller = rig.tenant_a.clone();
            let sid_c = sid.clone();
            let canary_c = canary.clone();
            let bar = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                bar.wait().await;
                if idx < 4 {
                    let path = format!("/sessions/{sid_c}");
                    send_plugin_http(&k, AGENT, "DELETE", &path, &caller, None).await
                } else {
                    let path = format!("/sessions/{sid_c}/messages");
                    send_plugin_http(
                        &k,
                        AGENT,
                        "POST",
                        &path,
                        &caller,
                        Some(json!({ "message": format!("{canary_c}_M{idx}") })),
                    )
                    .await
                }
            }));
        }

        for h in handles {
            let (status, body) = h.await.unwrap();
            assert!(
                status < 500,
                "round {round}: unexpected 5xx in DELETE vs POST /messages: {status} {body}"
            );
        }

        rig.assert_zero_default_rows(&format!("messages round {round}"))
            .await;

        let events_path = format!("/sessions/{sid}/events");
        let (default_ev_st, default_ev_body) = send_plugin_http(
            &rig.kernel,
            AGENT,
            "GET",
            &events_path,
            &rig.default_member,
            None,
        )
        .await;
        assert!(
            matches!(default_ev_st, 403 | 404),
            "round {round}: member@default must never read events, got {default_ev_st} {default_ev_body}"
        );

        let mut q = BTreeMap::new();
        q.insert("q".to_string(), canary.clone());
        let (search_st, search_body) = send_plugin_http_with_query(
            &rig.kernel,
            AGENT,
            "GET",
            "/sessions/search",
            q,
            &rig.default_member,
            None,
        )
        .await;
        assert_eq!(search_st, 200);
        assert_eq!(
            search_body.as_array().map_or(0, Vec::len),
            0,
            "round {round}: member@default got FTS5 search hits for Tenant A canary: {search_body}"
        );

        // If the session ended deleted, zero orphan events or FTS5 rows may remain.
        if rig
            .harness
            .read_session_header(&sid)
            .await
            .unwrap()
            .is_none()
        {
            assert!(
                rig.sqlite
                    .sessions()
                    .load_events(&sid)
                    .await
                    .unwrap()
                    .is_empty(),
                "round {round}: deleted session left behind orphan events"
            );
            assert!(
                rig.sqlite
                    .sessions()
                    .search_sessions(&canary, 20)
                    .unwrap()
                    .is_empty(),
                "round {round}: deleted session left behind orphan FTS5 rows"
            );
        }
    }

    rig.teardown().await;
}

// All requests race on the initial barrier. Reserve just one conflict retry
// for the point after DELETE commits, otherwise every B task can exhaust its
// retry before A releases the ID and the isolation assertions never run.
async fn wait_for_reclaim_retry(idx: usize, mut deleted: watch::Receiver<bool>) {
    if idx == 6 {
        deleted
            .wait_for(|done| *done)
            .await
            .expect("no DELETE succeeded");
    } else {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn defect5_delete_messages_and_cross_tenant_reclaim_12_way_race_never_injects_into_tenant_b()
{
    let rig = TestRig::new("agistack-reclaim-msg-race").await;
    let mut tenant_b_reclaimed_rounds = 0usize;

    for round in 0..25usize {
        let sid = format!("reclaim-msg-r{round}");
        let secret = format!("SECRET_A_INTO_B_R{round}");
        rig.seed_tenant_a(&sid, &format!("A_INIT_R{round}")).await;

        let (completed, deleted) = watch::channel(false);
        let barrier = Arc::new(Barrier::new(12));
        let mut handles = Vec::with_capacity(12);
        for idx in 0..12usize {
            let k = rig.kernel.clone();
            let sid_c = sid.clone();
            let secret_c = secret.clone();
            let bar = Arc::clone(&barrier);
            if idx < 3 {
                let done = completed.clone();
                let caller = rig.tenant_a.clone();
                handles.push(tokio::spawn(async move {
                    let path = format!("/sessions/{sid_c}");
                    bar.wait().await;
                    let response =
                        send_plugin_http(&k, AGENT, "DELETE", &path, &caller, None).await;
                    if response.0 == 200 {
                        done.send_replace(true);
                    }
                    response
                }));
            } else if idx < 6 {
                let caller = rig.tenant_a.clone();
                handles.push(tokio::spawn(async move {
                    let path = format!("/sessions/{sid_c}/messages");
                    bar.wait().await;
                    send_plugin_http(
                        &k,
                        AGENT,
                        "POST",
                        &path,
                        &caller,
                        Some(json!({ "message": format!("{secret_c}_M{idx}") })),
                    )
                    .await
                }));
            } else {
                let deleted = deleted.clone();
                let caller = rig.tenant_b.clone();
                handles.push(tokio::spawn(async move {
                    let payload = json!({
                        "session_id": sid_c,
                        "title": format!("B_OWNED_R{round}_{idx}"),
                        "workspace_root": format!("/ws/b-{idx}")
                    });
                    bar.wait().await;
                    let res = send_plugin_http(
                        &k,
                        AGENT,
                        "POST",
                        "/sessions",
                        &caller,
                        Some(payload.clone()),
                    )
                    .await;
                    if res.0 == 409 {
                        wait_for_reclaim_retry(idx, deleted).await;
                        send_plugin_http(&k, AGENT, "POST", "/sessions", &caller, Some(payload))
                            .await
                    } else {
                        res
                    }
                }));
            }
        }

        drop(completed);
        for h in handles {
            let (status, body) = h.await.unwrap();
            assert!(
                status < 500,
                "round {round}: unexpected 5xx in reclaim race: {status} {body}"
            );
        }

        rig.assert_zero_default_rows(&format!("reclaim msg round {round}"))
            .await;

        if let Some(hdr) = rig.harness.read_session_header(&sid).await.unwrap() {
            if hdr.tenant_id == "tenant-b" {
                tenant_b_reclaimed_rounds += 1;
                assert!(
                    hdr.title
                        .as_deref()
                        .is_some_and(|t| t.starts_with("B_OWNED_")),
                    "round {round}: Tenant B reclaimed session title clobbered: {:?}",
                    hdr.title
                );
                let events_path = format!("/sessions/{sid}/events");
                let (ev_st, ev_body) =
                    send_plugin_http(&rig.kernel, AGENT, "GET", &events_path, &rig.tenant_b, None)
                        .await;
                assert_eq!(ev_st, 200);
                let serialized = serde_json::to_string(&ev_body).unwrap();
                assert!(
                    !serialized.contains(&secret),
                    "round {round}: DEFECT-5 cross-tenant transcript injection into Tenant B: {serialized}"
                );
                let mut q = BTreeMap::new();
                q.insert("q".to_string(), secret.clone());
                let (s_st, s_body) = send_plugin_http_with_query(
                    &rig.kernel,
                    AGENT,
                    "GET",
                    "/sessions/search",
                    q,
                    &rig.tenant_b,
                    None,
                )
                .await;
                assert_eq!(s_st, 200);
                assert_eq!(
                    s_body.as_array().map_or(0, Vec::len),
                    0,
                    "round {round}: Tenant B FTS5 search observed Tenant A secret: {s_body}"
                );
            }
        }
    }

    assert!(
        tenant_b_reclaimed_rounds > 0,
        "test must exercise at least one Tenant B reclaim round"
    );

    // Also verify EventBus TOPIC_AGENT_CMD_SEND fails closed on a reclaimed session
    // with PermissionDenied and zero transcript injection.
    let ws_sid = "eventbus-reclaim-check";
    rig.seed_tenant_a(ws_sid, "A_BUS").await;
    assert_eq!(
        send_plugin_http(
            &rig.kernel,
            AGENT,
            "DELETE",
            &format!("/sessions/{ws_sid}"),
            &rig.tenant_a,
            None,
        )
        .await
        .0,
        200
    );
    assert_eq!(
        send_plugin_http(
            &rig.kernel,
            AGENT,
            "POST",
            "/sessions",
            &rig.tenant_b,
            Some(json!({ "session_id": ws_sid, "title": "B_BUS_OWNED" })),
        )
        .await
        .0,
        200
    );
    let bus_err = rig
        .kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "host.ws",
            &rig.tenant_a,
            json!({ "session_id": ws_sid, "message": "BUS_SECRET_INJECT" }),
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(bus_err, RuntimeError::PermissionDenied { .. }),
        "expected PermissionDenied on cross-tenant EventBus send, got {bus_err:?}"
    );
    assert!(rig
        .sqlite
        .sessions()
        .load_events(ws_sid)
        .await
        .unwrap()
        .is_empty());

    rig.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attachment_reclaim_10_way_race_never_attaches_tenant_a_file_to_tenant_b() {
    let rig = TestRig::new("agistack-reclaim-att-race").await;
    let mut tenant_b_reclaimed_rounds = 0usize;

    for round in 0..15usize {
        let sid = format!("reclaim-att-r{round}");
        rig.seed_tenant_a(&sid, &format!("A_ATT_R{round}")).await;
        let payload_b64 = base64::engine::general_purpose::STANDARD
            .encode(format!("CONFIDENTIAL_ATTACHMENT_A_R{round}"));

        let (completed, deleted) = watch::channel(false);
        let barrier = Arc::new(Barrier::new(10));
        let mut handles = Vec::with_capacity(10);
        for idx in 0..10usize {
            let k = rig.kernel.clone();
            let sid_c = sid.clone();
            let b64_c = payload_b64.clone();
            let bar = Arc::clone(&barrier);
            if idx < 3 {
                let done = completed.clone();
                let caller = rig.tenant_a.clone();
                handles.push(tokio::spawn(async move {
                    let path = format!("/sessions/{sid_c}");
                    bar.wait().await;
                    let (st, body) =
                        send_plugin_http(&k, AGENT, "DELETE", &path, &caller, None).await;
                    if st == 200 {
                        done.send_replace(true);
                    }
                    (st, body, None::<String>)
                }));
            } else if idx < 6 {
                let caller = rig.tenant_a.clone();
                handles.push(tokio::spawn(async move {
                    let path = format!("/sessions/{sid_c}/attachments");
                    let body_in = json!({
                        "filename": format!("secret-a-r{round}-{idx}.txt"),
                        "mime_type": "text/plain",
                        "data_base64": b64_c
                    });
                    bar.wait().await;
                    let (st, body) =
                        send_plugin_http(&k, AGENT, "POST", &path, &caller, Some(body_in)).await;
                    let att_id = if st == 200 {
                        body.get("id").and_then(Value::as_str).map(str::to_string)
                    } else {
                        None
                    };
                    (st, body, att_id)
                }));
            } else {
                let deleted = deleted.clone();
                let caller = rig.tenant_b.clone();
                handles.push(tokio::spawn(async move {
                    let payload = json!({
                        "session_id": sid_c,
                        "title": format!("B_ATT_OWNED_R{round}_{idx}")
                    });
                    bar.wait().await;
                    let (st, body) = send_plugin_http(
                        &k,
                        AGENT,
                        "POST",
                        "/sessions",
                        &caller,
                        Some(payload.clone()),
                    )
                    .await;
                    let (st, body) = if st == 409 {
                        wait_for_reclaim_retry(idx, deleted).await;
                        send_plugin_http(&k, AGENT, "POST", "/sessions", &caller, Some(payload))
                            .await
                    } else {
                        (st, body)
                    };
                    (st, body, None::<String>)
                }));
            }
        }

        drop(completed);
        let mut uploaded_att_ids = Vec::new();
        for h in handles {
            let (status, body, att_id) = h.await.unwrap();
            assert!(
                status < 500,
                "round {round}: unexpected 5xx in attachment reclaim race: {status} {body}"
            );
            if let Some(id) = att_id {
                uploaded_att_ids.push(id);
            }
        }

        rig.assert_zero_default_rows(&format!("attachment reclaim round {round}"))
            .await;

        if let Some(hdr) = rig.harness.read_session_header(&sid).await.unwrap() {
            if hdr.tenant_id == "tenant-b" {
                tenant_b_reclaimed_rounds += 1;
                let att_path = format!("/sessions/{sid}/attachments");
                let (st, body) =
                    send_plugin_http(&rig.kernel, AGENT, "GET", &att_path, &rig.tenant_b, None)
                        .await;
                assert_eq!(st, 200);
                assert_eq!(
                    body.as_array().map_or(0, Vec::len),
                    0,
                    "round {round}: Tenant B reclaimed session exposed Tenant A attachment: {body}"
                );
                assert!(
                    rig.sqlite
                        .attachments()
                        .list_for_session(&sid)
                        .unwrap()
                        .is_empty(),
                    "round {round}: SQLite attachments table leaked Tenant A row into Tenant B session"
                );
                for att_id in &uploaded_att_ids {
                    let dl_path = format!("/attachments/{att_id}");
                    let (dl_st, _) =
                        send_plugin_http(&rig.kernel, AGENT, "GET", &dl_path, &rig.tenant_b, None)
                            .await;
                    assert!(
                        matches!(dl_st, 403 | 404),
                        "round {round}: Tenant B downloaded Tenant A attachment {att_id} with status {dl_st}"
                    );
                }
            }
        }
    }

    assert!(
        tenant_b_reclaimed_rounds > 0,
        "test must exercise at least one Tenant B attachment reclaim round"
    );

    rig.teardown().await;
}
