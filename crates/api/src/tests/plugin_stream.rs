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
