use super::*;
use agistack_runtime::{EffectStack, EventEnvelope, PrincipalContext};
use futures::StreamExt;
use std::time::Duration;

const STREAM: &str = "/api/v1/p/demo.hello/events/stream";

async fn setup() -> ApiState {
    let kernel = HostKernel::new("cloud");
    let manager = PluginManager::new(
        "cloud",
        &std::env::temp_dir().join(format!("agistack-client-sse-{}", uuid::Uuid::new_v4())),
        kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    manager.register_native_plugin(Arc::new(SampleFactory));
    manager.bootstrap_all(&["demo.hello".into()]).await;
    ApiState::new(
        "cloud",
        kernel,
        manager,
        Arc::new(TenantUserStore::open_in_memory().unwrap()),
    )
    .with_require_auth(true)
}

fn member() -> PrincipalContext {
    PrincipalContext {
        user_id: "u".into(),
        role: "member".into(),
        auth_method: "test".into(),
        ..PrincipalContext::anonymous("acme")
    }
}

async fn open(state: &ApiState, caller: PrincipalContext, path: &str) -> axum::response::Response {
    let (ticket, _) = state.ws_tickets.issue(caller).unwrap();
    let sep = if path.contains('?') { '&' } else { '?' };
    build_router(state.clone(), None)
        .oneshot(
            Request::builder()
                .uri(format!("{path}{sep}ticket={ticket}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn plugin_subscriptions_check_owner_tenant_session_and_pending_frames() {
    let state = setup().await;
    let p = member();
    let viewer = PrincipalContext {
        role: "viewer".into(),
        ..p.clone()
    };
    assert_eq!(
        open(&state, viewer.clone(), "/api/v1/events/stream")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        open(&state, viewer, STREAM).await.status(),
        StatusCode::FORBIDDEN
    );
    for path in [
        "/api/v1/p/demo.hello/events/stream?topics=demo.private",
        "/api/v1/p/demo.hello/events/stream?topics=wire.*",
    ] {
        assert_eq!(
            open(&state, p.clone(), path).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    let effects = EffectStack::new();
    state.kernel.permissions().register_declared_permissions(
        "agistack.agent-runtime",
        &[DeclaredPermission {
            id: "agistack.agent-runtime:read".into(),
            default_roles: vec!["member".into()],
            description: String::new(),
        }],
        &effects,
    );
    let bus = state.kernel.events();
    bus.handle(
        "agistack.agent-runtime",
        "agent.command.authorize",
        Arc::new(|env| {
            Box::pin(async move {
                assert_eq!(env.payload["create_if_missing"], false);
                assert_eq!(env.user_id, "u");
                Ok(json!({"tenant_id":"acme","session_id":"owned"}))
            })
        }),
        &effects,
    )
    .unwrap();
    let response = open(&state, p.clone(), STREAM).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    assert!(stream.next().await.unwrap().unwrap().starts_with(b":"));
    for (source, tenant, topic, payload) in [
        ("other", "acme", "demo.public", json!({})),
        ("demo.hello", "*", "demo.public", json!({})),
        ("demo.hello", "foreign", "demo.public", json!({})),
        ("demo.hello", "acme", "demo.private", json!({})),
        ("demo.hello", "acme", "demo.undeclared", json!({})),
        (
            "demo.hello",
            "acme",
            "demo.public",
            json!({"data":{"session_id":"private"}}),
        ),
        (
            "demo.hello",
            "acme",
            "demo.public",
            json!({"session_id":"owned","password":"never-visible"}),
        ),
    ] {
        let caller = PrincipalContext {
            tenant_id: tenant.into(),
            ..p.clone()
        };
        bus.publish(EventEnvelope::new(topic, source, &caller, payload))
            .await;
    }
    let bytes = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(
        frame.contains("owned") && !frame.contains("never-visible"),
        "{frame}"
    );
    bus.publish(EventEnvelope::new(
        "demo.public",
        "demo.hello",
        &p,
        json!({"late":true}),
    ))
    .await;
    state
        .kernel
        .permissions()
        .revoke_plugin_grants("demo.hello");
    assert!(tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        open(&state, p, STREAM).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn sse_route_rejects_buffered_success() {
    let state = setup().await.with_ipc_secret("demo");
    let res = build_router(state, None)
        .oneshot(
            Request::builder()
                .uri("/api/v1/p/demo.hello/stream?invalid=true")
                .header("authorization", "Bearer demo")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn ui_stream_only_invalidates_on_authorized_lifecycle_changes() {
    let state = setup().await;
    let viewer = PrincipalContext {
        role: "viewer".into(),
        ..member()
    };
    let path = "/api/v1/ui/stream?topics=host.ui.changed";
    let denied = open(&state, viewer.clone(), "/api/v1/ui/stream?topics=*").await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let response = open(&state, viewer.clone(), path).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    assert!(stream.next().await.unwrap().unwrap().starts_with(b":"));
    let bus = state.kernel.events();
    for (source, tenant, topic) in [
        ("other", "acme", "host.plugin.activated"),
        ("host", "foreign", "host.plugin.activated"),
        ("other", "acme", "host.ui.changed"),
        ("host", "foreign", "host.ui.changed"),
        ("host", "acme", "host.other"),
    ] {
        let caller = PrincipalContext {
            tenant_id: tenant.into(),
            ..viewer.clone()
        };
        bus.publish(EventEnvelope::new(topic, source, &caller, json!({})))
            .await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), stream.next())
            .await
            .is_err()
    );
    state.kernel.notify_ui_changed().await;
    let signal = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let signal = String::from_utf8(signal.to_vec()).unwrap();
    assert!(signal.contains("host.ui.changed") && !signal.contains("plugin_id"));
    for _ in 0..512 {
        bus.publish(EventEnvelope::new(
            "host.plugin.deactivated",
            "host",
            &viewer,
            json!({"plugin_id": "not-forwarded", "private_data": "not-forwarded"}),
        ))
        .await;
    }
    let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = String::from_utf8(frame.to_vec()).unwrap();
    assert!(frame.contains("host.ui.changed") && !frame.contains("not-forwarded"));
    // One dirty bit is sufficient while a client is busy. The client always reloads the complete snapshot.
    assert!(
        tokio::time::timeout(Duration::from_millis(50), stream.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn stale_ui_routes_cannot_call_a_replacement() {
    let state = setup().await.with_ipc_secret("test-ipc");
    let id = "demo.hello";
    let current = crate::plugin_events::generation(&state, id).unwrap();
    let app = build_router(state.clone(), None);
    for (generation, status) in [
        (current.as_str(), StatusCode::OK),
        ("previous", StatusCode::CONFLICT),
    ] {
        for query in [true, false] {
            let mut req = Request::builder().header("authorization", "Bearer test-ipc");
            let mut path = format!("/api/v1/p/{id}/greet");
            if query {
                path.push_str(&format!("?__agistack_generation={generation}"));
            } else {
                req = req.header("x-agistack-plugin-generation", generation);
            }
            let response = app
                .clone()
                .oneshot(req.uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status);
        }
    }
}
