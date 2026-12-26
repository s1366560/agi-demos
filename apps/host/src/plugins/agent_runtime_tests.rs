//! Integration tests for persistent multi-tenant session isolation across
//! `agistack.agent-runtime` HTTP routes, EventBus handlers, restart recovery,
//! `agistack.memory-graph` distill bridge, and real `/api/v1/ws` WebSocket connections.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::SessionPersistencePort;
use agistack_harness::event_contracts::{
    TOPIC_AGENT_CMD_APPROVAL, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_CANCEL,
    TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_SNAPSHOT, TOPIC_AGENT_CMD_STEER,
    TOPIC_AGENT_SESSION_DISTILL, TOPIC_AGENT_SESSION_EVENTS, TOPIC_AGENT_SUBAGENT_SPAWN,
};
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext, RuntimeError,
};
use agistack_storage_sqlite::SqliteStore;
use base64::Engine;
use serde_json::{json, Value};

use crate::mock_model::LocalEchoModel;
use crate::plugins::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID};
use crate::plugins::test_support::TestLlmCapabilityFactory;
use crate::wiring::SqliteAttachmentAdapter;
use agistack_guest_adapters::memory_graph::{MemoryGraphFactory, MEMORY_PLUGIN_ID};
use agistack_llm_router::LLM_PLUGIN_ID;

fn make_principal(tenant: &str, role: &str) -> PrincipalContext {
    let mut permissions = BTreeSet::new();
    if role == "superadmin" {
        permissions.insert("*".to_string());
    } else if matches!(role, "owner" | "admin" | "member") {
        permissions.insert(format!("{AGENT_RUNTIME_PLUGIN_ID}:read"));
        permissions.insert(format!("{AGENT_RUNTIME_PLUGIN_ID}:write"));
        permissions.insert(format!("{MEMORY_PLUGIN_ID}:read"));
        permissions.insert(format!("{MEMORY_PLUGIN_ID}:write"));
    }
    PrincipalContext {
        tenant_id: tenant.to_string(),
        user_id: format!("usr-{tenant}-{role}"),
        email: format!("{role}@{tenant}.test"),
        role: role.to_string(),
        permissions,
        auth_method: "jwt".to_string(),
    }
}

pub(super) async fn call_route(
    kernel: &HostKernel,
    plugin_id: &str,
    method: &str,
    path: &str,
    query: BTreeMap<String, String>,
    principal: PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(plugin_id, method, path)
        .unwrap_or_else(|| panic!("route {plugin_id} {method} {path} not registered"));
    let bytes = body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: plugin_id.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query,
        headers: BTreeMap::new(),
        body: bytes,
        principal,
        trace_id: "test-trace".to_string(),
    };
    let resp = (matched.handler)(req).await;
    let val: Value = serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null);
    (resp.status, val)
}

pub(super) async fn boot_cloud_agent_stack(
    dir: &Path,
    db_path: &Path,
) -> (
    HostKernel,
    Arc<PluginManager>,
    Arc<HarnessRuntime>,
    SqliteStore,
) {
    let (kernel, pm, rt, store, _) = boot_cloud_agent_factory(dir, db_path, false).await;
    (kernel, pm, rt, store)
}

pub(super) async fn boot_cloud_agent_factory(
    dir: &Path,
    db_path: &Path,
    missing_model: bool,
) -> (
    HostKernel,
    Arc<PluginManager>,
    Arc<HarnessRuntime>,
    SqliteStore,
    Arc<AgentRuntimeFactory>,
) {
    boot_stack(
        dir,
        db_path,
        Arc::new(LocalEchoModel),
        missing_model,
        "cloud",
    )
    .await
}

pub(super) async fn boot_agent_with_model(
    dir: &Path,
    db_path: &Path,
    model: Arc<dyn SurfaceModelPort>,
) -> (
    HostKernel,
    Arc<PluginManager>,
    Arc<HarnessRuntime>,
    SqliteStore,
) {
    let (kernel, pm, rt, store, _) = boot_stack(dir, db_path, model, false, "cloud").await;
    (kernel, pm, rt, store)
}

async fn boot_stack(
    dir: &Path,
    db_path: &Path,
    model: Arc<dyn SurfaceModelPort>,
    missing_model: bool,
    profile: &str,
) -> (
    HostKernel,
    Arc<PluginManager>,
    Arc<HarnessRuntime>,
    SqliteStore,
    Arc<AgentRuntimeFactory>,
) {
    let sqlite = SqliteStore::open(db_path).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sqlite.sessions());

    let kernel = HostKernel::new(profile);
    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::FullAccess,
            ..HarnessConfig::default()
        },
        sessions,
        model,
    )
    .with_event_bus(kernel.events().clone())
    .with_attachments(Arc::new(SqliteAttachmentAdapter(sqlite.attachments())));
    let harness = if missing_model {
        harness.with_model_stream(|| None)
    } else {
        harness
    }
    .into_arc();

    let pm = PluginManager::new(
        profile,
        dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    let factory = Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        "full_access".to_string(),
    ));
    pm.register_native_plugin(factory.clone());
    pm.register_native_plugin(Arc::new(MemoryGraphFactory::new(
        Arc::new(sqlite.memories()),
        Arc::new(sqlite.graph()),
        None,
        None,
    )));
    let mut enabled = vec![
        LLM_PLUGIN_ID.to_string(),
        AGENT_RUNTIME_PLUGIN_ID.to_string(),
        MEMORY_PLUGIN_ID.to_string(),
    ];
    if profile == "desktop" {
        pm.register_native_plugin(Arc::new(agistack_cloud_edge::CloudEdgeFactory::new(
            profile,
        )));
        enabled.push(agistack_cloud_edge::CLOUD_EDGE_PLUGIN_ID.to_string());
    }
    pm.bootstrap_all(&enabled).await;
    (kernel, pm, harness, sqlite, factory)
}

#[tokio::test]
async fn multi_tenant_http_eventbus_and_restart_isolation() {
    let dir = std::env::temp_dir().join(format!("agistack-mt-agent-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("agistack.db");

    let tenant_a = make_principal("tenant-a", "member");
    let tenant_b = make_principal("tenant-b", "member");
    let tenant_b_owner = make_principal("tenant-b", "owner");
    let superadmin = make_principal("default", "superadmin");

    let (sess_a, att_id) = {
        let (kernel, _pm, harness, _sqlite) = boot_cloud_agent_stack(&dir, &db_path).await;

        // 1. A reported capability must match the independent write check.
        for (principal, allowed) in [
            (&tenant_a, false),
            (&tenant_b_owner, false),
            (&superadmin, true),
        ] {
            let (status, permissions) = call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                "GET",
                "/permissions",
                BTreeMap::new(),
                principal.clone(),
                None,
            )
            .await;
            assert_eq!(status, 200);
            assert_eq!(permissions["can_change"], allowed);
        }
        for p in [&tenant_a, &tenant_b_owner] {
            let (st, _) = call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                "PUT",
                "/permissions",
                BTreeMap::new(),
                p.clone(),
                Some(json!({ "preset": "read_only", "can_change": true })),
            )
            .await;
            assert_eq!(st, 403);
        }
        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "PUT",
            "/permissions",
            BTreeMap::new(),
            superadmin.clone(),
            Some(json!({ "preset": "full_access" })),
        )
        .await;
        assert_eq!(st, 200);

        // 2. Tenant A creates a session, sends a message, and uploads an attachment.
        let (st, created) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions",
            BTreeMap::new(),
            tenant_a.clone(),
            Some(json!({ "title": "Tenant A Private" })),
        )
        .await;
        assert_eq!(st, 200);
        let sess_a = created["session_id"].as_str().unwrap().to_string();
        let hdr = harness.read_session_header(&sess_a).await.unwrap().unwrap();
        assert_eq!(hdr.tenant_id, "tenant-a");

        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            &format!("/sessions/{sess_a}/messages"),
            BTreeMap::new(),
            tenant_a.clone(),
            Some(json!({ "message": "secretalpha quarterlyplan" })),
        )
        .await;
        assert_eq!(st, 200);

        let b64 = base64::engine::general_purpose::STANDARD.encode(b"confidential-a-bytes");
        let (st, att) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            &format!("/sessions/{sess_a}/attachments"),
            BTreeMap::new(),
            tenant_a.clone(),
            Some(json!({
                "filename": "report.txt",
                "mime_type": "text/plain",
                "data_base64": b64
            })),
        )
        .await;
        assert_eq!(st, 200);
        let att_id = att["id"].as_str().unwrap().to_string();

        // 3. GET /sessions and GET /sessions/search isolate tenant-a vs tenant-b.
        let (st, list_a) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            "/sessions",
            BTreeMap::new(),
            tenant_a.clone(),
            None,
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(list_a.as_array().unwrap().len(), 1);

        let (st, list_b) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            "/sessions",
            BTreeMap::new(),
            tenant_b.clone(),
            None,
        )
        .await;
        assert_eq!(st, 200);
        assert!(list_b.as_array().unwrap().is_empty());

        let (st, list_sa) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            "/sessions",
            BTreeMap::new(),
            superadmin.clone(),
            None,
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(list_sa.as_array().unwrap().len(), 1);

        let mut q = BTreeMap::new();
        q.insert("q".to_string(), "secretalpha".to_string());
        let (st, search_b) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            "/sessions/search",
            q.clone(),
            tenant_b.clone(),
            None,
        )
        .await;
        assert_eq!(st, 200);
        assert!(search_b.as_array().unwrap().is_empty());

        let (st, search_a) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            "/sessions/search",
            q,
            tenant_a.clone(),
            None,
        )
        .await;
        assert_eq!(st, 200);
        let hits_a = search_a.as_array().unwrap();
        assert!(!hits_a.is_empty());
        assert!(hits_a.iter().all(|h| h["session_id"] == sess_a));

        // 4. Tenant B MUST get 403 on every single-session route + attachment download + distill.
        let forbidden_routes: Vec<(&str, String, Option<Value>)> = vec![
            ("GET", format!("/sessions/{sess_a}"), None),
            ("DELETE", format!("/sessions/{sess_a}"), None),
            (
                "PUT",
                format!("/sessions/{sess_a}/title"),
                Some(json!({ "title": "Hijacked" })),
            ),
            (
                "PUT",
                format!("/sessions/{sess_a}/meta"),
                Some(json!({ "pinned": true })),
            ),
            ("GET", format!("/sessions/{sess_a}/events"), None),
            ("GET", format!("/sessions/{sess_a}/lineage"), None),
            ("GET", format!("/sessions/{sess_a}/export"), None),
            (
                "POST",
                format!("/sessions/{sess_a}/messages"),
                Some(json!({ "message": "hijack" })),
            ),
            (
                "POST",
                format!("/sessions/{sess_a}/steer"),
                Some(json!({ "message": "hijack" })),
            ),
            ("POST", format!("/sessions/{sess_a}/cancel"), None),
            ("POST", format!("/sessions/{sess_a}/fork"), Some(json!({}))),
            ("GET", format!("/sessions/{sess_a}/approvals"), None),
            (
                "POST",
                format!("/sessions/{sess_a}/approvals/call-1"),
                Some(json!({ "decision": "deny" })),
            ),
            ("GET", format!("/sessions/{sess_a}/attachments"), None),
            (
                "POST",
                format!("/sessions/{sess_a}/attachments"),
                Some(json!({
                    "filename": "evil.txt",
                    "mime_type": "text/plain",
                    "data_base64": b64
                })),
            ),
            ("GET", format!("/attachments/{att_id}"), None),
        ];
        for (method, path, body) in forbidden_routes {
            let (st, _) = call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                method,
                &path,
                BTreeMap::new(),
                tenant_b.clone(),
                body,
            )
            .await;
            assert_eq!(st, 403, "tenant-b must be 403 on {method} {path}");
        }

        // Verify Tenant B's failed DELETE did not remove Tenant A's session.
        assert!(harness
            .read_session_header(&sess_a)
            .await
            .unwrap()
            .is_some());

        // 5. Fork hijack prevention: Tenant B cannot fork own session onto Tenant A's session_id.
        let (st, created_b) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions",
            BTreeMap::new(),
            tenant_b.clone(),
            Some(json!({ "title": "Tenant B Own" })),
        )
        .await;
        assert_eq!(st, 200);
        let sess_b = created_b["session_id"].as_str().unwrap().to_string();

        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            &format!("/sessions/{sess_b}/fork"),
            BTreeMap::new(),
            tenant_b.clone(),
            Some(json!({ "child_session_id": sess_a })),
        )
        .await;
        assert_eq!(st, 409);

        // 6. Memory distill route maps EventBus PermissionDenied to HTTP 403.
        let (st, _) = call_route(
            &kernel,
            MEMORY_PLUGIN_ID,
            "POST",
            &format!("/distill/{sess_a}"),
            BTreeMap::new(),
            tenant_b.clone(),
            None,
        )
        .await;
        assert_eq!(st, 403);

        // 7. All session-scoped EventBus handlers reject cross-tenant callers with PermissionDenied.
        let event_checks = [
            (
                TOPIC_AGENT_CMD_AUTHORIZE,
                json!({ "session_id": sess_a, "create_if_missing": false }),
            ),
            (TOPIC_AGENT_CMD_SNAPSHOT, json!({ "session_id": sess_a })),
            (
                TOPIC_AGENT_CMD_SEND,
                json!({ "session_id": sess_a, "message": "hi" }),
            ),
            (
                TOPIC_AGENT_CMD_STEER,
                json!({ "session_id": sess_a, "message": "hi" }),
            ),
            (TOPIC_AGENT_CMD_CANCEL, json!({ "session_id": sess_a })),
            (
                TOPIC_AGENT_CMD_APPROVAL,
                json!({ "session_id": sess_a, "call_id": "c1", "decision": "deny" }),
            ),
            (
                TOPIC_AGENT_SUBAGENT_SPAWN,
                json!({ "parent_session_id": sess_a, "prompt": "hi" }),
            ),
            (TOPIC_AGENT_SESSION_EVENTS, json!({ "session_id": sess_a })),
            (TOPIC_AGENT_SESSION_DISTILL, json!({ "session_id": sess_a })),
        ];
        for (topic, payload) in event_checks {
            let err = kernel
                .events()
                .request(EventEnvelope::new(topic, "test", &tenant_b, payload))
                .await
                .unwrap_err();
            assert!(
                matches!(err, RuntimeError::PermissionDenied { .. }),
                "expected PermissionDenied on {topic}, got {err:?}"
            );
        }

        kernel.dispose().await;
        (sess_a, att_id)
    };

    // 8. Restart recovery: reopen the exact same SQLite DB with empty in-memory caches.
    {
        let (kernel, _pm, harness, _sqlite) = boot_cloud_agent_stack(&dir, &db_path).await;

        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            &format!("/sessions/{sess_a}"),
            BTreeMap::new(),
            tenant_b.clone(),
            None,
        )
        .await;
        assert_eq!(st, 403, "restart must preserve tenant-a ownership");

        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            &format!("/attachments/{att_id}"),
            BTreeMap::new(),
            tenant_b.clone(),
            None,
        )
        .await;
        assert_eq!(st, 403);

        // Tenant A still accesses its session and attachment cleanly.
        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            &format!("/sessions/{sess_a}"),
            BTreeMap::new(),
            tenant_a.clone(),
            None,
        )
        .await;
        assert_eq!(st, 200);

        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "GET",
            &format!("/attachments/{att_id}"),
            BTreeMap::new(),
            tenant_a.clone(),
            None,
        )
        .await;
        assert_eq!(st, 200);

        // Superadmin forking tenant-a's session preserves tenant-a ownership on the child.
        let (st, forked) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            &format!("/sessions/{sess_a}/fork"),
            BTreeMap::new(),
            superadmin.clone(),
            Some(json!({})),
        )
        .await;
        assert_eq!(st, 200);
        let child_id = forked["session_id"].as_str().unwrap();
        let child_hdr = harness
            .read_session_header(child_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(child_hdr.tenant_id, "tenant-a");

        kernel.dispose().await;
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn session_id_validation_rejects_padded_ids_and_orphan_attachments_fail_closed() {
    let dir = std::env::temp_dir().join(format!("agistack-sid-val-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("agistack.db");

    let (kernel, _pm, harness, sqlite) = boot_cloud_agent_stack(&dir, &db_path).await;
    let default_member = make_principal("default", "member");
    let tenant_b = make_principal("tenant-b", "member");
    let superadmin = make_principal("default", "superadmin");

    let (st, created) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        BTreeMap::new(),
        tenant_b.clone(),
        Some(json!({ "session_id": "valid-b-1", "title": "Valid B" })),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(created["session_id"], "valid-b-1");

    // Duplicate supplied session_id fails with 409 Conflict.
    let (st, _) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        BTreeMap::new(),
        default_member.clone(),
        Some(json!({ "session_id": "valid-b-1" })),
    )
    .await;
    assert_eq!(st, 409);

    let b64 = base64::engine::general_purpose::STANDARD.encode(b"secret-padded-bytes");
    for bad_sid in [" padded-b", "padded-b ", " padded-b ", "ctrl\nb", "nul\0b"] {
        // POST /sessions with invalid supplied session_id -> 400.
        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions",
            BTreeMap::new(),
            tenant_b.clone(),
            Some(json!({ "session_id": bad_sid })),
        )
        .await;
        assert_eq!(st, 400, "POST /sessions must reject {bad_sid:?}");

        // HTTP single-session routes with padded/control session_id -> 400.
        for (method, path, body) in [
            ("GET", format!("/sessions/{bad_sid}"), None),
            ("DELETE", format!("/sessions/{bad_sid}"), None),
            (
                "PUT",
                format!("/sessions/{bad_sid}/meta"),
                Some(json!({ "pinned": true })),
            ),
            (
                "POST",
                format!("/sessions/{bad_sid}/messages"),
                Some(json!({ "message": "private leak attempt" })),
            ),
            (
                "POST",
                format!("/sessions/{bad_sid}/attachments"),
                Some(json!({
                    "filename": "a.txt",
                    "mime_type": "text/plain",
                    "data_base64": b64
                })),
            ),
            ("POST", format!("/sessions/{bad_sid}/fork"), Some(json!({}))),
            (
                "POST",
                "/sessions/valid-b-1/fork".to_string(),
                Some(json!({ "child_session_id": bad_sid })),
            ),
        ] {
            let (st, _) = call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                method,
                &path,
                BTreeMap::new(),
                tenant_b.clone(),
                body,
            )
            .await;
            assert_eq!(st, 400, "{method} {path} must reject {bad_sid:?}");
        }

        // EventBus handlers reject padded/control session_id.
        for (topic, payload) in [
            (
                TOPIC_AGENT_CMD_AUTHORIZE,
                json!({ "session_id": bad_sid, "create_if_missing": true }),
            ),
            (
                TOPIC_AGENT_CMD_SEND,
                json!({ "session_id": bad_sid, "message": "leak" }),
            ),
            (
                TOPIC_AGENT_SUBAGENT_SPAWN,
                json!({ "parent_session_id": bad_sid, "prompt": "leak" }),
            ),
        ] {
            assert!(
                kernel
                    .events()
                    .request(EventEnvelope::new(topic, "test", &tenant_b, payload))
                    .await
                    .is_err(),
                "{topic} must reject {bad_sid:?}"
            );
        }
    }

    // Zero ghost "default"-owned sessions were created in SQLite!
    let all_headers = harness.list_session_headers().await.unwrap();
    assert!(
        all_headers.iter().all(|h| h.tenant_id == "tenant-b"),
        "expected only tenant-b sessions, found: {all_headers:?}"
    );

    // Orphaned attachment (no session_headers row) MUST fail closed (403) for non-superadmin
    // callers even in tenant "default", while remaining accessible to platform superadmin.
    let orphan = sqlite
        .attachments()
        .save_bytes(
            "orphan-no-header",
            "secret.txt",
            "text/plain",
            b"orphan-secret",
            1_000,
        )
        .unwrap();
    let (st_def, _) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "GET",
        &format!("/attachments/{}", orphan.id),
        BTreeMap::new(),
        default_member.clone(),
        None,
    )
    .await;
    assert_eq!(
        st_def, 403,
        "default tenant must NOT download orphaned attachment"
    );

    let (st_sa, _) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "GET",
        &format!("/attachments/{}", orphan.id),
        BTreeMap::new(),
        superadmin.clone(),
        None,
    )
    .await;
    assert_eq!(st_sa, 200);

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[path = "agent_operation_tests.rs"]
mod operation_tests;

#[path = "plugin_projection_tests.rs"]
mod plugin_projection_tests;

#[path = "shared_recovery_tests.rs"]
mod shared_recovery_tests;
