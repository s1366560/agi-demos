//! Regression tests for M3b Iteration 2 host plugin fixes (`G1-FIX-4` & `G1-FIX-6`).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use agistack_contracts::ServerWireFrame;
use agistack_harness::event_contracts::TOPIC_AGENT_SESSION_EVENTS;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext};
use serde_json::{json, Value};

use super::agent_runtime::{
    collect_lagged_wire_projections, record_recent_wire_session, AGENT_RUNTIME_PLUGIN_ID,
    RECENT_WIRE_SESSIONS_CAP,
};
use super::agent_runtime_tests::boot_cloud_agent_stack;
use super::skills_workflows::{SkillsRulesFactory, SKILLS_PLUGIN_ID};

async fn invoke_raw(
    kernel: &HostKernel,
    plugin_id: &str,
    method: &str,
    path: &str,
    principal: PrincipalContext,
    raw_body: &[u8],
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(plugin_id, method, path)
        .unwrap_or_else(|| panic!("route {plugin_id} {method} {path} not registered"));
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: plugin_id.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: raw_body.to_vec(),
        principal,
        trace_id: "m3b-i2-test".to_string(),
    };
    let resp = (matched.handler)(req).await;
    let status = resp.status;
    let bytes = resp.into_body_bytes().await.unwrap_or_default();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn http_sessions_and_fork_reject_traversal_and_oversized_session_ids() {
    let dir = std::env::temp_dir().join(format!("agistack-m3b-i2-sid-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let (kernel, _pm, rt, _sqlite) = boot_cloud_agent_stack(&dir, &db_path).await;
    let principal = PrincipalContext::local_desktop();

    // Seed a valid parent session with a completed turn so /fork can be tested against bad child IDs.
    let (st, created) = invoke_raw(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        principal.clone(),
        br#"{"session_id":"sess-parent-ok"}"#,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(created["session_id"], "sess-parent-ok");

    let (st_msg, _) = invoke_raw(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions/sess-parent-ok/messages",
        principal.clone(),
        br#"{"message":"hello"}"#,
    )
    .await;
    assert_eq!(st_msg, 200);

    let len_129 = "a".repeat(129);
    let len_128k = "x".repeat(131_072);
    let bad_ids = [
        "",
        "../etc",
        "a/b",
        "a\\b",
        "foo..bar",
        "bad id",
        "bad\tid",
        "bad\nid",
        "tenant:alpha",
        "TENANT:ALPHA",
        len_129.as_str(),
        len_128k.as_str(),
    ];

    for bad in bad_ids {
        let create_body = serde_json::to_vec(&json!({ "session_id": bad })).unwrap();
        let (st, _) = invoke_raw(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions",
            principal.clone(),
            &create_body,
        )
        .await;
        assert_eq!(
            st,
            400,
            "POST /sessions must return 400 for invalid session_id len={}",
            bad.len()
        );

        let fork_body = serde_json::to_vec(&json!({ "child_session_id": bad })).unwrap();
        let (st_fork, _) = invoke_raw(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions/sess-parent-ok/fork",
            principal.clone(),
            &fork_body,
        )
        .await;
        assert_eq!(
            st_fork, 400,
            "POST /sessions/sess-parent-ok/fork must return 400 for invalid child_session_id len={}",
            bad.len()
        );
    }

    // Verify none of the rejected session IDs were persisted.
    let headers = rt.list_session_headers().await.unwrap();
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0].session_id, "sess-parent-ok");

    // Verify TOPIC_AGENT_SESSION_EVENTS with after_seq = u64::MAX returns empty Vec cleanly (G1-FIX-6a).
    let replay_max = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_SESSION_EVENTS,
            "test",
            &principal,
            json!({
                "session_id": "sess-parent-ok",
                "after_seq": u64::MAX,
                "wire_dtos": true
            }),
        ))
        .await
        .unwrap();
    assert_eq!(replay_max["events"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn skills_reload_rejects_malformed_json_with_400_and_accepts_empty_body() {
    let dir = std::env::temp_dir().join(format!("agistack-m3b-i2-reload-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let kernel = HostKernel::new("desktop");
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new("desktop", &dir, kernel.clone(), ptc);
    pm.register_native_plugin(Arc::new(SkillsRulesFactory::new(dir.clone())));
    pm.bootstrap_all(&[SKILLS_PLUGIN_ID.to_string()]).await;

    let principal = PrincipalContext::local_desktop();

    // Malformed JSON MUST return 400 Bad Request (no silent untyped JSON swallow).
    let (st_bad, _) = invoke_raw(
        &kernel,
        SKILLS_PLUGIN_ID,
        "POST",
        "/reload",
        principal.clone(),
        b"{not-valid-json",
    )
    .await;
    assert_eq!(st_bad, 400);

    // Wrong field type MUST return 400 Bad Request.
    let (st_type, _) = invoke_raw(
        &kernel,
        SKILLS_PLUGIN_ID,
        "POST",
        "/reload",
        principal.clone(),
        br#"{"root": 12345}"#,
    )
    .await;
    assert_eq!(st_type, 400);

    // Empty body "" and empty object "{}" MUST succeed with 200 OK.
    let (st_empty, body_empty) = invoke_raw(
        &kernel,
        SKILLS_PLUGIN_ID,
        "POST",
        "/reload",
        principal.clone(),
        b"",
    )
    .await;
    assert_eq!(st_empty, 200);
    assert!(body_empty.get("skills_count").is_some());

    let (st_obj, body_obj) = invoke_raw(
        &kernel,
        SKILLS_PLUGIN_ID,
        "POST",
        "/reload",
        principal,
        b"{}",
    )
    .await;
    assert_eq!(st_obj, 200);
    assert!(body_obj.get("rules_count").is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wire_bridge_recent_sessions_caps_at_64_and_resyncs_only_verified_persisted_sessions() {
    let mut ring = VecDeque::new();
    for i in 0..80 {
        record_recent_wire_session(&mut ring, &format!("s-{i}"));
    }
    assert_eq!(ring.len(), RECENT_WIRE_SESSIONS_CAP);
    assert_eq!(ring.front().map(String::as_str), Some("s-16"));
    assert_eq!(ring.back().map(String::as_str), Some("s-79"));
    // Re-seeing an existing session moves it to back without duplicating.
    record_recent_wire_session(&mut ring, "s-20");
    assert_eq!(ring.len(), RECENT_WIRE_SESSIONS_CAP);
    assert_eq!(ring.back().map(String::as_str), Some("s-20"));

    let dir = std::env::temp_dir().join(format!("agistack-m3b-i2-lag-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("lag.db");
    {
        let (_k1, _pm1, rt1, _s1) = boot_cloud_agent_stack(&dir, &db_path).await;
        rt1.create_session_header_if_absent_for_tenant(
            "sess-evicted-alpha",
            "alpha",
            None,
            None,
            None,
        )
        .await
        .unwrap();
    }
    let dir2 = dir.join("reopened");
    std::fs::create_dir_all(&dir2).unwrap();
    let (_kernel, _pm, rt, _sqlite) = boot_cloud_agent_stack(&dir2, &db_path).await;
    assert!(
        !rt.active_session_ids()
            .await
            .contains(&"sess-evicted-alpha".to_string()),
        "test requires session to be absent from active_session_ids()"
    );

    let mut recent = VecDeque::new();
    record_recent_wire_session(&mut recent, "sess-evicted-alpha");
    record_recent_wire_session(&mut recent, "sess-deleted-ghost");

    let projections = collect_lagged_wire_projections(&rt, &recent).await;
    assert_eq!(projections.len(), 1);
    assert_eq!(projections[0].0, "alpha");
    match &projections[0].1 {
        ServerWireFrame::Projection { session_id, .. } => {
            assert_eq!(session_id, "sess-evicted-alpha");
        }
        other => panic!("expected Projection frame, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
