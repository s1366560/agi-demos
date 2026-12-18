use super::*;
use crate::ScopePath;
use futures::executor::block_on;
use serde_json::json;
use std::sync::Mutex;

fn session(id: &str) -> ScopePath {
    ScopePath::Session {
        tenant_id: "acme".into(),
        workspace_id: "dev".into(),
        session_id: id.into(),
        agent_id: None,
    }
}

fn event(tenant: &str) -> EventEnvelope {
    let mut caller = PrincipalContext::local_desktop();
    caller.tenant_id = tenant.into();
    EventEnvelope::new("tools.read", "caller", &caller, json!([]))
}

fn answer(name: &'static str) -> EventRequestHandler {
    Arc::new(move |_| Box::pin(async move { Ok(json!(name)) }))
}

#[test]
fn nearest_handler_shadows_parents_and_disposal_restores_fallback() {
    let bus = HostEventBus::new();
    let global = EffectStack::new();
    let tenant = EffectStack::new();
    let workspace = EffectStack::new();
    let own = EffectStack::new();
    let local = session("one");
    let dev = ScopePath::Workspace {
        tenant_id: "acme".into(),
        workspace_id: "dev".into(),
    };
    bus.handle("g", "tools.read", answer("global"), &global)
        .unwrap();
    bus.handle_in(
        &ScopePath::for_tenant("acme"),
        "t",
        "tools.read",
        answer("tenant"),
        &tenant,
    )
    .unwrap();
    bus.handle_in(&dev, "w", "tools.read", answer("dev"), &workspace)
        .unwrap();
    bus.handle_in(&local, "s", "tools.*", answer("session"), &own)
        .unwrap();
    assert!(bus
        .handle_in(&local, "conflict", "tools.*", answer("bad"), &own)
        .is_err());
    block_on(async {
        assert_eq!(bus.request(event("acme")).await.unwrap(), "tenant");
        assert_eq!(bus.request(event("other")).await.unwrap(), "global");
        assert_eq!(
            bus.request_in(&session("two"), event("acme"))
                .await
                .unwrap(),
            "dev"
        );
        assert_eq!(
            bus.request_in(&local, event("acme")).await.unwrap(),
            "session"
        );
        assert!(bus.request_to_in(&local, "w", event("acme")).await.is_err());
        assert!(bus.request_in(&local, event("other")).await.is_err());
        own.dispose().await;
        assert_eq!(
            bus.request_to_in(&local, "w", event("acme")).await.unwrap(),
            "dev"
        );
        workspace.dispose().await;
        assert_eq!(
            bus.request_in(&local, event("acme")).await.unwrap(),
            "tenant"
        );
        tenant.dispose().await;
        assert_eq!(
            bus.request_in(&local, event("acme")).await.unwrap(),
            "global"
        );
    });
}

#[test]
fn old_effect_cannot_remove_same_owner_replacement_or_expose_scoped_topics() {
    let bus = HostEventBus::new();
    let first = EffectStack::new();
    let replacement = EffectStack::new();
    let local = session("one");
    bus.handle_in(&local, "reader", "tools.read", answer("old"), &first)
        .unwrap();
    assert!(!bus.has_handler("tools.read"));
    assert!(bus.handled_topics().is_empty());
    assert!(!bus.unregister_handler("reader", "tools.read"));
    assert!(bus.unregister_handler_in(&local, "reader", "tools.read"));
    bus.handle_in(&local, "reader", "tools.read", answer("new"), &replacement)
        .unwrap();
    first.dispose_sync();
    assert_eq!(
        block_on(bus.request_in(&local, event("acme"))).unwrap(),
        "new"
    );
    replacement.dispose_sync();
    assert!(!bus.has_handler_in(&local, "tools.read"));
}

fn append(label: &'static str) -> EventInterceptor {
    Arc::new(move |mut env, next| {
        Box::pin(async move {
            env.payload.as_array_mut().unwrap().push(json!(label));
            next(env).await
        })
    })
}

#[test]
fn waterfall_is_outer_to_inner_then_priority_and_drops_scoped_entries() {
    let bus = HostEventBus::new();
    let shared = EffectStack::new();
    let private = EffectStack::new();
    let local = session("one");
    let tenant = ScopePath::for_tenant("acme");
    let terminal: WaterfallTerminal<_, _, _> =
        Arc::new(|env: EventEnvelope| Box::pin(async move { Ok(env.payload) }));
    bus.intercept("tools.read", 100, append("global"), &shared);
    bus.intercept_in(&local, "tools.read", -5, append("session"), &private);
    bus.intercept_in(&tenant, "tools.read", 1, append("late"), &shared);
    bus.intercept_in(&tenant, "tools.read", 0, append("early"), &shared);
    block_on(async {
        assert!(bus
            .run_intercept_in(&local, event("other"), terminal.clone())
            .await
            .is_err());
        assert_eq!(
            bus.run_intercept_in(&local, event("acme"), terminal.clone())
                .await
                .unwrap(),
            json!(["global", "early", "late", "session"])
        );
        assert_eq!(
            bus.run_intercept(event("acme"), terminal.clone())
                .await
                .unwrap(),
            json!(["global", "early", "late"])
        );
        assert_eq!(
            bus.run_intercept(event("other"), terminal.clone())
                .await
                .unwrap(),
            json!(["global"])
        );
        private.dispose().await;
        assert_eq!(
            bus.run_intercept_in(&local, event("acme"), terminal)
                .await
                .unwrap(),
            json!(["global", "early", "late"])
        );
        shared.dispose().await;
        assert!(!bus.has_interceptors_in(&local, "tools.read"));
    });
}

#[test]
fn scoped_publication_is_visible_only_in_its_lineage_and_keeps_audit_private() {
    let bus = HostEventBus::new();
    let global = EffectStack::new();
    let private = EffectStack::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let local = session("one");
    for (scope, owner, effects) in [
        (ScopePath::Global, "all", &global),
        (local.clone(), "private", &private),
        (session("two"), "other", &private),
    ] {
        let calls = seen.clone();
        bus.subscribe_in(
            &scope,
            owner,
            "tools.*",
            "*",
            Arc::new(move |_| {
                calls.lock().unwrap().push(owner);
                Box::pin(async {})
            }),
            effects,
        );
    }
    bus.register_metadata_only("private", &["tools.*".into()], &private);
    block_on(async {
        assert_eq!(bus.publish_in(&local, event("other")).await, 0);
        assert_eq!(bus.publish_in(&local, event("acme")).await, 2);
        assert_eq!(bus.recent_events(None, 1)[0].payload_preview, "[REDACTED]");
        assert_eq!(bus.publish(event("acme")).await, 1);
        private.dispose().await;
        assert_eq!(bus.publish_in(&local, event("acme")).await, 1);
    });
    assert_eq!(*seen.lock().unwrap(), ["all", "private", "all", "all"]);
}

#[test]
fn reused_registration_number_never_retargets_discovery_or_cleanup() {
    let bus = HostEventBus::new();
    let old = EffectStack::new();
    let next = EffectStack::new();
    let actor = event("acme").to_principal();
    let number = bus.next_id.load(Ordering::Relaxed);
    bus.handle("reader", "tools.read", answer("first"), &old)
        .unwrap();
    let bound = bus.bind_exact_request("tools.read", &actor).unwrap();
    let discovery = bus.request_snapshot(&actor);
    assert!(bus.unregister_handler("reader", "tools.read"));
    bus.next_id.store(number, Ordering::Relaxed);
    bus.handle("reader", "tools.read", answer("second"), &next)
        .unwrap();
    assert!(!bound.is_current());
    assert!(block_on(discovery.request_to("reader", event("acme"))).is_err());
    old.dispose_sync();
    assert_eq!(block_on(bus.request(event("acme"))).unwrap(), "second");
    next.dispose_sync();
}

#[test]
fn discovery_does_not_delegate_the_same_tenant_to_another_user_or_role() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    let actor = PrincipalContext::anonymous("acme");
    bus.handle("reader", "tools.read", answer("ok"), &effects)
        .unwrap();
    let batch = bus.request_snapshot(&actor);
    let event = || EventEnvelope::new("tools.read", "caller", &actor, json!({}));
    let mut other = event();
    other.user_id = "other".into();
    assert!(block_on(batch.request_to("reader", other)).is_err());
    let mut elevated = event();
    elevated.caller_superadmin = true;
    assert!(block_on(batch.request_to("reader", elevated)).is_err());
    assert_eq!(block_on(batch.request_to("reader", event())).unwrap(), "ok");
    effects.dispose_sync();
}
