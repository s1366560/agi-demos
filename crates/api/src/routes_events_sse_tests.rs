use std::sync::Arc;

use agistack_plugins::PluginManager;
use agistack_runtime::HostKernel;
use agistack_vault_auth::TenantUserStore;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use super::{parse_query_topic_patterns, parse_topic_patterns};
use crate::routes::build_router;
use crate::state::ApiState;
use crate::tests::NoopWasmJsExecutor;

#[test]
fn parse_topic_patterns_rejects_crlf_whitespace_empty_segments_and_duplicate_dos() {
    // Valid defaults & deduplication
    assert_eq!(parse_topic_patterns(None).unwrap(), vec!["*"]);
    assert_eq!(parse_topic_patterns(Some("")).unwrap(), vec!["*"]);
    assert_eq!(
        parse_topic_patterns(Some("probe.*,probe.a,probe.*")).unwrap(),
        vec!["probe.*", "probe.a"]
    );

    // Exactly 64 raw segments (even with duplicates) is allowed; 65 or 100 is rejected BEFORE dedup.
    let dup_64 = vec!["probe.dup"; 64].join(",");
    assert_eq!(
        parse_topic_patterns(Some(&dup_64)).unwrap(),
        vec!["probe.dup"]
    );
    let dup_65 = vec!["probe.dup"; 65].join(",");
    assert!(parse_topic_patterns(Some(&dup_65)).is_err());
    let dup_100 = vec!["probe.dup"; 100].join(",");
    assert!(parse_topic_patterns(Some(&dup_100)).is_err());

    // Pattern length boundary: 128 allowed, 129 rejected.
    let len_128 = "a".repeat(128);
    assert_eq!(parse_topic_patterns(Some(&len_128)).unwrap(), vec![len_128]);
    let len_129 = "a".repeat(129);
    assert!(parse_topic_patterns(Some(&len_129)).is_err());

    // CRLF, tab, space, NUL in leading, trailing, pure, or mid-segment positions MUST fail.
    for bad in [
        "probe.a\r\n",
        "\r\nprobe.a",
        "\r\n",
        "probe.a,\r\n,probe.b",
        "probe.a\t",
        "\tprobe.a",
        "probe.a ",
        " probe.a",
        "probe.a\0",
        "probe.a\rprobe.b",
    ] {
        assert!(
            parse_topic_patterns(Some(bad)).is_err(),
            "expected control/whitespace rejection for {bad:?}"
        );
    }

    // Empty segments in non-empty comma lists MUST fail (never widen to "*").
    for bad in [",,,,,", ",", "a,,b", ",a", "a,"] {
        assert!(
            parse_topic_patterns(Some(bad)).is_err(),
            "expected empty-segment rejection for {bad:?}"
        );
    }

    // Both `topics` and `topic` params MUST be validated even when one is empty.
    assert!(parse_query_topic_patterns(Some(""), Some("bad\r\n")).is_err());
    assert!(parse_query_topic_patterns(Some("good.a"), Some("bad\r\n")).is_err());
    assert!(parse_query_topic_patterns(Some("good.a"), Some(",,,,,")).is_err());
    assert!(parse_query_topic_patterns(Some("bad\t"), Some("good.a")).is_err());
    assert_eq!(
        parse_query_topic_patterns(Some(""), Some("alpha.*")).unwrap(),
        vec!["alpha.*"]
    );
}

#[tokio::test]
async fn sse_http_route_returns_400_for_crlf_empty_commas_and_duplicate_segment_dos() {
    let dir = std::env::temp_dir().join(format!("agistack-sse-val-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let state = ApiState::new("desktop", kernel, pm, identity).with_require_auth(false);
    let app = build_router(state, None);

    let dup_100 = vec!["probe.dup"; 100].join(",");
    let bad_uris = [
        "/api/v1/events/stream?topics=probe.a%0d%0a".to_string(),
        "/api/v1/events/stream?topics=%0d%0aprobe.a".to_string(),
        "/api/v1/events/stream?topics=%0d%0a".to_string(),
        "/api/v1/events/stream?topics=probe.a,%0d%0a,probe.b".to_string(),
        "/api/v1/events/stream?topics=probe.a%09".to_string(),
        "/api/v1/events/stream?topics=,,,,,".to_string(),
        "/api/v1/events/stream?topics=a,,b".to_string(),
        format!("/api/v1/events/stream?topics={dup_100}"),
        "/api/v1/events/stream?topics=&topic=bad%0d%0a".to_string(),
    ];

    for uri in bad_uris {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 Bad Request for {uri}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

pub(super) fn make_cloud_sse_state() -> (ApiState, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("agistack-sse-sec-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let state = ApiState::new("cloud", kernel, pm, identity)
        .with_require_auth(true)
        .with_jwt_secret(b"sse-sec-test-secret".to_vec());
    (state, dir)
}

pub(super) fn mint_jwt_for_role(
    state: &ApiState,
    tenant_id: &str,
    user_id: &str,
    email: &str,
    role: agistack_vault_auth::TenantRole,
) -> String {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let claims = agistack_vault_auth::AuthClaims {
        user_id: user_id.to_string(),
        tenant_id: tenant_id.to_string(),
        email: email.to_string(),
        role,
        session_id: format!("sse-test-{}", uuid::Uuid::new_v4()),
        issued_at_secs: now_secs,
        expires_at_secs: now_secs + 3_600,
    };
    agistack_vault_auth::sign_session_token(&claims, &state.jwt_secret).unwrap()
}

pub(super) async fn next_sse_text<S>(stream: &mut S) -> Option<String>
where
    S: futures::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin,
{
    use futures::StreamExt;
    let chunk = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("timed out waiting for SSE chunk")?;
    Some(String::from_utf8(chunk.unwrap().to_vec()).unwrap())
}

#[tokio::test]
async fn sse_blocks_member_and_owner_wire_subscription_and_strips_metadata_only_payloads() {
    use agistack_runtime::{EffectStack, EventEnvelope, PrincipalContext};
    use agistack_vault_auth::TenantRole;
    use serde_json::{json, Value};

    let (state, dir) = make_cloud_sse_state();
    let acme = state.identity.ensure_tenant("acme", "Acme Corp").unwrap();
    let (owner_user, _) = state
        .identity
        .create_user(
            "owner@acme.test",
            "Owner",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Owner,
        )
        .unwrap();
    let (member_user, _) = state
        .identity
        .create_user(
            "member@acme.test",
            "Member",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Member,
        )
        .unwrap();
    let (viewer_user, _) = state
        .identity
        .create_user(
            "viewer@acme.test",
            "Viewer",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Viewer,
        )
        .unwrap();

    let owner_jwt = mint_jwt_for_role(
        &state,
        &acme.id,
        &owner_user.id,
        &owner_user.email,
        TenantRole::Owner,
    );
    let member_jwt = mint_jwt_for_role(
        &state,
        &acme.id,
        &member_user.id,
        &member_user.email,
        TenantRole::Member,
    );
    let viewer_jwt = mint_jwt_for_role(
        &state,
        &acme.id,
        &viewer_user.id,
        &viewer_user.email,
        TenantRole::Viewer,
    );
    let app = build_router(state.clone(), None);

    // Cloud member and viewer are denied /api/v1/events/stream (403).
    for (label, tok, uri) in [
        ("member *", &member_jwt, "/api/v1/events/stream?topics=*"),
        (
            "member wire.*",
            &member_jwt,
            "/api/v1/events/stream?topics=wire.*",
        ),
        ("viewer *", &viewer_jwt, "/api/v1/events/stream?topics=*"),
        (
            "owner wire.*",
            &owner_jwt,
            "/api/v1/events/stream?topics=wire.*",
        ),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for {label}"
        );
    }

    // Tenant owner can subscribe to topics=* (200), but wire.*, non-host "*", and metadata_only payloads are protected.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/events/stream?topics=*")
                .header("authorization", format!("Bearer {owner_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body().into_data_stream();
    let connected = next_sse_text(&mut body).await.unwrap();
    assert!(connected.contains("connected"), "got: {connected:?}");

    let fx = EffectStack::new();
    state
        .kernel
        .events()
        .register_metadata_only("demo.priv", &["secret.*".into()], &fx);

    let mut acme_sys = PrincipalContext::system();
    acme_sys.tenant_id = acme.id.clone();
    let mut wild_sys = PrincipalContext::system();
    wild_sys.tenant_id = "*".into();

    // 1. wire.* event in same tenant must NOT be delivered to owner.
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "wire.session_event",
            "agistack.agent-runtime",
            &acme_sys,
            json!({"session_id": "s-1", "text": "private wire frame"}),
        ))
        .await;
    // 2. Non-host wildcard tenant event must NOT be delivered to owner.
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "global.leak",
            "demo.other",
            &wild_sys,
            json!({"leak": "cross-tenant"}),
        ))
        .await;
    // 3. metadata_only event MUST have its payload stripped to JSON object.
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "secret.item",
            "demo.priv",
            &acme_sys,
            json!({"prompt": "private-text"}),
        ))
        .await;
    // 4. Host lifecycle wildcard event MUST be delivered.
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "host.plugin.activated",
            "host",
            &wild_sys,
            json!({"plugin_id": "demo.priv"}),
        ))
        .await;
    // 5. Normal tenant event MUST be delivered intact.
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "acme.notice",
            "demo.pub",
            &acme_sys,
            json!({"ok": true}),
        ))
        .await;

    let parse_frame = |raw: &str| -> Value {
        let line = raw
            .lines()
            .find_map(|l| l.strip_prefix("data: "))
            .expect("SSE data line");
        serde_json::from_str(line).unwrap()
    };

    let f1 = parse_frame(&next_sse_text(&mut body).await.unwrap());
    assert_eq!(f1["topic"], "secret.item");
    assert_eq!(
        f1["payload"],
        json!({ "redacted": true, "reason": "metadata_only" })
    );
    assert!(!f1.to_string().contains("private-text"));

    let f2 = parse_frame(&next_sse_text(&mut body).await.unwrap());
    assert_eq!(f2["topic"], "host.plugin.activated");

    let f3 = parse_frame(&next_sse_text(&mut body).await.unwrap());
    assert_eq!(f3["topic"], "acme.notice");
    assert_eq!(f3["payload"], json!({"ok": true}));

    drop(body);
    assert!(state
        .kernel
        .events()
        .active_subscribers_summary()
        .is_empty());
    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sse_enforces_per_session_authorization_and_closes_on_membership_revocation() {
    use agistack_runtime::{EffectStack, EventEnvelope, PrincipalContext, RuntimeError};
    use agistack_vault_auth::TenantRole;
    use serde_json::{json, Value};

    let (state, dir) = make_cloud_sse_state();
    let acme = state.identity.ensure_tenant("acme", "Acme Corp").unwrap();
    let (owner_user, _) = state
        .identity
        .create_user(
            "owner2@acme.test",
            "Owner2",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Owner,
        )
        .unwrap();
    let (member_user, _) = state
        .identity
        .create_user(
            "member2@acme.test",
            "Member2",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Member,
        )
        .unwrap();

    let fx = EffectStack::new();
    let acme_id_for_auth = acme.id.clone();
    state
        .kernel
        .events()
        .handle(
            "agistack.agent-runtime",
            "agent.command.authorize",
            Arc::new(move |env| {
                let expected_tenant = acme_id_for_auth.clone();
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    if sid == "sess-allowed" && env.tenant_id == expected_tenant {
                        Ok(json!({ "session_id": sid, "tenant_id": expected_tenant }))
                    } else {
                        Err(RuntimeError::PermissionDenied {
                            plugin: "agistack.agent-runtime".into(),
                            capability: "session:read".into(),
                            reason: "session denied".into(),
                        })
                    }
                })
            }),
            &fx,
        )
        .unwrap();
    // Register agistack.agent-runtime:read permission so owner/member hold it.
    state.kernel.permissions().register_declared_permissions(
        "agistack.agent-runtime",
        &[agistack_runtime::DeclaredPermission {
            id: "agistack.agent-runtime:read".into(),
            description: "Read sessions".into(),
            default_roles: vec!["owner".into(), "admin".into(), "member".into()],
        }],
        &fx,
    );

    let owner_jwt = mint_jwt_for_role(
        &state,
        &acme.id,
        &owner_user.id,
        &owner_user.email,
        TenantRole::Owner,
    );
    let member_jwt = mint_jwt_for_role(
        &state,
        &acme.id,
        &member_user.id,
        &member_user.email,
        TenantRole::Member,
    );
    let app = build_router(state.clone(), None);

    // 1. Per-session authorization on /api/v1/events/stream + live revocation on demotion.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/events/stream?topics=custom.*")
                .header("authorization", format!("Bearer {owner_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body().into_data_stream();
    let connected = next_sse_text(&mut body).await.unwrap();
    assert!(connected.contains("connected"));

    let mut acme_sys = PrincipalContext::system();
    acme_sys.tenant_id = acme.id.clone();

    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "custom.ev",
            "demo.pub",
            &acme_sys,
            json!({ "session_id": "sess-private", "secret": "leak" }),
        ))
        .await;
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "custom.ev",
            "demo.pub",
            &acme_sys,
            json!({ "session_id": "sess-allowed", "marker": "ok-1" }),
        ))
        .await;

    let raw = next_sse_text(&mut body).await.unwrap();
    let line = raw.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
    let frame: Value = serde_json::from_str(line).unwrap();
    assert_eq!(frame["payload"]["marker"], "ok-1");
    assert!(!raw.contains("sess-private"));

    // Demote owner to Viewer -> stream MUST terminate cleanly without delivering post-demotion events.
    state
        .identity
        .assign_membership(&acme.id, &owner_user.id, TenantRole::Viewer)
        .unwrap();
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "custom.ev",
            "demo.pub",
            &acme_sys,
            json!({ "marker": "after-demotion" }),
        ))
        .await;
    assert!(
        next_sse_text(&mut body).await.is_none(),
        "SSE stream must terminate immediately after membership demotion"
    );
    drop(body);
    assert!(state
        .kernel
        .events()
        .active_subscribers_summary()
        .is_empty());

    // 2. /api/v1/ui/stream also terminates cleanly after member role change.
    let ui_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/ui/stream?topics=host.ui.changed")
                .header("authorization", format!("Bearer {member_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let mut ui_body = ui_resp.into_body().into_data_stream();
    assert!(next_sse_text(&mut ui_body)
        .await
        .unwrap()
        .contains("connected"));

    state
        .identity
        .assign_membership(&acme.id, &member_user.id, TenantRole::Viewer)
        .unwrap();
    let mut wild_sys = PrincipalContext::system();
    wild_sys.tenant_id = "*".into();
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "host.plugin.activated",
            "host",
            &wild_sys,
            json!({ "plugin_id": "demo" }),
        ))
        .await;
    assert!(
        next_sse_text(&mut ui_body).await.is_none(),
        "/api/v1/ui/stream must close cleanly after membership role change"
    );
    drop(ui_body);
    assert!(state
        .kernel
        .events()
        .active_subscribers_summary()
        .is_empty());

    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
