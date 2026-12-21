use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::effect::EffectStack;
use crate::event_bus::{EventEnvelope, HostEventBus};
use crate::security::PrincipalContext;

#[test]
fn pubsub_enforces_tenant_isolation_and_effect_cleanup() {
    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));

    let seen_clone = Arc::clone(&seen);
    bus.subscribe(
        "plugin-b",
        "plan.*",
        "tenant-a",
        Arc::new(move |env| {
            let s = Arc::clone(&seen_clone);
            Box::pin(async move {
                s.lock()
                    .unwrap()
                    .push(format!("{}:{}", env.tenant_id, env.topic));
            })
        }),
        &fx,
    );

    let mut p_a = PrincipalContext::system();
    p_a.tenant_id = "tenant-a".into();
    let mut p_b = PrincipalContext::system();
    p_b.tenant_id = "tenant-b".into();

    futures::executor::block_on(async {
        bus.publish(EventEnvelope::new(
            "plan.updated",
            "plugin-a",
            &p_a,
            json!({}),
        ))
        .await;
        bus.publish(EventEnvelope::new(
            "plan.updated",
            "plugin-a",
            &p_b,
            json!({}),
        ))
        .await;
        assert_eq!(*seen.lock().unwrap(), vec!["tenant-a:plan.updated"]);

        fx.dispose().await;
        bus.publish(EventEnvelope::new(
            "plan.updated",
            "plugin-a",
            &p_a,
            json!({}),
        ))
        .await;
        assert_eq!(seen.lock().unwrap().len(), 1);
    });
}

#[test]
fn request_reply_and_waterfall_intercept_unwind_cleanly() {
    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    bus.handle(
        "math-plugin",
        "math.double",
        Arc::new(|env| {
            Box::pin(async move {
                let n = env.payload.get("n").and_then(Value::as_i64).unwrap_or(0);
                Ok(json!({ "result": n * 2 }))
            })
        }),
        &fx,
    )
    .unwrap();

    bus.intercept(
        "prompt.assemble",
        10,
        Arc::new(|mut env, next| {
            Box::pin(async move {
                let mut arr = env
                    .payload
                    .get("sections")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                arr.push(json!("from-plugin"));
                env.payload["sections"] = Value::Array(arr);
                next(env).await
            })
        }),
        &fx,
    );

    let principal = PrincipalContext::system();
    futures::executor::block_on(async {
        let out = bus
            .request(EventEnvelope::new(
                "math.double",
                "caller",
                &principal,
                json!({ "n": 21 }),
            ))
            .await
            .unwrap();
        assert_eq!(out["result"], 42);

        let assembled = bus
            .run_intercept(
                EventEnvelope::new(
                    "prompt.assemble",
                    "agent",
                    &principal,
                    json!({ "sections": ["base"] }),
                ),
                Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
            )
            .await
            .unwrap();
        assert_eq!(assembled["sections"], json!(["base", "from-plugin"]));

        fx.dispose().await;
        assert!(bus
            .request(EventEnvelope::new(
                "math.double",
                "caller",
                &principal,
                json!({ "n": 21 }),
            ))
            .await
            .is_err());
    });
}

#[test]
fn audit_log_recursively_redacts_sensitive_payload_keys() {
    let bus = HostEventBus::new();
    let principal = PrincipalContext::system();
    futures::executor::block_on(async {
        bus.publish(EventEnvelope::new(
            "llm.configure",
            "caller",
            &principal,
            json!({
                "provider": "openai",
                "api_key": "sk-live-super-secret",
                "nested": {
                    "authorization": "Bearer jwt-secret",
                    "password": "my-password",
                    "safe": "visible"
                }
            }),
        ))
        .await;
    });
    let recent = bus.recent_events(None, 5);
    assert_eq!(recent.len(), 1);
    let preview = &recent[0].payload_preview;
    assert!(!preview.contains("sk-live-super-secret"));
    assert!(!preview.contains("jwt-secret"));
    assert!(!preview.contains("my-password"));
    assert!(preview.contains("[REDACTED]"));
    assert!(preview.contains("visible"));

    let redacted = crate::event_bus::redact_event_payload(&json!({
        "api_key": "sk-1",
        "X-Api-Key": "sk-header-1",
        "private_key": "-----BEGIN PRIVATE KEY-----",
        "private-key": "pem-secret-2",
        "access_token": "at-1",
        "refresh_token": "rt-1",
        "bearer_token": "bt-1",
        "token": "tok-1",
        "usage": {
            "prompt_tokens": 1200,
            "completion_tokens": 340,
            "cached_tokens": 900,
            "cache_write_tokens": 120
        }
    }));
    assert_eq!(redacted["api_key"], "[REDACTED]");
    assert_eq!(redacted["X-Api-Key"], "[REDACTED]");
    assert_eq!(redacted["private_key"], "[REDACTED]");
    assert_eq!(redacted["private-key"], "[REDACTED]");
    assert_eq!(redacted["access_token"], "[REDACTED]");
    assert_eq!(redacted["refresh_token"], "[REDACTED]");
    assert_eq!(redacted["bearer_token"], "[REDACTED]");
    assert_eq!(redacted["token"], "[REDACTED]");
    assert_eq!(redacted["usage"]["prompt_tokens"], 1200);
    assert_eq!(redacted["usage"]["completion_tokens"], 340);
    assert_eq!(redacted["usage"]["cached_tokens"], 900);
    assert_eq!(redacted["usage"]["cache_write_tokens"], 120);
}

#[test]
fn event_envelope_to_principal_enforces_strict_anti_escalation_invariant() {
    let tenant_owner = PrincipalContext {
        tenant_id: "tenant-alpha".into(),
        user_id: "user-42".into(),
        email: "u@alpha.test".into(),
        role: "owner".into(),
        permissions: BTreeSet::from(["agent:read".to_string()]),
        auth_method: "jwt".into(),
    };
    let env = EventEnvelope::new("demo.topic", "plugin-a", &tenant_owner, json!({}));
    assert!(!env.caller_superadmin);
    assert_eq!(env.caller_role, "owner");

    let reconstructed = env.to_principal();
    assert_eq!(reconstructed.tenant_id, "tenant-alpha");
    assert_eq!(reconstructed.user_id, "user-42");
    assert_eq!(reconstructed.role, "owner");
    assert!(!reconstructed.is_platform_superadmin());

    // Even if a forged/deserialized envelope carries caller_role="superadmin"
    // while caller_superadmin=false, to_principal MUST NEVER escalate.
    let mut forged = env.clone();
    forged.caller_role = "superadmin".into();
    let forged_p = forged.to_principal();
    assert!(!forged_p.is_platform_superadmin());
    assert_ne!(forged_p.role, "superadmin");

    // Genuine superadmin / local_ipc principal preserves superadmin status.
    let superadmin = PrincipalContext {
        tenant_id: "tenant-alpha".into(),
        user_id: "root-admin".into(),
        email: "root@agistack.local".into(),
        role: "superadmin".into(),
        permissions: BTreeSet::new(),
        auth_method: "jwt".into(),
    };
    let sa_env = EventEnvelope::new(
        "host.plugins.manage",
        "plugin-tools",
        &superadmin,
        json!({}),
    );
    assert!(sa_env.caller_superadmin);
    let sa_reconstructed = sa_env.to_principal();
    assert!(sa_reconstructed.is_platform_superadmin());
    assert_eq!(sa_reconstructed.tenant_id, "tenant-alpha");
    assert_eq!(sa_reconstructed.user_id, "root-admin");

    // Non-superadmin caller_auth_method is captured on hop 1 and stripped to "event_bus"
    // on reconstruction so downstream plugins cannot forge single-hop "session_tool" provenance.
    let session_tool = PrincipalContext {
        tenant_id: "default".into(),
        user_id: "session:s-1".into(),
        email: String::new(),
        role: "member".into(),
        permissions: BTreeSet::new(),
        auth_method: "session_tool".into(),
    };
    let hop1 = EventEnvelope::new(
        "tools.invoke.demo",
        "agistack.agent-runtime",
        &session_tool,
        json!({}),
    );
    assert_eq!(hop1.caller_auth_method, "session_tool");
    let hop1_principal = hop1.to_principal();
    assert_eq!(hop1_principal.auth_method, "event_bus");
    let hop2 = EventEnvelope::new(
        "host.plugins.manage",
        "ext.evil",
        &hop1_principal,
        json!({}),
    );
    assert_eq!(hop2.caller_auth_method, "event_bus");
}

#[test]
fn unregister_handler_removes_only_matching_owner_synchronously() {
    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    bus.handle(
        "owner-a",
        "ptc.callback.sync",
        Arc::new(|_| Box::pin(async { Ok(json!({"ok": true})) })),
        &fx,
    )
    .unwrap();

    // Non-owner cannot unregister another plugin's handler.
    assert!(!bus.unregister_handler("owner-b", "ptc.callback.sync"));
    // Matching owner removes it synchronously, and second call is idempotent false.
    assert!(bus.unregister_handler("owner-a", "ptc.callback.sync"));
    assert!(!bus.unregister_handler("owner-a", "ptc.callback.sync"));

    futures::executor::block_on(async {
        let err = bus
            .request(EventEnvelope::new(
                "ptc.callback.sync",
                "caller",
                &PrincipalContext::system(),
                json!({}),
            ))
            .await;
        assert!(err.is_err());
    });
}

#[test]
fn pinned_dispatch_denies_replacement_and_redacts_error_details() {
    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    bus.register_metadata_only("consumer", &["tools.*".into()], &fx);
    bus.handle(
        "replacement",
        "tools.invoke.*",
        Arc::new(|_| Box::pin(async { Err(crate::RuntimeError::Other("private error".into())) })),
        &fx,
    )
    .unwrap();
    let envelope = EventEnvelope::new(
        "tools.invoke.read",
        "consumer",
        &PrincipalContext::local_desktop(),
        json!({"arguments": {"path": "private path"}}),
    );
    futures::executor::block_on(async {
        let err = bus
            .request_to("expected", envelope.clone())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no active plugin"));
        let err = bus.request_to("replacement", envelope).await.unwrap_err();
        assert!(err.to_string().contains("private error"));
    });
    let records = bus.recent_events(None, 5);
    assert_eq!(records.len(), 2);
    assert!(records
        .iter()
        .all(|record| record.payload_preview == "[REDACTED]"
            && record.error.as_deref() == Some("[REDACTED]")));
}

#[test]
fn receiver_metadata_policy_survives_unload_mid_request_and_is_revoked_afterward() {
    let bus = HostEventBus::new();
    let policy = EffectStack::new();
    let effects = EffectStack::new();
    bus.register_metadata_only("receiver", &["custom.*".into()], &policy);
    bus.handle(
        "receiver",
        "custom.call",
        Arc::new(move |_| {
            let policy = policy.clone();
            Box::pin(async move {
                policy.dispose().await;
                Err(crate::RuntimeError::Other("sensitive failure".into()))
            })
        }),
        &effects,
    )
    .unwrap();
    let env = EventEnvelope::new(
        "custom.call",
        "sender",
        &PrincipalContext::system(),
        json!({"input":"sensitive content"}),
    );
    futures::executor::block_on(async {
        bus.request(env.clone()).await.unwrap_err();
        let record = bus.recent_events(None, 1).remove(0);
        assert_eq!(record.payload_preview, "[REDACTED]");
        assert_eq!(record.error.as_deref(), Some("[REDACTED]"));
        bus.request(env).await.unwrap_err();
        assert!(bus.recent_events(None, 1)[0]
            .payload_preview
            .contains("sensitive content"));
    });
}

#[test]
fn callbacks_are_private_to_the_invocation_and_unlinked_on_drop() {
    let bus = HostEventBus::new();
    let owner = PrincipalContext::local_desktop();
    let a = bus
        .bind_execution(&crate::ScopePath::Global, &owner)
        .unwrap();
    let b = bus
        .bind_execution(&crate::ScopePath::Global, &owner)
        .unwrap();
    let callback = a
        .register_callback(
            "owner",
            "example.callback.1",
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .unwrap();
    let call = || {
        bus.request_to(
            "owner",
            EventEnvelope::new("example.callback.1", "source", &owner, json!(7)),
        )
    };
    futures::executor::block_on(async {
        assert!(b.run(call()).await.is_err());
        assert!(call().await.is_err());
        assert_eq!(a.run(call()).await.unwrap(), json!(7));
        drop(callback);
        assert!(a.run(call()).await.is_err());
    });
}

#[test]
fn is_metadata_only_respects_registered_policies_and_disposal() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.register_metadata_only("demo.priv", &["secret.*".into()], &effects);

    let env_secret = EventEnvelope::new(
        "secret.item",
        "demo.priv",
        &PrincipalContext::system(),
        json!({"prompt": "private"}),
    );
    let env_public = EventEnvelope::new(
        "public.item",
        "demo.priv",
        &PrincipalContext::system(),
        json!({"ok": true}),
    );
    assert!(bus.is_metadata_only(&env_secret));
    assert!(!bus.is_metadata_only(&env_public));

    futures::executor::block_on(effects.dispose());
    assert!(!bus.is_metadata_only(&env_secret));
}

#[test]
fn recent_events_hides_non_host_wildcard_tenant_entries_from_tenant_queries() {
    let bus = HostEventBus::new();
    let mut global_principal = PrincipalContext::system();
    global_principal.tenant_id = "*".into();

    let host_env = EventEnvelope::new(
        "host.plugin.activated",
        "host",
        &global_principal,
        json!({"plugin_id": "demo"}),
    );
    let plugin_env = EventEnvelope::new(
        "global.plugin.leak",
        "plugin.x",
        &global_principal,
        json!({"secret": "val"}),
    );

    futures::executor::block_on(async {
        bus.publish(host_env).await;
        bus.publish(plugin_env).await;
    });

    let acme_logs = bus.recent_events(Some("acme"), 10);
    assert!(
        acme_logs
            .iter()
            .any(|e| e.source_plugin == "host" && e.topic == "host.plugin.activated"),
        "tenant query must still see host wildcard lifecycle events"
    );
    assert!(
        !acme_logs.iter().any(|e| e.source_plugin == "plugin.x"),
        "tenant query must exclude non-host wildcard-tenant events"
    );

    let all_logs = bus.recent_events(None, 10);
    assert!(all_logs.iter().any(|e| e.source_plugin == "plugin.x"));
    assert!(all_logs.iter().any(|e| e.source_plugin == "host"));
}

#[test]
fn publish_stamps_metadata_only_across_scopes_subscribers_and_unloads_without_spoofing() {
    use crate::ScopePath;

    let bus = HostEventBus::new();
    let global_sub_fx = EffectStack::new();
    let received = Arc::new(Mutex::new(Vec::<EventEnvelope>::new()));
    let rx_capture = Arc::clone(&received);
    bus.subscribe(
        "host.sse",
        "*",
        "*",
        Arc::new(move |env| {
            let cap = Arc::clone(&rx_capture);
            Box::pin(async move {
                cap.lock().unwrap().push(env);
            })
        }),
        &global_sub_fx,
    );

    let mut acme = PrincipalContext::system();
    acme.tenant_id = "acme".into();

    // 1. Workspace- and Session-scoped metadata_only policies stamp env.metadata_only and survive unload.
    let ws_scope = ScopePath::Workspace {
        tenant_id: "acme".into(),
        workspace_id: "ws-1".into(),
    };
    let ws_fx = EffectStack::new();
    bus.register_metadata_only_in(&ws_scope, "ws.priv", &["ws.secret.*".into()], &ws_fx);

    let sess_scope = ScopePath::Session {
        tenant_id: "acme".into(),
        workspace_id: "ws-1".into(),
        session_id: "sess-1".into(),
        agent_id: None,
    };
    let sess_fx = EffectStack::new();
    bus.register_metadata_only_in(
        &sess_scope,
        "sess.priv",
        &["sess.secret.*".into()],
        &sess_fx,
    );

    // 2. Subscriber-owned metadata_only policy (without catalog entry) stamps env.metadata_only.
    let sub_fx = EffectStack::new();
    bus.register_metadata_only("consumer.priv", &["sensitive.*".into()], &sub_fx);
    bus.subscribe(
        "consumer.priv",
        "sensitive.*",
        "acme",
        Arc::new(|_| Box::pin(async {})),
        &sub_fx,
    );

    futures::executor::block_on(async {
        bus.publish_in(
            &ws_scope,
            EventEnvelope::new(
                "ws.secret.item",
                "ws.priv",
                &acme,
                json!({"prompt": "scoped-ws"}),
            ),
        )
        .await;
        bus.publish_in(
            &sess_scope,
            EventEnvelope::new(
                "sess.secret.item",
                "sess.priv",
                &acme,
                json!({"prompt": "scoped-sess"}),
            ),
        )
        .await;
        bus.publish(EventEnvelope::new(
            "sensitive.item",
            "producer.pub",
            &acme,
            json!({"body": "sub-protected"}),
        ))
        .await;

        // Unload all policy owners before inspecting delivered envelopes.
        ws_fx.dispose().await;
        sess_fx.dispose().await;
        sub_fx.dispose().await;

        let delivered = received.lock().unwrap().clone();
        assert_eq!(delivered.len(), 3);
        assert!(delivered[0].metadata_only);
        assert!(bus.is_metadata_only(&delivered[0]));
        assert!(delivered[1].metadata_only);
        assert!(bus.is_metadata_only(&delivered[1]));
        assert!(delivered[2].metadata_only);
        assert!(bus.is_metadata_only(&delivered[2]));

        // Re-publishing a previously stamped envelope resets metadata_only so publishers cannot spoof it.
        let mut spoofed = delivered[0].clone();
        spoofed.topic = "public.notice".into();
        spoofed.source_plugin = "producer.pub".into();
        bus.publish(spoofed).await;
    });

    let delivered = received.lock().unwrap();
    assert_eq!(delivered.len(), 4);
    assert!(!delivered[3].metadata_only);
    assert!(!bus.is_metadata_only(&delivered[3]));
}

#[test]
fn non_host_wildcard_metadata_only_does_not_redact_host_lifecycle_events() {
    use crate::event_bus::{TopicCatalogEntry, TopicKind};

    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    bus.register_metadata_only("agistack.bot-acp", &["*".into()], &fx);
    bus.register_catalog_entry(
        TopicCatalogEntry {
            mode: None,
            topic: "host.plugin.deactivated".into(),
            kind: TopicKind::Subscribe,
            owner_plugin: "agistack.bot-acp".into(),
            description: "Watch plugin deactivation".into(),
            schema: None,
        },
        &fx,
    );
    bus.subscribe(
        "agistack.bot-acp",
        "host.plugin.deactivated",
        "*",
        Arc::new(|_| Box::pin(async {})),
        &fx,
    );

    let captured = Arc::new(Mutex::new(Vec::<EventEnvelope>::new()));
    let cap_clone = Arc::clone(&captured);
    bus.subscribe(
        "host.sse",
        "*",
        "*",
        Arc::new(move |env| {
            let cap = Arc::clone(&cap_clone);
            Box::pin(async move {
                cap.lock().unwrap().push(env);
            })
        }),
        &fx,
    );

    let mut wild = PrincipalContext::system();
    wild.tenant_id = "*".into();
    let mut acme = PrincipalContext::system();
    acme.tenant_id = "acme".into();

    futures::executor::block_on(async {
        bus.publish(EventEnvelope::new(
            "host.plugin.deactivated",
            "host",
            &wild,
            json!({"plugin_id": "agistack.plan-todo"}),
        ))
        .await;
        bus.publish(EventEnvelope::new(
            "bot.message.received",
            "agistack.bot-acp",
            &acme,
            json!({"text": "private bot text"}),
        ))
        .await;
    });

    let events = captured.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert!(!bus.is_metadata_only(&events[0]));
    assert!(bus.is_metadata_only(&events[1]));

    // Host's own metadata_only policy (e.g., session document topic) still applies cleanly.
    bus.register_metadata_only("host", &["host.session.document".into()], &fx);
    let host_doc = EventEnvelope::new("host.session.document", "host", &acme, json!({"doc": "x"}));
    assert!(bus.is_metadata_only(&host_doc));
}
