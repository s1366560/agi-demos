use std::sync::Arc;

use agistack_runtime::{
    DeclaredPermission, EffectStack, EventEnvelope, PrincipalContext, RuntimeError, ScopePath,
    TopicCatalogEntry, TopicKind,
};
use agistack_vault_auth::TenantRole;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use super::tests::{make_cloud_sse_state, mint_jwt_for_role, next_sse_text};
use crate::routes::build_router;

fn parse_sse_frame(raw: &str) -> Value {
    let line = raw
        .lines()
        .find_map(|l| l.strip_prefix("data: "))
        .expect("SSE data line");
    serde_json::from_str(line).unwrap()
}

#[tokio::test]
async fn sse_redacts_scoped_subscriber_and_unloaded_metadata_only_events() {
    let (state, dir) = make_cloud_sse_state();
    let acme = state.identity.ensure_tenant("acme", "Acme Corp").unwrap();
    let (owner_user, _) = state
        .identity
        .create_user(
            "owner-meta@acme.test",
            "Owner Meta",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Owner,
        )
        .unwrap();
    let owner_jwt = mint_jwt_for_role(
        &state,
        &acme.id,
        &owner_user.id,
        &owner_user.email,
        TenantRole::Owner,
    );
    let app = build_router(state.clone(), None);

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
    assert!(next_sse_text(&mut body)
        .await
        .unwrap()
        .contains("connected"));

    let mut acme_sys = PrincipalContext::system();
    acme_sys.tenant_id = acme.id.clone();

    // (1a) Workspace- and Session-scoped metadata_only_topics policies.
    let ws_scope = ScopePath::Workspace {
        tenant_id: acme.id.clone(),
        workspace_id: "ws-1".into(),
    };
    let sess_scope = ScopePath::Session {
        tenant_id: acme.id.clone(),
        workspace_id: "ws-1".into(),
        session_id: "sess-1".into(),
        agent_id: None,
    };
    let ws_fx = EffectStack::new();
    let sess_fx = EffectStack::new();
    state.kernel.events().register_metadata_only_in(
        &ws_scope,
        "ws.priv",
        &["ws.secret.*".into()],
        &ws_fx,
    );
    state.kernel.events().register_metadata_only_in(
        &sess_scope,
        "sess.priv",
        &["sess.secret.*".into()],
        &sess_fx,
    );

    // (1b) Subscriber-owned metadata_only_topics without any catalog entry.
    let sub_fx = EffectStack::new();
    state
        .kernel
        .events()
        .register_metadata_only("consumer.priv", &["sensitive.*".into()], &sub_fx);
    state.kernel.events().subscribe(
        "consumer.priv",
        "sensitive.*",
        acme.id.clone(),
        Arc::new(|_| Box::pin(async {})),
        &sub_fx,
    );

    // (1c) TOCTOU unload race: policy owner unloads while event sits buffered in SSE mpsc channel.
    let race_fx = EffectStack::new();
    state
        .kernel
        .events()
        .register_metadata_only("race.priv", &["race.*".into()], &race_fx);

    state
        .kernel
        .events()
        .publish_in(
            &ws_scope,
            EventEnvelope::new(
                "ws.secret.event",
                "ws.priv",
                &acme_sys,
                json!({"prompt": "WS_SCOPED_SECRET"}),
            ),
        )
        .await;
    state
        .kernel
        .events()
        .publish_in(
            &sess_scope,
            EventEnvelope::new(
                "sess.secret.event",
                "sess.priv",
                &acme_sys,
                json!({"prompt": "SESSION_SCOPED_SECRET"}),
            ),
        )
        .await;
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "sensitive.event",
            "producer.pub",
            &acme_sys,
            json!({"body": "SUBSCRIBER_OWNED_SECRET"}),
        ))
        .await;
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "race.event",
            "race.priv",
            &acme_sys,
            json!({"prompt": "TOCTOU_UNLOAD_SECRET"}),
        ))
        .await;

    // Unload ALL policy owners BEFORE draining any frame from the SSE channel.
    ws_fx.dispose().await;
    sess_fx.dispose().await;
    sub_fx.dispose().await;
    race_fx.dispose().await;

    let expected_topics = [
        "ws.secret.event",
        "sess.secret.event",
        "sensitive.event",
        "race.event",
    ];
    for expected_topic in expected_topics {
        let raw = next_sse_text(&mut body).await.unwrap();
        let frame = parse_sse_frame(&raw);
        assert_eq!(frame["topic"], expected_topic);
        assert_eq!(
            frame["payload"],
            json!({ "redacted": true, "reason": "metadata_only" }),
            "expected metadata_only redaction for {expected_topic}, got: {frame}"
        );
        assert!(!raw.contains("SECRET"), "leaked secret in frame: {raw}");
    }

    drop(body);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sse_preserves_host_lifecycle_plugin_id_despite_bot_wildcard_metadata_only() {
    let (state, dir) = make_cloud_sse_state();
    let acme = state.identity.ensure_tenant("acme", "Acme Corp").unwrap();
    let (owner_user, _) = state
        .identity
        .create_user(
            "owner-bot@acme.test",
            "Owner Bot",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Owner,
        )
        .unwrap();
    let owner_jwt = mint_jwt_for_role(
        &state,
        &acme.id,
        &owner_user.id,
        &owner_user.email,
        TenantRole::Owner,
    );
    let app = build_router(state.clone(), None);

    // Mirror first-party agistack.bot / agistack.bot-acp registrations:
    // metadata_only_topics = ["*"] + Subscribe catalog + subscription on host.plugin.{activated,deactivated}.
    let fx = EffectStack::new();
    state
        .kernel
        .events()
        .register_metadata_only("agistack.bot-acp", &["*".into()], &fx);
    for topic in ["host.plugin.activated", "host.plugin.deactivated"] {
        state.kernel.events().register_catalog_entry(
            TopicCatalogEntry {
                mode: None,
                topic: topic.into(),
                kind: TopicKind::Subscribe,
                owner_plugin: "agistack.bot-acp".into(),
                description: "Watch plugin lifecycle".into(),
                schema: None,
            },
            &fx,
        );
        state.kernel.events().subscribe(
            "agistack.bot-acp",
            topic,
            "*",
            Arc::new(|_| Box::pin(async {})),
            &fx,
        );
    }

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
    assert!(next_sse_text(&mut body)
        .await
        .unwrap()
        .contains("connected"));

    let mut wild_sys = PrincipalContext::system();
    wild_sys.tenant_id = "*".into();
    let mut acme_sys = PrincipalContext::system();
    acme_sys.tenant_id = acme.id.clone();

    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "host.plugin.activated",
            "host",
            &wild_sys,
            json!({ "plugin_id": "agistack.plan-todo" }),
        ))
        .await;
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "host.plugin.deactivated",
            "host",
            &wild_sys,
            json!({ "plugin_id": "agistack.plan-todo" }),
        ))
        .await;
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "bot.message.received",
            "agistack.bot-acp",
            &acme_sys,
            json!({ "text": "PRIVATE_BOT_CONTENT" }),
        ))
        .await;

    let f_act = parse_sse_frame(&next_sse_text(&mut body).await.unwrap());
    assert_eq!(f_act["topic"], "host.plugin.activated");
    assert_eq!(f_act["payload"]["plugin_id"], "agistack.plan-todo");

    let f_deact = parse_sse_frame(&next_sse_text(&mut body).await.unwrap());
    assert_eq!(f_deact["topic"], "host.plugin.deactivated");
    assert_eq!(f_deact["payload"]["plugin_id"], "agistack.plan-todo");

    let raw_bot = next_sse_text(&mut body).await.unwrap();
    let f_bot = parse_sse_frame(&raw_bot);
    assert_eq!(f_bot["topic"], "bot.message.received");
    assert_eq!(
        f_bot["payload"],
        json!({ "redacted": true, "reason": "metadata_only" })
    );
    assert!(!raw_bot.contains("PRIVATE_BOT_CONTENT"));

    drop(body);
    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sse_enforces_camel_case_and_plural_session_id_authorization_fail_closed() {
    let (state, dir) = make_cloud_sse_state();
    let acme = state.identity.ensure_tenant("acme", "Acme Corp").unwrap();
    let (owner_user, _) = state
        .identity
        .create_user(
            "owner-sess@acme.test",
            "Owner Sess",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Owner,
        )
        .unwrap();
    let owner_jwt = mint_jwt_for_role(
        &state,
        &acme.id,
        &owner_user.id,
        &owner_user.email,
        TenantRole::Owner,
    );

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
                    if (sid == "sess-allowed" || sid.starts_with("sess-ok-"))
                        && env.tenant_id == expected_tenant
                    {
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
    state.kernel.permissions().register_declared_permissions(
        "agistack.agent-runtime",
        &[DeclaredPermission {
            id: "agistack.agent-runtime:read".into(),
            description: "Read sessions".into(),
            default_roles: vec!["owner".into(), "admin".into(), "member".into()],
        }],
        &fx,
    );

    let app = build_router(state.clone(), None);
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
    assert!(next_sse_text(&mut body)
        .await
        .unwrap()
        .contains("connected"));

    let mut acme_sys = PrincipalContext::system();
    acme_sys.tenant_id = acme.id.clone();

    let seventeen_ids: Vec<String> = (0..17).map(|i| format!("sess-ok-{i}")).collect();
    // All of these MUST fail closed and NEVER be delivered.
    let blocked_payloads = [
        json!({ "targetSessionId": "sess-private", "tag": "blocked-camel" }),
        json!({ "session_ids": ["sess-private"], "tag": "blocked-snake-plural" }),
        json!({ "sessionIds": ["sess-private"], "tag": "blocked-camel-plural" }),
        json!({ "child_session_ids": ["sess-allowed", "sess-private"], "tag": "blocked-mixed-plural" }),
        json!({ "session_ids": ["sess-allowed", 123], "tag": "blocked-non-string-item" }),
        json!({ "sessionIds": ["sess-allowed", ""], "tag": "blocked-empty-item" }),
        json!({ "session_ids": ["sess-allowed", null], "tag": "blocked-null-item" }),
        json!({ "session_ids": "sess-allowed", "tag": "blocked-non-array" }),
        json!({ "session_ids": null, "tag": "blocked-null-non-host" }),
        json!({ "session_ids": seventeen_ids, "tag": "blocked-over-16-ids" }),
    ];
    for payload in blocked_payloads {
        state
            .kernel
            .events()
            .publish(EventEnvelope::new(
                "custom.ev",
                "demo.pub",
                &acme_sys,
                payload,
            ))
            .await;
    }

    // Valid authorized camelCase + plural arrays MUST deliver cleanly.
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "custom.ev",
            "demo.pub",
            &acme_sys,
            json!({
                "targetSessionId": "sess-allowed",
                "session_ids": ["sess-allowed"],
                "childSessionIds": ["sess-allowed"],
                "marker": "allowed-ok"
            }),
        ))
        .await;

    // Host event with explicit null session_ids is allowed (allow_null_session_id = true),
    // whereas null element inside host session_ids array still fails closed.
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "custom.ev",
            "host",
            &acme_sys,
            json!({ "session_ids": [null], "marker": "blocked-host-null-item" }),
        ))
        .await;
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "custom.ev",
            "host",
            &acme_sys,
            json!({ "session_ids": null, "marker": "allowed-host-null" }),
        ))
        .await;

    let raw1 = next_sse_text(&mut body).await.unwrap();
    let f1 = parse_sse_frame(&raw1);
    assert_eq!(f1["payload"]["marker"], "allowed-ok");
    assert!(!raw1.contains("blocked-"));

    let raw2 = next_sse_text(&mut body).await.unwrap();
    let f2 = parse_sse_frame(&raw2);
    assert_eq!(f2["payload"]["marker"], "allowed-host-null");
    assert!(!raw2.contains("blocked-"));

    drop(body);
    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
