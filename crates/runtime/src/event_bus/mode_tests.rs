use super::*;
use futures::executor::block_on;
use serde_json::json;
use std::sync::{atomic::AtomicUsize, Mutex};

fn event() -> EventEnvelope {
    EventEnvelope::new(
        "memory.read",
        "caller",
        &PrincipalContext::system(),
        json!({"sample": true}),
    )
}

fn published(mode: DispatchMode) -> TopicCatalogEntry {
    TopicCatalogEntry {
        topic: "memory.read".into(),
        mode: Some(mode),
        owner_plugin: "caller".into(),
        description: String::new(),
        kind: TopicKind::Publish,
        schema: None,
    }
}

#[test]
fn topic_mode_and_redaction_are_layer_local_and_reversible() {
    let bus = HostEventBus::new();
    let local = ScopePath::Workspace {
        tenant_id: "default".into(),
        workspace_id: "dev".into(),
    };
    let global = EffectStack::new();
    let private = EffectStack::new();
    bus.register_catalog_entry(published(DispatchMode::Serial), &global);
    bus.register_catalog_entry_in(&local, published(DispatchMode::Parallel), &private);
    bus.register_metadata_only_in(&local, "caller", &["memory.*".into()], &private);
    assert_eq!(bus.catalog(), [published(DispatchMode::Serial)]);
    block_on(async {
        bus.publish_parallel_in(&local, event()).await.unwrap();
        assert_eq!(bus.recent_events(None, 1)[0].payload_preview, "[REDACTED]");
        assert!(bus.publish_serial_in(&local, event()).await.is_err());
        bus.publish_serial(event()).await.unwrap();
        assert!(bus.recent_events(None, 1)[0]
            .payload_preview
            .contains("sample"));
        private.dispose().await;
        assert!(bus.publish_parallel_in(&local, event()).await.is_err());
        bus.publish_serial_in(&local, event()).await.unwrap();
        assert_eq!(bus.catalog(), [published(DispatchMode::Serial)]);
        global.dispose().await;
        assert_eq!(bus.inner.read().unwrap().layers.values().count(), 0);
    });
}

#[test]
fn serial_respects_priority_then_registration_order() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    for (i, priority) in [5, 2, 2].into_iter().enumerate() {
        let seen = seen.clone();
        bus.subscribe_ordered_in(
            &ScopePath::Global,
            "observer",
            "memory.*",
            SubscriptionOptions {
                tenant_scope: "*".into(),
                priority,
            },
            Arc::new(move |_| {
                seen.lock().unwrap().push(i);
                Box::pin(async {})
            }),
            &effects,
        );
    }
    assert_eq!(block_on(bus.publish_serial(event())).unwrap(), 3);
    assert_eq!(*seen.lock().unwrap(), [1, 2, 0]);
}

#[test]
fn parallel_polls_other_subscribers_before_the_first_completes() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let rx = Mutex::new(Some(rx));
    bus.subscribe(
        "first",
        "*",
        "*",
        Arc::new(move |_| {
            let rx = rx.lock().unwrap().take().unwrap();
            Box::pin(async move {
                rx.await.unwrap();
            })
        }),
        &effects,
    );
    let tx = Mutex::new(Some(tx));
    bus.subscribe(
        "second",
        "*",
        "*",
        Arc::new(move |_| {
            tx.lock().unwrap().take().unwrap().send(()).unwrap();
            Box::pin(async {})
        }),
        &effects,
    );
    block_on(async {
        let publication = bus.publish_parallel(event());
        futures::pin_mut!(publication);
        // Bound the number of polls so accidental serialization fails instead of hanging.
        let mut state = futures::poll!(&mut publication);
        if state.is_pending() {
            state = futures::poll!(&mut publication);
        }
        assert!(matches!(state, std::task::Poll::Ready(Ok(2))));
    });
}

#[test]
fn emit_defers_execution_and_audits_a_failed_subscriber_without_blocking_peers() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    assert!(bus.emit(event()).is_err());
    let queue = Arc::new(Mutex::new(Vec::new()));
    let pending = queue.clone();
    bus.set_emit_spawner(move |job| pending.lock().unwrap().push(job));
    let count = Arc::new(AtomicUsize::new(0));
    let called = count.clone();
    bus.subscribe(
        "failing",
        "*",
        "*",
        Arc::new(|_| panic!("callback failure")),
        &effects,
    );
    bus.subscribe(
        "healthy",
        "*",
        "*",
        Arc::new(move |_| {
            called.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {})
        }),
        &effects,
    );
    assert_eq!(bus.emit(event()).unwrap(), 2);
    assert_eq!(count.load(Ordering::Relaxed), 0);
    let job = queue.lock().unwrap().pop().unwrap();
    block_on(job);
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(
        bus.recent_events(None, 1)[0].error.as_deref(),
        Some("runtime error: event subscriber failed")
    );
}

#[test]
fn bail_ends_at_the_first_answer_and_unloads_cleanly() {
    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    for (priority, answer) in [(5, Some(5)), (2, None), (3, Some(3))] {
        let seen = seen.clone();
        bus.handle_bail_in(
            &ScopePath::Global,
            "reader",
            "memory.read",
            priority,
            Arc::new(move |_| {
                seen.lock().unwrap().push(priority);
                Box::pin(async move { Ok(answer.map(Value::from)) })
            }),
            &fx,
        )
        .unwrap();
    }
    assert_eq!(block_on(bus.request_bail(event())).unwrap(), Some(json!(3)));
    assert_eq!(*seen.lock().unwrap(), [2, 3]);
    assert_eq!(bus.recent_events(None, 1)[0].delivered_count, 2);
    fx.dispose_sync();
    assert_eq!(block_on(bus.request_bail(event())).unwrap(), None);
}

#[test]
fn only_explicit_short_circuits_can_return_success_without_awaiting_next() {
    let bus = HostEventBus::new();
    for allowed in [false, true] {
        let fx = EffectStack::new();
        bus.intercept_checked_in(
            &ScopePath::Global,
            "memory.read",
            0,
            allowed,
            Arc::new(|_, _| Box::pin(async { Ok(Value::Null) })),
            &fx,
        );
        let out = block_on(bus.run_intercept(event(), Arc::new(|_| panic!("short circuit"))));
        assert_eq!(out.is_ok(), allowed);
        fx.dispose_sync();
    }
    let fx = EffectStack::new();
    bus.intercept(
        "memory.read",
        0,
        Arc::new(|mut env, next| {
            env.tenant_id = "other".into();
            next(env)
        }),
        &fx,
    );
    assert!(block_on(bus.run_intercept(event(), Arc::new(|_| panic!("tenant mismatch")))).is_err());
}
