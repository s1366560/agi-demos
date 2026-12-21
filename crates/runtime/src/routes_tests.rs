use super::*;
use crate::ws_routes::{ScopedWsHandler, ScopedWsPort};
use crate::HostKernel;

fn get_spec(path: &str) -> PluginRouteSpec {
    PluginRouteSpec {
        response_mode: Default::default(),
        method: "GET".into(),
        path: path.into(),
        auth: RouteAuthMode::Required,
        permission: None,
        description: String::new(),
        request_schema: None,
        response_schema: None,
    }
}

fn ws_spec(path: &str) -> PluginRouteSpec {
    PluginRouteSpec {
        response_mode: crate::RouteResponseMode::DuplexWs,
        method: "WS".into(),
        path: path.into(),
        auth: RouteAuthMode::Required,
        permission: None,
        description: String::new(),
        request_schema: None,
        response_schema: None,
    }
}

fn tag_handler(tag: &'static str) -> PluginRouteHandler {
    Arc::new(move |_| Box::pin(async move { PluginHttpResponse::ok_json(&json!({"tag": tag})) }))
}

fn ws_noop_handler() -> ScopedWsHandler {
    Arc::new(|_session| Box::pin(async {}))
}

#[test]
fn static_beats_param_and_disposes_cleanly() {
    let reg = HostRouteRegistry::new();
    let fx = EffectStack::new();
    let noop: PluginRouteHandler =
        Arc::new(|_| Box::pin(async { PluginHttpResponse::ok_json(&json!({"ok": true})) }));

    reg.register("demo", &get_spec("/sessions/{id}"), Arc::clone(&noop), &fx)
        .unwrap();

    reg.register("demo", &get_spec("/sessions/search"), noop, &fx)
        .unwrap();

    let static_hit = reg.match_route("demo", "GET", "/sessions/search").unwrap();
    assert_eq!(static_hit.info.relative_path, "/sessions/search");

    let param_hit = reg.match_route("demo", "GET", "/sessions/abc-123").unwrap();
    assert_eq!(
        param_hit.path_params.get("id").map(String::as_str),
        Some("abc-123")
    );

    futures::executor::block_on(fx.dispose());
    assert!(reg.match_route("demo", "GET", "/sessions/search").is_none());
}

#[derive(Debug, Default, PartialEq, Deserialize)]
struct SampleOptionalBody {
    #[serde(default)]
    name: Option<String>,
}

#[test]
fn json_body_or_default_handles_empty_valid_and_invalid_json() {
    let mk = |body: &[u8]| PluginHttpRequest {
        method: "POST".into(),
        plugin_id: "demo".into(),
        relative_path: "/run".into(),
        full_path: "/api/v1/p/demo/run".into(),
        path_params: BTreeMap::new(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body.to_vec(),
        principal: PrincipalContext::system(),
        trace_id: "t-1".into(),
    };
    assert_eq!(
        mk(b"")
            .json_body_or_default::<SampleOptionalBody>()
            .unwrap(),
        SampleOptionalBody { name: None }
    );
    assert_eq!(
        mk(br#"{"name":"ok"}"#)
            .json_body_or_default::<SampleOptionalBody>()
            .unwrap(),
        SampleOptionalBody {
            name: Some("ok".into())
        }
    );
    assert!(mk(b"{not-json")
        .json_body_or_default::<SampleOptionalBody>()
        .is_err());
}

#[test]
fn plugin_http_body_stream_and_format_sse_frame() {
    let frame = format_sse_frame(Some("msg\r\ninjected"), Some("42\n99"), "line1\nline2");
    let text = String::from_utf8(frame).unwrap();
    assert_eq!(
        text,
        "id: 4299\nevent: msginjected\ndata: line1\ndata: line2\n\n"
    );

    let chunks: PluginBodyStream = Box::pin(futures::stream::iter(vec![
        Ok(b"hello ".to_vec()),
        Ok(b"stream".to_vec()),
    ]));
    let resp = PluginHttpResponse::sse(chunks);
    assert_eq!(resp.status, 200);
    assert!(resp.body.is_stream());
    assert_eq!(resp.body_bytes(), b"");
    assert_eq!(
        resp.headers.get("content-type").map(String::as_str),
        Some("text/event-stream; charset=utf-8")
    );
    assert_eq!(
        resp.headers.get("x-accel-buffering").map(String::as_str),
        Some("no")
    );
    let collected = futures::executor::block_on(resp.into_body_bytes()).unwrap();
    assert_eq!(collected, b"hello stream");
}

#[test]
fn format_sse_frame_normalizes_bare_cr_to_prevent_frame_injection() {
    let injected = format_sse_frame(None, None, "ok\r\revent: evil\rdata: pwned");
    let injected_text = String::from_utf8(injected).unwrap();
    assert!(
        !injected_text.contains('\r'),
        "SSE frame must never contain raw CR bytes: {injected_text:?}"
    );
    assert_eq!(
        injected_text,
        "data: ok\ndata: \ndata: event: evil\ndata: data: pwned\n\n"
    );
    assert!(
        !injected_text.contains("\nevent: evil"),
        "bare CR must not inject a top-level event field"
    );

    let mixed = format_sse_frame(None, None, "a\rb\r\nc");
    let mixed_text = String::from_utf8(mixed).unwrap();
    assert!(!mixed_text.contains('\r'));
    assert_eq!(mixed_text, "data: a\ndata: b\ndata: c\n\n");
}

#[test]
fn concurrent_non_transactional_http_route_survives_lifecycle_batch_commit_and_rollback() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("tx-http-test");
        let fx_a1 = EffectStack::new();
        kernel
            .routes()
            .register("plugin.a", &get_spec("/a-v1"), tag_handler("a1"), &fx_a1)
            .unwrap();

        let batch = kernel.defer_lifecycle(["plugin.a"].into_iter()).unwrap();
        let fx_a2 = EffectStack::new();
        batch
            .view()
            .run(async {
                batch.retire_registrations(&fx_a1).unwrap();
                kernel
                    .routes()
                    .register("plugin.a", &get_spec("/a-v2"), tag_handler("a2"), &fx_a2)
                    .unwrap();
            })
            .await;

        // Concurrent non-transactional registration for an unrelated plugin.
        let fx_b = EffectStack::new();
        kernel
            .routes()
            .register("plugin.b", &get_spec("/ping"), tag_handler("b"), &fx_b)
            .unwrap();

        batch.commit().await;
        assert!(kernel
            .routes()
            .match_route("plugin.a", "GET", "/a-v2")
            .is_some());
        assert!(kernel
            .routes()
            .match_route("plugin.a", "GET", "/a-v1")
            .is_none());
        assert!(
            kernel
                .routes()
                .match_route("plugin.b", "GET", "/ping")
                .is_some(),
            "non-transactional route for plugin.b must survive LifecycleBatch::commit"
        );

        // Repeat with rollback: unrelated registration must survive rollback too.
        let batch2 = kernel.defer_lifecycle(["plugin.a"].into_iter()).unwrap();
        let fx_a3 = EffectStack::new();
        batch2
            .view()
            .run(async {
                batch2.retire_registrations(&fx_a2).unwrap();
                kernel
                    .routes()
                    .register("plugin.a", &get_spec("/a-v3"), tag_handler("a3"), &fx_a3)
                    .unwrap();
            })
            .await;

        let fx_c = EffectStack::new();
        kernel
            .routes()
            .register("plugin.c", &get_spec("/pong"), tag_handler("c"), &fx_c)
            .unwrap();

        batch2.rollback().await;
        assert!(kernel
            .routes()
            .match_route("plugin.a", "GET", "/a-v2")
            .is_some());
        assert!(kernel
            .routes()
            .match_route("plugin.a", "GET", "/a-v3")
            .is_none());
        assert!(
            kernel
                .routes()
                .match_route("plugin.c", "GET", "/pong")
                .is_some(),
            "non-transactional route for plugin.c must survive LifecycleBatch::rollback"
        );

        fx_b.dispose().await;
        fx_c.dispose().await;
        fx_a2.dispose().await;
    });
}

#[test]
fn stale_http_route_disposer_cannot_delete_newer_registration_id() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("stale-http-disposer");
        let fx1 = EffectStack::new();
        kernel
            .routes()
            .register("demo", &get_spec("/ping"), tag_handler("v1"), &fx1)
            .unwrap();

        let batch = kernel.defer_lifecycle(["demo"].into_iter()).unwrap();
        let fx2 = EffectStack::new();
        batch
            .view()
            .run(async {
                batch.retire_registrations(&fx1).unwrap();
                kernel
                    .routes()
                    .register("demo", &get_spec("/ping"), tag_handler("v2"), &fx2)
                    .unwrap();
            })
            .await;

        // Simulate stale disposal of fx1 running outside the draft after fx2 registered.
        fx1.dispose().await;

        batch.commit().await;
        let matched = kernel
            .routes()
            .match_route("demo", "GET", "/ping")
            .expect("newer registration_id must survive stale disposer");
        let resp = (matched.handler)(PluginHttpRequest {
            method: "GET".into(),
            plugin_id: "demo".into(),
            relative_path: "/ping".into(),
            full_path: "/api/v1/p/demo/ping".into(),
            path_params: BTreeMap::new(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: Vec::new(),
            principal: PrincipalContext::system(),
            trace_id: "t-stale".into(),
        })
        .await;
        let body: Value = serde_json::from_slice(&resp.into_body_bytes().await.unwrap()).unwrap();
        assert_eq!(body["tag"], "v2");

        fx2.dispose().await;
        assert!(kernel
            .routes()
            .match_route("demo", "GET", "/ping")
            .is_none());
    });
}

#[test]
fn concurrent_non_transactional_ws_route_survives_batch_and_uses_unique_registration_id() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("tx-ws-test");
        let fx_a1 = EffectStack::new();
        kernel
            .ws_routes()
            .register_ws("demo.ws", &ws_spec("/stream"), ws_noop_handler(), &fx_a1)
            .unwrap();

        let batch = kernel.defer_lifecycle(["demo.ws"].into_iter()).unwrap();
        let fx_a2 = EffectStack::new();
        batch
            .view()
            .run(async {
                batch.retire_registrations(&fx_a1).unwrap();
                kernel
                    .ws_routes()
                    .register_ws("demo.ws", &ws_spec("/stream"), ws_noop_handler(), &fx_a2)
                    .unwrap();
            })
            .await;

        // Concurrent non-transactional WS route registration outside the draft.
        let fx_other = EffectStack::new();
        kernel
            .ws_routes()
            .register_ws(
                "other.ws",
                &ws_spec("/events"),
                ws_noop_handler(),
                &fx_other,
            )
            .unwrap();

        // Stale disposer from fx_a1 must NOT delete fx_a2's route in draft.
        fx_a1.dispose().await;

        batch.commit().await;
        assert!(
            kernel.ws_routes().match_ws("demo.ws", "/stream").is_some(),
            "newer WS registration_id must survive stale disposer"
        );
        assert!(
            kernel.ws_routes().match_ws("other.ws", "/events").is_some(),
            "non-transactional WS route must survive LifecycleBatch::commit"
        );

        // Also verify survival across rollback.
        let batch2 = kernel.defer_lifecycle(["demo.ws"].into_iter()).unwrap();
        let fx_a3 = EffectStack::new();
        batch2
            .view()
            .run(async {
                batch2.retire_registrations(&fx_a2).unwrap();
                kernel
                    .ws_routes()
                    .register_ws("demo.ws", &ws_spec("/v3"), ws_noop_handler(), &fx_a3)
                    .unwrap();
            })
            .await;
        let fx_third = EffectStack::new();
        kernel
            .ws_routes()
            .register_ws("third.ws", &ws_spec("/live"), ws_noop_handler(), &fx_third)
            .unwrap();

        batch2.rollback().await;
        assert!(kernel.ws_routes().match_ws("demo.ws", "/stream").is_some());
        assert!(kernel.ws_routes().match_ws("demo.ws", "/v3").is_none());
        assert!(
            kernel.ws_routes().match_ws("third.ws", "/live").is_some(),
            "non-transactional WS route must survive LifecycleBatch::rollback"
        );

        fx_other.dispose().await;
        fx_third.dispose().await;
        fx_a2.dispose().await;
    });
}
