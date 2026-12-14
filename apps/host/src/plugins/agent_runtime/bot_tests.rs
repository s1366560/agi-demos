//! Exercise the actual event boundary without importing Agent internals in Bot code.
use super::*;
use crate::{mock_model::LocalEchoModel, plugins::bot_bridges};
use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_harness::HarnessConfig;
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest};
use agistack_storage_sqlite::SqliteStore;
use std::time::Duration;

async fn submit(kernel: &HostKernel, who: &PrincipalContext, action: &str) -> RuntimeResult<Value> {
    kernel
        .events()
        .request(EventEnvelope::new(
            "bot.agent.v1",
            "agistack.bot",
            who,
            json!({
                "task_id":"isolated-delegation","target":"agent:default","action":action,
                "message":"Roundtrip","timeout_ms":10000
            }),
        ))
        .await
}

async fn sessions(kernel: &HostKernel, path: String) -> (u16, Value) {
    let route = kernel
        .routes()
        .match_route(AGENT_RUNTIME_PLUGIN_ID, "GET", &path)
        .unwrap();
    let req = PluginHttpRequest {
        method: "GET".into(),
        plugin_id: AGENT_RUNTIME_PLUGIN_ID.into(),
        relative_path: path,
        full_path: route.info.full_path.clone(),
        path_params: route.path_params,
        query: Default::default(),
        headers: Default::default(),
        body: vec![],
        principal: PrincipalContext::local_desktop(),
        trace_id: String::new(),
    };
    let r = (route.handler)(req).await;
    (r.status, serde_json::from_slice(r.body_bytes()).unwrap())
}

#[tokio::test]
async fn bot_bridges_agent_roundtrip_session_guard_and_read_only_recovery() {
    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let db = SqliteStore::open_in_memory().unwrap();
    let harness =
        HarnessRuntime::new(HarnessConfig::default(), Arc::new(db.sessions()), model).into_arc();
    let k = HostKernel::new("bot-bridge-roundtrip");
    k.mount_plugin(
        Arc::new(AgentRuntimePlugin::new(harness.clone(), "read_only".into())),
        None,
        None,
    )
    .await
    .unwrap();
    let bridge = &bot_bridges::factories()[0];
    k.mount_plugin(bridge.build(), None, None).await.unwrap();
    let p = PrincipalContext::local_desktop();
    let mut viewer = p.clone();
    viewer.role = "viewer".into();
    viewer.auth_method = "jwt".into();
    viewer.permissions.clear();
    assert!(submit(&k, &viewer, "start").await.is_err());
    assert_eq!(submit(&k, &p, "start").await.unwrap()["status"], "running");
    let answer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let progress = submit(&k, &p, "poll").await.unwrap();
            if progress["status"] != "running" {
                break progress;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(answer["status"], "completed", "{answer}");
    assert!(answer["text"].as_str().unwrap().contains("Roundtrip"));
    let ids = harness.list_sessions().await.unwrap();
    assert!(ids.is_empty());
    let active = harness.active_session_ids().await;
    let sid = &active[0];
    assert!(!harness
        .read_session_header(sid)
        .await
        .unwrap()
        .unwrap()
        .visibility
        .is_public());
    assert_eq!(sessions(&k, "/sessions".into()).await, (200, json!([])));
    assert_eq!(sessions(&k, format!("/sessions/{sid}")).await.0, 404);
    let as_ws = EventEnvelope::new(
        TOPIC_AGENT_CMD_SNAPSHOT,
        "host.ws",
        &p,
        json!({"session_id":sid}),
    );
    assert!(k.events().request(as_ws).await.is_err());
    // Lagged wire recovery uses the union of active and recent sessions.
    let recent = VecDeque::from([sid.clone()]);
    assert!(collect_lagged_wire_projections(&harness, &recent)
        .await
        .is_empty());
    assert_eq!(
        sessions(&k, format!("/sessions/{sid}/attachments")).await.0,
        404
    );
    for (source, payload) in [
        ("host.ws", json!({"session_id":sid})),
        (
            "agistack.bot-agent-bridge",
            json!({"session_id":sid,"principal":p}),
        ),
    ] {
        let req = EventEnvelope::new(TOPIC_AGENT_SESSION_EVENTS, source, &p, payload);
        assert!(k.events().request(req).await.is_err());
    }
    let mut other_tenant = p.clone();
    other_tenant.tenant_id = "other".into();
    let req = EventEnvelope::new(
        TOPIC_AGENT_SESSION_EVENTS,
        "agistack.bot-agent-bridge",
        &other_tenant,
        json!({"session_id":sid}),
    );
    assert!(k.events().request(req).await.is_err());
    let mut other = p.clone();
    other.user_id = "someone-else".into();
    for (source, principal) in [
        ("different.plugin", &p),
        ("agistack.bot-agent-bridge", &other),
    ] {
        let req = EventEnvelope::new(
            TOPIC_AGENT_SESSION_EVENTS,
            source,
            principal,
            json!({"private":true,"session_id":sid}),
        );
        assert!(k.events().request(req).await.is_err());
    }
    assert_eq!(
        submit(&k, &other, "poll").await.unwrap()["status"],
        "unknown"
    );
    assert_eq!(harness.list_sessions().await.unwrap(), ids);
    k.unload_plugin("agistack.bot-agent-bridge", false)
        .await
        .unwrap();
    k.mount_plugin(bridge.build(), None, None).await.unwrap();
    assert_eq!(submit(&k, &p, "poll").await.unwrap(), answer);
    k.unload_plugin(AGENT_RUNTIME_PLUGIN_ID, false)
        .await
        .unwrap();
    assert_eq!(submit(&k, &p, "list").await.unwrap()["targets"], json!([]));
    k.dispose().await;
}
