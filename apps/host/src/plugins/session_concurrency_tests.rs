//! Multi-thread concurrency and restart durability regression tests for:
//! - Atomic `POST /sessions` 20-way race (10 Tenant A + 10 Tenant B): strictly 1 `200`,
//!   19 `409`s, 0 `500`s, and zero cross-tenant/same-tenant metadata clobber.
//! - Concurrent `POST /sessions/{id}/fork` 10-way race and `POST /sessions` vs
//!   `POST /sessions/{id}/fork` race: strictly 1 `200`, 9 `409`s, 0 `500`s, zero clobber.
//! - Non-`"default"` tenant superadmin `agistack.llm-router` `POST /configure` persists
//!   across host restart while keeping caller principal in `TOPIC_LLM_REBIND` audit.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionLog, SessionPersistencePort,
    SurfaceOp, TurnEndReason,
};
use agistack_harness::event_contracts::TOPIC_LLM_REBIND;
use agistack_harness::{HarnessConfig, HarnessRuntime};
use agistack_llm::ModelsDevRegistry;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_storage_sqlite::SqliteStore;
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::{json, Value};
use tokio::sync::Barrier;

use crate::mock_model::LocalEchoModel;
use crate::plugins::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID as AGENT};
use crate::plugins::llm_and_tools::{LlmRouterFactory, SharedModelSlot, LLM_PLUGIN_ID as LLM};
use crate::plugins::SqliteScopedStorageAdapter;

async fn send_plugin_http(
    kernel: &HostKernel,
    plugin: &str,
    method: &str,
    path: &str,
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
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal: caller.clone(),
        trace_id: "session-concurrency-test".to_string(),
    };
    let resp = (matched.handler)(req).await;
    (
        resp.status,
        serde_json::from_slice(&resp.body).unwrap_or(Value::Null),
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

fn disable_llm_autosync(pm: &PluginManager) {
    let _ = pm.update_plugin_config(
        LLM,
        json!({
            "provider": "local",
            "base_url": "",
            "model": "echo",
            "api_key": "",
            "catalog_url": "https://models.dev",
            "auto_sync_catalog": false
        }),
    );
}

async fn seed_forkable_session(
    sqlite: &SqliteStore,
    kernel: &HostKernel,
    caller: &PrincipalContext,
    session_id: &str,
    workspace_root: &str,
) {
    let (st, body) = send_plugin_http(
        kernel,
        AGENT,
        "POST",
        "/sessions",
        caller,
        Some(json!({
            "session_id": session_id,
            "title": format!("Parent {session_id}"),
            "workspace_root": workspace_root,
        })),
    )
    .await;
    assert_eq!(st, 200, "failed seeding parent {session_id}: {body}");

    let mut log = SessionLog::new(session_id);
    log.append(
        SessionEventPayload::TurnStart { turn: 1 },
        10,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();
    log.append(
        SessionEventPayload::UserMessage {
            message_id: format!("m-{session_id}"),
            content: vec![ContentBlock::Text {
                text: "seed turn".into(),
            }],
            source: MessageSource::User,
        },
        11,
        Some(SurfaceOp::Append),
        vec![],
        "",
        false,
    )
    .unwrap();
    log.append(
        SessionEventPayload::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Completed,
        },
        12,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();
    sqlite
        .sessions()
        .append_events(session_id, log.events())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_sessions_20_way_race_is_atomic_with_zero_metadata_clobber() {
    let dir = std::env::temp_dir().join(format!("agistack-20way-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let slot = SharedModelSlot {
        inner: Arc::new(RwLock::new((
            "local".into(),
            "echo".into(),
            Arc::clone(&model),
            false,
        ))),
    };
    let kernel = HostKernel::new("cloud");
    let harness = HarnessRuntime::new(HarnessConfig::default(), Arc::new(sqlite.sessions()), model)
        .with_event_bus(kernel.events().clone(), true)
        .into_arc();

    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        slot,
        "full_access".into(),
    )));
    pm.bootstrap_all(&[AGENT.to_string()]).await;

    let tenant_a = role_principal(&kernel, "tenant-a", "member");
    let tenant_b = role_principal(&kernel, "tenant-b", "member");

    for round in 0..10usize {
        let sid = format!("race-20way-r{round}");
        let barrier = Arc::new(Barrier::new(20));
        let mut handles = Vec::with_capacity(20);

        for idx in 0..20usize {
            let is_a = idx < 10;
            let k = kernel.clone();
            let caller = if is_a {
                tenant_a.clone()
            } else {
                tenant_b.clone()
            };
            let tenant_name = if is_a { "tenant-a" } else { "tenant-b" }.to_string();
            let title = if is_a {
                format!("TITLE_A{idx}_R{round}")
            } else {
                format!("TITLE_B{idx}_R{round}")
            };
            let preset = if is_a {
                format!("preset_A{idx}_R{round}")
            } else {
                format!("preset_B{idx}_R{round}")
            };
            // On odd rounds half the callers omit workspace_root so we also prove
            // no losing caller can inject workspace_root into a None column.
            let workspace = if round % 2 == 1 && idx % 2 == 0 {
                None
            } else if is_a {
                Some(format!("/ws/a{idx}/r{round}"))
            } else {
                Some(format!("/ws/b{idx}/r{round}"))
            };
            let sid_c = sid.clone();
            let bar = Arc::clone(&barrier);

            handles.push(tokio::spawn(async move {
                let mut payload = json!({
                    "session_id": sid_c,
                    "title": title,
                    "preset_id": preset,
                });
                if let Some(ws) = &workspace {
                    payload["workspace_root"] = json!(ws);
                }
                bar.wait().await;
                let (status, _body) =
                    send_plugin_http(&k, AGENT, "POST", "/sessions", &caller, Some(payload)).await;
                (status, tenant_name, title, preset, workspace)
            }));
        }

        let mut results = Vec::with_capacity(20);
        for h in handles {
            results.push(h.await.unwrap());
        }

        let winners: Vec<_> = results.iter().filter(|r| r.0 == 200).collect();
        let conflicts = results.iter().filter(|r| r.0 == 409).count();
        let errors_500 = results.iter().filter(|r| r.0 >= 500).count();

        assert_eq!(
            winners.len(),
            1,
            "round {round}: expected strictly 1 winner (200), got {winners:?}"
        );
        assert_eq!(
            conflicts, 19,
            "round {round}: expected strictly 19 conflicts (409), got {conflicts}"
        );
        assert_eq!(errors_500, 0, "round {round}: expected 0 5xx responses");

        let (_, win_tenant, win_title, win_preset, win_ws) = winners[0];
        let hdr = harness
            .read_session_header(&sid)
            .await
            .unwrap()
            .expect("winning session header must exist in SQLite");
        assert_eq!(
            &hdr.tenant_id, win_tenant,
            "round {round}: persisted tenant_id diverged from winner"
        );
        assert_eq!(
            hdr.title.as_deref(),
            Some(win_title.as_str()),
            "round {round}: persisted title was clobbered"
        );
        assert_eq!(
            hdr.agent_preset.as_deref(),
            Some(win_preset.as_str()),
            "round {round}: persisted agent_preset was clobbered"
        );
        assert_eq!(
            hdr.workspace_root.as_deref(),
            win_ws.as_deref(),
            "round {round}: persisted workspace_root was clobbered"
        );

        let (winner_p, loser_p) = if win_tenant == "tenant-a" {
            (&tenant_a, &tenant_b)
        } else {
            (&tenant_b, &tenant_a)
        };
        let get_path = format!("/sessions/{sid}");
        assert_eq!(
            send_plugin_http(&kernel, AGENT, "GET", &get_path, winner_p, None)
                .await
                .0,
            200
        );
        assert_eq!(
            send_plugin_http(&kernel, AGENT, "GET", &get_path, loser_p, None)
                .await
                .0,
            403
        );
    }

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fork_10_way_race_and_create_vs_fork_race_return_409_with_zero_500_or_clobber() {
    let dir = std::env::temp_dir().join(format!("agistack-fork-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let slot = SharedModelSlot {
        inner: Arc::new(RwLock::new((
            "local".into(),
            "echo".into(),
            Arc::clone(&model),
            false,
        ))),
    };
    let kernel = HostKernel::new("cloud");
    let harness = HarnessRuntime::new(HarnessConfig::default(), Arc::new(sqlite.sessions()), model)
        .with_event_bus(kernel.events().clone(), true)
        .into_arc();

    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        slot,
        "full_access".into(),
    )));
    pm.bootstrap_all(&[AGENT.to_string()]).await;

    let tenant_a = role_principal(&kernel, "tenant-a", "member");
    let tenant_b = role_principal(&kernel, "tenant-b", "member");

    seed_forkable_session(&sqlite, &kernel, &tenant_a, "parent-a", "/ws/parent-a").await;
    seed_forkable_session(&sqlite, &kernel, &tenant_b, "parent-b", "/ws/parent-b").await;

    // Part A: 10-way concurrent POST /sessions/{id}/fork (5 Tenant A + 5 Tenant B) -> 1x 200, 9x 409, 0x 500.
    for round in 0..8usize {
        let child = format!("fork-race-child-r{round}");
        let barrier = Arc::new(Barrier::new(10));
        let mut handles = Vec::with_capacity(10);

        for idx in 0..10usize {
            let is_a = idx < 5;
            let k = kernel.clone();
            let caller = if is_a {
                tenant_a.clone()
            } else {
                tenant_b.clone()
            };
            let parent = if is_a { "parent-a" } else { "parent-b" };
            let tenant_name = if is_a { "tenant-a" } else { "tenant-b" };
            let child_c = child.clone();
            let bar = Arc::clone(&barrier);

            handles.push(tokio::spawn(async move {
                let path = format!("/sessions/{parent}/fork");
                bar.wait().await;
                let (st, _body) = send_plugin_http(
                    &k,
                    AGENT,
                    "POST",
                    &path,
                    &caller,
                    Some(json!({ "child_session_id": child_c })),
                )
                .await;
                (st, tenant_name, parent)
            }));
        }

        let mut results = Vec::with_capacity(10);
        for h in handles {
            results.push(h.await.unwrap());
        }

        let winners: Vec<_> = results.iter().filter(|r| r.0 == 200).collect();
        let conflicts = results.iter().filter(|r| r.0 == 409).count();
        let errors_500 = results.iter().filter(|r| r.0 >= 500).count();
        assert_eq!(
            winners.len(),
            1,
            "fork round {round}: expected 1 winner, got {results:?}"
        );
        assert_eq!(conflicts, 9, "fork round {round}: expected 9 conflicts");
        assert_eq!(
            errors_500, 0,
            "fork round {round}: expected 0 5xx, got {results:?}"
        );

        let (_, win_tenant, win_parent) = winners[0];
        let hdr = harness
            .read_session_header(&child)
            .await
            .unwrap()
            .expect("forked child header must exist");
        assert_eq!(hdr.tenant_id, *win_tenant);
        assert_eq!(hdr.parent_session_id.as_deref(), Some(*win_parent));
        let expected_ws = if *win_tenant == "tenant-a" {
            "/ws/parent-a"
        } else {
            "/ws/parent-b"
        };
        assert_eq!(hdr.workspace_root.as_deref(), Some(expected_ws));

        let (winner_p, loser_p) = if *win_tenant == "tenant-a" {
            (&tenant_a, &tenant_b)
        } else {
            (&tenant_b, &tenant_a)
        };
        let get_path = format!("/sessions/{child}");
        assert_eq!(
            send_plugin_http(&kernel, AGENT, "GET", &get_path, winner_p, None)
                .await
                .0,
            200
        );
        assert_eq!(
            send_plugin_http(&kernel, AGENT, "GET", &get_path, loser_p, None)
                .await
                .0,
            403
        );
    }

    // Part B: 10-way POST /sessions/parent-a/fork (Tenant A) vs POST /sessions (Tenant B).
    for round in 0..8usize {
        let target = format!("mixed-fork-create-r{round}");
        let barrier = Arc::new(Barrier::new(10));
        let mut handles = Vec::with_capacity(10);

        for idx in 0..10usize {
            let is_fork = idx < 5;
            let k = kernel.clone();
            let target_c = target.clone();
            let bar = Arc::clone(&barrier);
            if is_fork {
                let caller = tenant_a.clone();
                handles.push(tokio::spawn(async move {
                    bar.wait().await;
                    let (st, _body) = send_plugin_http(
                        &k,
                        AGENT,
                        "POST",
                        "/sessions/parent-a/fork",
                        &caller,
                        Some(json!({ "child_session_id": target_c })),
                    )
                    .await;
                    (st, true, String::new(), String::new(), String::new())
                }));
            } else {
                let caller = tenant_b.clone();
                let title = format!("CLOBBER_B{idx}_R{round}");
                let preset = format!("preset_B{idx}_R{round}");
                let ws = format!("/ws/clobber-b{idx}/r{round}");
                handles.push(tokio::spawn(async move {
                    let payload = json!({
                        "session_id": target_c,
                        "title": title,
                        "preset_id": preset,
                        "workspace_root": ws,
                    });
                    bar.wait().await;
                    let (st, _body) =
                        send_plugin_http(&k, AGENT, "POST", "/sessions", &caller, Some(payload))
                            .await;
                    (st, false, title, preset, ws)
                }));
            }
        }

        let mut results = Vec::with_capacity(10);
        for h in handles {
            results.push(h.await.unwrap());
        }

        let winners: Vec<_> = results.iter().filter(|r| r.0 == 200).collect();
        let conflicts = results.iter().filter(|r| r.0 == 409).count();
        let errors_500 = results.iter().filter(|r| r.0 >= 500).count();
        assert_eq!(
            winners.len(),
            1,
            "mixed round {round}: expected 1 winner, got {results:?}"
        );
        assert_eq!(conflicts, 9, "mixed round {round}: expected 9 conflicts");
        assert_eq!(
            errors_500, 0,
            "mixed round {round}: expected 0 5xx, got {results:?}"
        );

        let hdr = harness
            .read_session_header(&target)
            .await
            .unwrap()
            .expect("winning session header must exist");
        let (_, won_by_fork, win_title, win_preset, win_ws) = winners[0];
        if *won_by_fork {
            assert_eq!(hdr.tenant_id, "tenant-a");
            assert_eq!(hdr.parent_session_id.as_deref(), Some("parent-a"));
            assert_eq!(
                hdr.title, None,
                "mixed round {round}: losing POST /sessions clobbered forked title"
            );
            assert_eq!(
                hdr.agent_preset, None,
                "mixed round {round}: losing POST /sessions clobbered forked preset"
            );
            assert_eq!(
                hdr.workspace_root.as_deref(),
                Some("/ws/parent-a"),
                "mixed round {round}: losing POST /sessions clobbered forked workspace"
            );
        } else {
            assert_eq!(hdr.tenant_id, "tenant-b");
            assert_eq!(hdr.parent_session_id, None);
            assert_eq!(hdr.title.as_deref(), Some(win_title.as_str()));
            assert_eq!(hdr.agent_preset.as_deref(), Some(win_preset.as_str()));
            assert_eq!(hdr.workspace_root.as_deref(), Some(win_ws.as_str()));
        }
    }

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn non_default_tenant_superadmin_llm_rebind_persists_across_restart() {
    let dir = std::env::temp_dir().join(format!("agistack-llm-restart-{}", uuid::Uuid::new_v4()));
    let pm_dir_1 = dir.join("pm1");
    let pm_dir_2 = dir.join("pm2");
    std::fs::create_dir_all(&pm_dir_1).unwrap();
    std::fs::create_dir_all(&pm_dir_2).unwrap();

    let vault = Arc::new(ApplicationCredentialVault::open(&dir).unwrap());
    let registry = Arc::new(ModelsDevRegistry::new(
        Some(dir.join("models_dev_catalog.json")),
        Some("https://models.dev".to_string()),
    ));
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();

    // Boot 1: seed "default" active binding, then rebind as non-"default" tenant superadmin.
    let model_1: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let slot_1 = SharedModelSlot {
        inner: Arc::new(RwLock::new((
            "local".into(),
            "echo".into(),
            Arc::clone(&model_1),
            false,
        ))),
    };
    let kernel_1 = HostKernel::new("cloud");
    kernel_1.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));
    let pm_1 = PluginManager::new(
        "cloud",
        &pm_dir_1,
        kernel_1.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm_1.register_native_plugin(Arc::new(LlmRouterFactory::new(
        slot_1.clone(),
        Arc::clone(&registry),
        Some(Arc::clone(&vault)),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    )));
    disable_llm_autosync(&pm_1);
    pm_1.bootstrap_all(&[LLM.to_string()]).await;

    let default_sa = role_principal(&kernel_1, "default", "superadmin");
    let ops_sa = role_principal(&kernel_1, "tenant-ops", "superadmin");

    let (st, body) = send_plugin_http(
        &kernel_1,
        LLM,
        "POST",
        "/configure",
        &default_sa,
        Some(json!({
            "provider_id": "openai_compatible",
            "model": "old-default-model",
            "base_url": "https://gateway.example.com/v1",
            "api_key": "sk-restart-canary-1234",
            "activate": true
        })),
    )
    .await;
    assert_eq!(st, 200, "default superadmin configure failed: {body}");
    assert_eq!(slot_1.inner.read().unwrap().1, "old-default-model");

    let (st, body) = send_plugin_http(
        &kernel_1,
        LLM,
        "POST",
        "/configure",
        &ops_sa,
        Some(json!({
            "provider_id": "openai_compatible",
            "model": "new-ops-model",
            "base_url": "https://gateway.example.com/v1",
            "activate": true
        })),
    )
    .await;
    assert_eq!(st, 200, "tenant-ops superadmin configure failed: {body}");
    assert_eq!(slot_1.inner.read().unwrap().1, "new-ops-model");

    // Verify TOPIC_LLM_REBIND audit preserves the tenant-ops superadmin identity.
    let rebind_evt = kernel_1
        .events()
        .recent_events(None, 20)
        .into_iter()
        .rev()
        .find(|e| e.topic == TOPIC_LLM_REBIND)
        .expect("TOPIC_LLM_REBIND audit event must be recorded");
    assert_eq!(rebind_evt.tenant_id, "tenant-ops");
    assert_eq!(rebind_evt.user_id, ops_sa.user_id);

    kernel_1.dispose().await;

    // Boot 2 (simulated restart): fresh SharedModelSlot, HostKernel, PluginManager, and LlmRouterPlugin
    // attached to the SAME SQLite KV storage and vault (with clean pm_dir_2 settings = local/echo).
    let model_2: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let slot_2 = SharedModelSlot {
        inner: Arc::new(RwLock::new((
            "local".into(),
            "echo".into(),
            Arc::clone(&model_2),
            false,
        ))),
    };
    let kernel_2 = HostKernel::new("cloud");
    kernel_2.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));
    let pm_2 = PluginManager::new(
        "cloud",
        &pm_dir_2,
        kernel_2.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm_2.register_native_plugin(Arc::new(LlmRouterFactory::new(
        slot_2.clone(),
        Arc::clone(&registry),
        Some(Arc::clone(&vault)),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    )));
    disable_llm_autosync(&pm_2);
    pm_2.bootstrap_all(&[LLM.to_string()]).await;

    let (restored_provider, restored_model) = {
        let g = slot_2.inner.read().unwrap();
        (g.0.clone(), g.1.clone())
    };
    assert_eq!(restored_provider, "openai_compatible");
    assert_eq!(
        restored_model, "new-ops-model",
        "restart must restore tenant-ops superadmin's rebound model rather than rolling back to old-default-model"
    );

    let (st, status_after) =
        send_plugin_http(&kernel_2, LLM, "GET", "/status", &ops_sa, None).await;
    assert_eq!(st, 200);
    assert_eq!(status_after["provider"], "openai_compatible");
    assert_eq!(status_after["model"], "new-ops-model");

    kernel_2.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
