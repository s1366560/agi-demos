//! Exercise the actual event boundary without importing Agent internals in Bot code.
use super::*;
use crate::{mock_model::LocalEchoModel, plugins::bot_bridges};
use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_harness::event_contracts::{TOPIC_AGENT_CMD_SNAPSHOT, TOPIC_AGENT_SESSION_EVENTS};
use agistack_harness::HarnessConfig;
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest};
use agistack_runtime::{PrincipalContext, RuntimeResult};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::VecDeque;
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
        Arc::new(test_agent(harness.clone(), "read_only".into())),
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

#[tokio::test]
async fn bot_bridges_live_steer_reads_only_matching_durable_splice_after_restart() {
    use agistack_core::agent::{
        loop_driver::ModelStepOutput,
        session::{DerivedModelMessage, EpochHeader, SessionEventPayload},
    };
    use agistack_core::ports::CoreResult;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    use uuid::Uuid;

    #[derive(Default)]
    struct Gate {
        started: Notify,
        resume: Notify,
        steps: AtomicUsize,
    }
    #[async_trait]
    impl SurfaceModelPort for Gate {
        async fn generate_step(
            &self,
            h: &EpochHeader,
            m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if self.steps.fetch_add(1, Ordering::SeqCst) == 0 {
                self.started.notify_one();
                self.resume.notified().await;
            }
            LocalEchoModel.generate_step(h, m).await
        }
    }

    let model = Arc::new(Gate::default());
    let db = SqliteStore::open_in_memory().unwrap();
    let h = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(db.sessions()),
        model.clone(),
    )
    .into_arc();
    let k = HostKernel::new("steer-test");
    let bridge = &bot_bridges::factories()[0];
    k.mount_plugin(
        Arc::new(test_agent(h.clone(), "read_only".into())),
        None,
        None,
    )
    .await
    .unwrap();
    k.mount_plugin(bridge.build(), None, None).await.unwrap();
    let p = PrincipalContext::local_desktop();
    let run = Uuid::new_v4().to_string();
    let id = Uuid::new_v4().to_string();
    let request = |action: &str, text: &str, run: &str| {
        let mut data = json!({"task_id":"task","target":"agent:default","action":action});
        if action == "start" {
            data["run_id"] = json!(run);
            data["message"] = json!("original");
        } else {
            data["steer"] = json!({"steer_id":id,"run_id":run,"task_id":"task","revision":1,
                "target":"agent:default","digest":format!("{:x}",Sha256::digest(text.as_bytes()))});
            if action == "steer_submit" {
                data["message"] = json!(text);
            }
        }
        EventEnvelope::new("bot.agent.v1", "agistack.bot", &p, data)
    };
    let send = |e| async { k.events().request(e).await.unwrap() };
    send(request("start", "", &run)).await;
    tokio::time::timeout(Duration::from_secs(4), model.started.notified())
        .await
        .unwrap();
    let stale = Uuid::new_v4().to_string();
    let wrong = send(request("steer_submit", "second", &stale)).await;
    assert_eq!(wrong["steer_status"], "rejected", "{wrong}");
    for verb in ["steer_submit", "steer_submit", "poll"] {
        let result = send(request(verb, "second", &run)).await;
        assert_eq!(result["steer_status"], "queued", "{result}");
        assert!(result["steer_event_seq"].is_null());
    }
    let conflict = send(request("steer_submit", "different", &run)).await;
    assert_eq!(conflict["steer_status"], "rejected");
    model.resume.notify_one();
    let done = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let reply = send(request("poll", "second", &run)).await;
            if reply["status"] != "running" {
                break reply;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["steer_status"], "accepted", "{done}");
    assert!(done["steer_event_seq"].as_u64().unwrap() > 0);
    assert!(done["text"].as_str().unwrap().contains("second"));
    let sid = h.active_session_ids().await.pop().unwrap();
    let log = h.load_session(&sid).await.unwrap();
    let splices = log.iter_events().filter(|event| {
        matches!(&event.payload, SessionEventPayload::InboxSpliced { inserted, .. }
            if inserted.iter().any(|input| input.message_id.contains(&id)))
    });
    assert_eq!(splices.count(), 1);
    k.unload_plugin("agistack.bot-agent-bridge", false)
        .await
        .unwrap();
    k.unload_plugin(AGENT_RUNTIME_PLUGIN_ID, false)
        .await
        .unwrap();
    let restored = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(db.sessions()),
        model.clone(),
    )
    .into_arc();
    k.mount_plugin(
        Arc::new(test_agent(restored.clone(), "read_only".into())),
        None,
        None,
    )
    .await
    .unwrap();
    k.mount_plugin(bridge.build(), None, None).await.unwrap();
    for verb in ["poll", "steer_submit"] {
        let recovered = send(request(verb, "second", &run)).await;
        assert_eq!(recovered["steer_status"], "accepted", "{recovered}");
        assert_eq!(recovered["steer_event_seq"], done["steer_event_seq"]);
    }
    let late = send(request("poll", "second", &stale)).await;
    assert_ne!(late["steer_status"], "accepted");
    let conflict = send(request("steer_submit", "different", &run)).await;
    assert_eq!(conflict["steer_status"], "rejected");
    let mut other = request("poll", "second", &run);
    other.user_id = "other-user".into();
    assert_eq!(send(other).await["steer_status"], "unknown");
    assert_eq!(model.steps.load(Ordering::SeqCst), 2);
    k.dispose().await;
}
