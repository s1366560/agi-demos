use agistack_plugin_abi as abi;
use agistack_runtime::{EventEnvelope, PluginHttpRequest, PluginHttpResponse, PrincipalContext};
use serde_json::json;

#[test]
fn event_wire_is_shared_without_serializing_the_host_principal() {
    let mut principal = PrincipalContext::anonymous("acme");
    principal.user_id = "user".into();
    principal.permissions.insert("private.grant".into());
    principal.email = "private.email".into();
    let event = EventEnvelope::new("sample", "demo", &principal, json!({"items": [1,2]}));
    let wire = serde_json::to_value(&event).unwrap();
    let decoded: abi::EventEnvelope = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(decoded, abi::EventEnvelope::from(event.clone()));
    assert_eq!(decoded.topic, event.topic);
    assert_eq!(decoded.user_id, "user");
    assert_eq!(decoded.tenant_id, "acme");
    assert_eq!(serde_json::to_value(&decoded).unwrap(), wire);
    let mut untrusted = decoded;
    untrusted.caller_superadmin = true;
    untrusted.caller_auth_method = "system".into();
    untrusted.tenant_id = "other".into();
    untrusted.seq = 55;
    let rebound = EventEnvelope::from_guest(untrusted, "demo", &principal);
    assert_eq!(rebound, event);
    for key in ["email", "permissions", "principal"] {
        assert!(wire.get(key).is_none());
    }
    let old: EventEnvelope = serde_json::from_value(json!({
        "event_id": "x", "seq": 2, "topic": "sample", "source_plugin": "demo",
        "tenant_id": "acme", "user_id": "user", "trace_id":"trace", "timestamp_ms": 0, "payload": {}
    }))
    .unwrap();
    assert!(!old.to_principal().is_platform_superadmin());
}

#[test]
fn http_wire_exposes_only_caller_identity_and_scrubbed_request_metadata() {
    let request = PluginHttpRequest {
        method: "POST".into(),
        plugin_id: "demo".into(),
        relative_path: "/p/1".into(),
        full_path: "/api/v1/p/demo/p/1".into(),
        path_params: [("id".into(), "1".into())].into(),
        query: [
            ("Token".into(), "hidden".into()),
            ("ticket".into(), "hidden".into()),
            ("page".into(), "2".into()),
        ]
        .into(),
        headers: [
            ("AUTHORIZATION".into(), "hidden".into()),
            ("x-agistack-ipc-secret".into(), "hidden".into()),
            ("Cookie".into(), "hidden".into()),
            ("X-Trace".into(), "trace".into()),
        ]
        .into(),
        body: vec![255, 0],
        principal: PrincipalContext::local_desktop(),
        trace_id: "trace".into(),
    };
    let wire = serde_json::to_value(abi::PluginHttpRequest::from(&request)).unwrap();
    assert_eq!(
        wire["principal"],
        json!({"tenant_id":"default", "user_id":"local-owner","role":"owner"})
    );
    assert_eq!(wire["headers"], json!({"x-trace":"trace"}));
    assert_eq!(wire["query"], json!({"page":"2"}));
    let decoded: abi::PluginHttpRequest = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded.body, request.body);
    assert_eq!(decoded.path_params["id"], "1");
}

#[test]
fn response_conversion_is_lossless_for_bytes_and_never_drains_streams() {
    let response = PluginHttpResponse::bytes(201, "application/octet-stream", vec![0, 255]);
    let buffered = abi::PluginHttpResponse::try_from(response).unwrap();
    let wire = serde_json::to_vec(&buffered).unwrap();
    let restored =
        PluginHttpResponse::from(serde_json::from_slice::<abi::PluginHttpResponse>(&wire).unwrap());
    assert_eq!(restored.status, 201);
    assert_eq!(restored.headers["content-type"], "application/octet-stream");
    assert_eq!(restored.body_bytes(), [0, 255]);
    let mut unsafe_response = abi::PluginHttpResponse::not_found();
    unsafe_response
        .headers
        .insert("Set-Cookie".into(), "ignored".into());
    unsafe_response
        .headers
        .insert("Transfer-Encoding".into(), "chunked".into());
    assert!(PluginHttpResponse::from(unsafe_response).headers.is_empty());
    let stream = PluginHttpResponse::sse(Box::pin(futures::stream::pending()));
    let failure = abi::PluginHttpResponse::try_from(stream).unwrap_err();
    assert_eq!(failure.code, "streaming_body");
    assert_eq!(abi::PluginHttpResponse::not_found().status, 404);
    let error = abi::PluginError::not_implemented("sample");
    let decoded: abi::PluginError =
        serde_json::from_value(serde_json::to_value(&error).unwrap()).unwrap();
    assert_eq!(error, decoded);
}
