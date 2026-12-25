//! Observe the public kernel while another executor is blocked mid-activation.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use agistack_runtime::*;
use async_trait::async_trait;
use futures::{channel::oneshot, executor::block_on};
use serde_json::json;

const ID: &str = "probe";
const NS: &str = "plugin:probe";

#[test]
fn an_authorized_session_turn_never_reassigns_the_parent_or_elevates_the_child() {
    block_on(async {
        let bus = HostEventBus::new();
        let member = PrincipalContext::anonymous("caller");
        let admin = PrincipalContext::system();
        let session = ScopePath::for_session("owner", "task");
        let child = PrincipalContext {
            tenant_id: "owner".into(),
            user_id: "session:task".into(),
            role: "member".into(),
            auth_method: "session_tool".into(),
            ..member.clone()
        };
        let caller = bus.bind_execution(&ScopePath::Global, &member).unwrap();
        caller
            .run(async {
                assert!(bus.bind_session_turn(&session, &child).is_err());
                let spoofed = PrincipalContext {
                    tenant_id: member.tenant_id.clone(),
                    ..admin.clone()
                };
                let nested = bus.bind_execution(&ScopePath::Global, &spoofed).unwrap();
                nested
                    .run(async {
                        assert!(bus.bind_session_turn(&session, &child).is_err());
                    })
                    .await;
            })
            .await;
        let parent = bus.bind_execution(&ScopePath::Global, &admin).unwrap();
        parent
            .run(async {
                assert!(bus.bind_execution(&session, &child).is_err());
                assert!(bus.bind_session_turn(&session, &admin).is_err());
                assert!(bus.bind_session_turn(&ScopePath::Global, &child).is_err());
                let turn = bus.bind_session_turn(&session, &child).unwrap();
                turn.run(async {
                    assert!(bus.bind_execution(&session, &child).is_ok());
                    assert!(bus.bind_execution(&ScopePath::Global, &admin).is_err());
                    let other = PrincipalContext {
                        tenant_id: "another".into(),
                        ..child.clone()
                    };
                    assert!(bus
                        .bind_session_turn(&ScopePath::for_session("another", "task"), &other)
                        .is_err());
                })
                .await;
                assert!(bus.bind_execution(&session, &child).is_err());
                assert!(bus.bind_execution(&ScopePath::Global, &admin).is_ok());
            })
            .await;
    });
}

struct Probe {
    tag: &'static str,
    cleanup: Arc<AtomicUsize>,
    gate: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
}

impl Probe {
    fn new(tag: &'static str) -> Self {
        Self {
            tag,
            cleanup: Default::default(),
            gate: Default::default(),
        }
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for Probe {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(ID, self.tag, "1.0.0", PluginRuntimeKind::NativeModule);
        m.permissions.required = vec![
            "event:*".into(),
            "route:*".into(),
            format!("extra:{}", self.tag),
        ];
        m.settings.defaults = json!({"tag":self.tag});
        for method in ["GET", "WS"] {
            m.routes.push(PluginRouteSpec {
                response_mode: Default::default(),
                method: method.into(),
                path: format!("/{}", self.tag),
                auth: RouteAuthMode::Required,
                permission: None,
                description: self.tag.into(),
                request_schema: None,
                response_schema: None,
            });
        }
        m
    }

    async fn activate(&self, h: &ScopedHostApi) -> RuntimeResult<()> {
        let count = self.cleanup.clone();
        h.effects().push_sync(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let path = format!("/{}", self.tag);
        let stream_host = h.clone();
        h.routes_register(
            "GET",
            &path,
            route_handler(move |_| {
                let stream_host = stream_host.clone();
                async move {
                    if stream_host.manifest().name != "stream" {
                        return PluginHttpResponse::ok_json(&json!({}));
                    }
                    PluginHttpResponse::sse(Box::pin(futures::stream::repeat_with(move || {
                        let value = stream_host.settings_resolve(&SettingsLookupContext::default());
                        Ok(value["tag"]
                            .as_str()
                            .unwrap_or_default()
                            .as_bytes()
                            .to_owned())
                    })))
                }
            }),
        )?;
        h.ws_register(
            &path,
            RouteAuthMode::Required,
            None,
            Arc::new(|_| Box::pin(async {})),
        )?;
        let host = h.clone();
        h.events_handle(
            "probe.read",
            Arc::new(move |_| {
                let host = host.clone();
                Box::pin(async move {
                    host.require_capability("default", &format!("extra:{}", host.manifest().name))?;
                    Ok(host.settings_resolve(&SettingsLookupContext::default()))
                })
            }),
        )?;
        let host = h.clone();
        h.events_handle(
            "probe.write",
            Arc::new(move |env| {
                let result = host
                    .settings_update(env.payload)
                    .map(|revision| json!(revision));
                Box::pin(async move { result })
            }),
        )?;
        if self.tag == "lease" {
            h.events_request_with_cleanup(
                &PrincipalContext::system(),
                "allocate",
                json!({}),
                "release",
                json!({}),
            )
            .await?;
        }
        let gate = self.gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            let _ = entered.send(());
            release
                .await
                .map_err(|_| RuntimeError::Other("cancelled".into()))?;
        }
        Ok(())
    }
}

async fn observe(k: &HostKernel, tag: &str) {
    let path = format!("/{tag}");
    assert!(k.routes().match_route(ID, "GET", &path).is_some());
    assert!(k.ws_port().match_ws(ID, &path).is_some());
    assert_eq!(k.routes().list_for_plugin(ID).len(), 1);
    assert_eq!(k.active_manifest(ID).unwrap().name, tag);
    assert_eq!(
        k.context().fiber_info(ID).unwrap().state,
        FiberState::Active
    );
    assert!(k
        .permissions()
        .plugin_grants(ID)
        .contains(&format!("extra:{tag}")));
    assert_eq!(k.context().settings().get_raw(NS).unwrap()["tag"], tag);
    let reply = k
        .events()
        .request(EventEnvelope::new(
            "probe.read",
            "test",
            &PrincipalContext::system(),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(reply["tag"], tag);
}

#[test]
fn public_readers_see_live_old_handlers_until_commit() {
    block_on(async {
        let k = HostKernel::new("test");
        let first = Arc::new(Probe::new("old"));
        k.mount_plugin(first.clone(), None, None).await.unwrap();
        let next = Arc::new(Probe::new("new"));
        let (entered, paused) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        *next.gate.lock().unwrap() = Some((entered, release));
        let worker = k.clone();
        let thread = std::thread::spawn(move || {
            block_on(async move {
                let change = worker.defer_lifecycle([ID].into_iter()).unwrap();
                let view = change.view();
                view.run(async {
                    worker.unload_plugin(ID, false).await.unwrap();
                    worker.mount_plugin(next, None, None).await.unwrap();
                    observe(&worker, "new").await;
                })
                .await;
                change.commit().await;
            })
        });
        paused.await.unwrap();
        observe(&k, "old").await;
        assert_eq!(first.cleanup.load(Ordering::SeqCst), 0);
        resume.send(()).unwrap();
        thread.join().unwrap();
        observe(&k, "new").await;
        assert_eq!(first.cleanup.load(Ordering::SeqCst), 1);
        k.dispose().await;
    });
}

#[test]
fn rollback_discards_replacement_and_keeps_the_original_instance() {
    block_on(async {
        let k = HostKernel::new("test");
        let first = Arc::new(Probe::new("old"));
        let original = k.mount_plugin(first.clone(), None, None).await.unwrap();
        let next = Arc::new(Probe::new("new"));
        let batch = k.defer_lifecycle([ID].into_iter()).unwrap();
        let view = batch.view();
        view.run(async {
            k.unload_plugin(ID, false).await.unwrap();
            k.mount_plugin(next.clone(), None, None).await.unwrap();
            observe(&k, "new").await;
        })
        .await;
        observe(&k, "old").await;
        batch.rollback().await;
        assert_eq!(original.effects().state(), EffectState::Active);
        assert_eq!(next.cleanup.load(Ordering::SeqCst), 1);
        assert_eq!(first.cleanup.load(Ordering::SeqCst), 0);
        observe(&k, "old").await;
        k.dispose().await;
        assert_eq!(first.cleanup.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn cancelling_a_pending_mount_cleans_only_provisional_resources_and_releases_the_view() {
    block_on(async {
        let k = HostKernel::new("test");
        let first = Arc::new(Probe::new("old"));
        k.mount_plugin(first.clone(), None, None).await.unwrap();
        let next = Arc::new(Probe::new("new"));
        let (entered, mut paused) = oneshot::channel();
        let (_resume, release) = oneshot::channel();
        *next.gate.lock().unwrap() = Some((entered, release));
        let mut attempt = Box::pin(async {
            let change = k.defer_lifecycle([ID].into_iter()).unwrap();
            change
                .view()
                .run(async {
                    k.unload_plugin(ID, false).await.unwrap();
                    k.mount_plugin(next.clone(), None, None).await.unwrap();
                })
                .await;
            change.commit().await;
        });
        assert!(futures::poll!(&mut attempt).is_pending());
        assert_eq!(paused.try_recv().unwrap(), Some(()));
        observe(&k, "old").await;
        assert!(write_from_active_plugin(&k, "blocked").await.is_err());
        drop(attempt);
        assert_eq!(write_from_active_plugin(&k, "old").await.unwrap(), 2);
        observe(&k, "old").await;
        assert_eq!(next.cleanup.load(Ordering::SeqCst), 1);
        assert_eq!(first.cleanup.load(Ordering::SeqCst), 0);
        k.unload_plugin(ID, false).await.unwrap();
        assert_eq!(first.cleanup.load(Ordering::SeqCst), 1);
        k.dispose().await;
    });
}

#[test]
fn pending_first_mount_is_invisible_and_does_not_overwrite_concurrent_host_changes() {
    block_on(async {
        let k = HostKernel::new("test");
        let first = Arc::new(Probe::new("first"));
        let (entered, mut paused) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        *first.gate.lock().unwrap() = Some((entered, release));
        k.permissions()
            .set_plugin_grants("unrelated", vec!["demo:read".into()]);
        let events = k.events().clone();
        let mut mount = Box::pin(k.mount_plugin(first, None, None));
        assert!(futures::poll!(&mut mount).is_pending());
        assert_eq!(paused.try_recv().unwrap(), Some(()));
        assert!(k.context().settings().get_raw(NS).is_none());
        assert!(k.active_manifest(ID).is_none());
        assert!(k.context().fiber_info(ID).is_none());
        assert!(k.permissions().plugin_grants(ID).is_empty());
        assert!(!events.has_handler("probe.read"));
        assert!(k.routes().list_for_plugin(ID).is_empty());
        assert!(k.ws_port().list_ws_for_plugin(ID).is_empty());
        let scope = EffectStack::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        events.subscribe(
            "reader",
            "host.plugin.activated",
            "*",
            Arc::new(move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {})
            }),
            &scope,
        );
        k.permissions().revoke_plugin_grants("unrelated");
        resume.send(()).unwrap();
        mount.await.unwrap();
        assert!(k.permissions().plugin_grants("unrelated").is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        observe(&k, "first").await;
        scope.dispose().await;
        k.dispose().await;
    });
}

#[test]
fn retired_fiber_cannot_dispose_its_replacement() {
    block_on(async {
        let k = HostKernel::new("test");
        let retired = k
            .mount_plugin(Arc::new(Probe::new("old")), None, None)
            .await
            .unwrap();
        let change = k.defer_lifecycle([ID].into_iter()).unwrap();
        change
            .view()
            .run(async {
                k.unload_plugin(ID, false).await.unwrap();
                k.mount_plugin(Arc::new(Probe::new("new")), None, None)
                    .await
                    .unwrap();
            })
            .await;
        let delivery = change.commit();
        observe(&k, "new").await;
        delivery.await;
        retired.dispose().await;
        observe(&k, "new").await;
        k.dispose().await;
    });
}

#[test]
fn rollback_releases_provisional_resources_with_the_bound_provider_and_grants() {
    block_on(async {
        let k = HostKernel::new("test");
        let calls = Arc::new(Mutex::new(Vec::new()));
        for topic in ["allocate", "release"] {
            let calls = calls.clone();
            k.events()
                .handle(
                    "provider",
                    topic,
                    Arc::new(move |_| {
                        calls.lock().unwrap().push(topic);
                        Box::pin(async { Ok(json!({})) })
                    }),
                    k.context().effects(),
                )
                .unwrap();
        }
        let batch = k.defer_lifecycle([ID].into_iter()).unwrap();
        batch
            .view()
            .run(async {
                k.mount_plugin(Arc::new(Probe::new("lease")), None, None)
                    .await
                    .unwrap();
            })
            .await;
        batch.rollback().await;
        assert_eq!(*calls.lock().unwrap(), vec!["allocate", "release"]);
        assert!(k.permissions().plugin_grants(ID).is_empty());
        k.dispose().await;
    });
}

async fn write_from_active_plugin(k: &HostKernel, tag: &str) -> RuntimeResult<serde_json::Value> {
    k.events()
        .request(EventEnvelope::new(
            "probe.write",
            "test",
            &PrincipalContext::system(),
            json!({"tag":tag}),
        ))
        .await
}

#[test]
fn blocked_replacement_freezes_only_the_observed_row_and_releases_on_rollback_or_commit() {
    block_on(async {
        for commit in [false, true] {
            let k = HostKernel::new("test");
            k.mount_plugin(Arc::new(Probe::new("old")), None, None)
                .await
                .unwrap();
            let settings = k.context().settings();
            settings
                .set_scoped_override(NS, SettingsScopeKey::Global, json!({"layer":"old"}))
                .unwrap();
            let other = "plugin:other";
            settings.register(
                SettingsNamespaceSpec {
                    namespace: other.into(),
                    title: "independent".into(),
                    description: String::new(),
                    json_schema: json!({"type":"object"}),
                    default_value: json!({}),
                    secret_fields: vec![],
                },
                k.context().effects(),
            );
            let next = Arc::new(Probe::new("old"));
            let (entered, mut paused) = oneshot::channel();
            let (resume, release) = oneshot::channel();
            *next.gate.lock().unwrap() = Some((entered, release));
            let mut attempt = Box::pin(async {
                let batch = k.defer_lifecycle([ID].into_iter()).unwrap();
                let snapshot = settings.snapshot_live(NS).unwrap().unwrap();
                batch
                    .view()
                    .run(async {
                        k.unload_plugin(ID, false).await.unwrap();
                        k.mount_plugin(next, None, None).await.unwrap();
                        // A new cell is writable in the private view.
                        settings.restore_live(&snapshot).unwrap();
                        settings
                            .update_checked(NS, json!({"tag":"new"}), Some(2))
                            .unwrap();
                    })
                    .await;
                if commit {
                    batch.commit().await;
                } else {
                    batch.rollback().await;
                }
            });
            assert!(futures::poll!(&mut attempt).is_pending());
            assert_eq!(paused.try_recv().unwrap(), Some(()));
            assert!(write_from_active_plugin(&k, "lost").await.is_err());
            assert!(settings
                .set_scoped_override(NS, SettingsScopeKey::Global, json!({}))
                .is_err());
            assert!(settings
                .remove_scoped_override(NS, &SettingsScopeKey::Global)
                .is_err());
            assert_eq!(settings.revision(NS), Some(2));
            assert_eq!(
                settings.list_scoped_overrides(NS)[0].1,
                json!({"layer":"old"})
            );
            settings.update(other, json!({"visible":true})).unwrap();
            observe(&k, "old").await;
            resume.send(()).unwrap();
            attempt.await;
            assert_eq!(
                settings.get_raw(NS).unwrap()["tag"],
                if commit { "new" } else { "old" }
            );
            assert_eq!(settings.get_raw(other).unwrap(), json!({"visible":true}));
            assert_eq!(
                write_from_active_plugin(&k, "after").await.unwrap(),
                if commit { 4 } else { 3 }
            );
            assert!(settings
                .remove_scoped_override(NS, &SettingsScopeKey::Global)
                .unwrap());
            k.dispose().await;
        }
    });
}

#[test]
fn approval_started_before_staging_cannot_publish_over_a_frozen_cell() {
    block_on(async {
        let k = HostKernel::new("test");
        k.mount_plugin(Arc::new(Probe::new("old")), None, None)
            .await
            .unwrap();
        let settings = k.context().settings();
        let pending = Arc::new(Mutex::new(None));
        let holder = pending.clone();
        let kernel = k.clone();
        let effects = EffectStack::new();
        settings
            .register_validator(NS, &effects, move |_| {
                // Start the draft between the write's initial read and commit.
                *holder.lock().unwrap() = Some(kernel.defer_lifecycle([ID].into_iter()).unwrap());
                Ok(())
            })
            .unwrap();
        assert!(settings.update(NS, json!({"tag":"late"})).is_err());
        drop(pending.lock().unwrap().take().unwrap());
        assert!(settings
            .set_scoped_override(NS, SettingsScopeKey::Global, json!({"tag":"late"}))
            .is_err());
        drop(pending.lock().unwrap().take().unwrap());
        effects.dispose().await;
        assert_eq!(settings.revision(NS), Some(1));
        assert!(settings.list_scoped_overrides(NS).is_empty());
        observe(&k, "old").await;
        k.dispose().await;
    });
}

async fn replace_parallel(k: &HostKernel, next: Arc<Probe>) {
    let change = k.defer_lifecycle([ID].into_iter()).unwrap();
    change.preserve_executions(ID).unwrap();
    change
        .view()
        .run(async {
            k.unload_plugin(ID, false).await.unwrap();
            k.mount_plugin(next, None, None).await.unwrap();
        })
        .await;
    change.commit().await;
}

#[test]
fn a_b_a_reactivation_keeps_each_execution_on_its_original_instance() {
    block_on(async {
        let k = HostKernel::new("test");
        let a = Arc::new(Probe::new("a"));
        let b = Arc::new(Probe::new("b"));
        k.mount_plugin(a.clone(), None, None).await.unwrap();
        let principal = PrincipalContext::system();
        let bind = || {
            k.events()
                .bind_execution(&ScopePath::Global, &principal)
                .unwrap()
        };
        let first = bind();
        let snapshot = first
            .run(async { k.events().request_snapshot(&principal) })
            .await;
        replace_parallel(&k, b.clone()).await;
        let second = bind();
        assert!(k.has_retired_executions(ID));
        assert_eq!(a.cleanup.load(Ordering::SeqCst), 0);
        assert!(
            first
                .run(async { k.routes().match_route(ID, "GET", "/a").is_some() })
                .await
        );
        assert!(
            first
                .run(async { k.ws_port().match_ws(ID, "/b").is_none() })
                .await
        );
        let read = || EventEnvelope::new("probe.read", "test", &principal, json!({}));
        // B did not request extra:a. An older execution cannot retain withdrawn grants.
        assert!(first.run(k.events().request(read())).await.is_err());
        replace_parallel(&k, Arc::new(Probe::new("a"))).await;
        assert_eq!(snapshot.request_to(ID, read()).await.unwrap()["tag"], "a");
        assert_eq!(b.cleanup.load(Ordering::SeqCst), 0);
        assert!(second.run(k.events().request(read())).await.is_err());
        drop(first);
        drop(second);
        assert_eq!(b.cleanup.load(Ordering::SeqCst), 1);
        assert_eq!(a.cleanup.load(Ordering::SeqCst), 0);
        drop(snapshot);
        assert_eq!(a.cleanup.load(Ordering::SeqCst), 1);
        assert!(!k.has_retired_executions(ID));
        observe(&k, "a").await;
        k.dispose().await;
    });
}

#[test]
fn response_stream_keeps_its_own_instance_and_honors_live_revocation() {
    use futures::StreamExt;
    block_on(async {
        let k = HostKernel::new("test");
        let old = Arc::new(Probe::new("stream"));
        k.mount_plugin(old.clone(), None, None).await.unwrap();
        let route = k.routes().match_route(ID, "GET", "/stream").unwrap();
        let response = (route.handler)(PluginHttpRequest {
            method: "GET".into(),
            plugin_id: ID.into(),
            relative_path: "/stream".into(),
            full_path: "/api/v1/p/probe/stream".into(),
            path_params: Default::default(),
            query: Default::default(),
            headers: Default::default(),
            body: vec![],
            principal: PrincipalContext::system(),
            trace_id: String::new(),
        })
        .await;
        let PluginHttpBody::Stream(mut stream) = response.body else {
            panic!("expected stream")
        };
        replace_parallel(&k, Arc::new(Probe::new("new"))).await;
        assert!(k.has_retired_executions(ID));
        assert_eq!(stream.next().await.unwrap().unwrap(), b"stream");
        k.permissions().revoke_plugin_grants(ID);
        assert!(stream.next().await.unwrap().is_err());
        assert!(stream.next().await.is_none());
        drop(stream);
        assert_eq!(old.cleanup.load(Ordering::SeqCst), 1);
        k.dispose().await;
    });
}

#[test]
fn private_parallel_candidate_cannot_publish_or_mutate_until_committed() {
    struct Candidate(Arc<Mutex<Option<ScopedHostApi>>>);
    #[async_trait]
    impl ZeroPrivilegePlugin for Candidate {
        fn manifest(&self) -> PluginManifestV2 {
            let mut m =
                PluginManifestV2::new(ID, "draft", "1.0.0", PluginRuntimeKind::NativeModule);
            m.schema_version = "2.1".into();
            m.runtime.parallel = true;
            m.permissions.required = vec!["event:*".into(), "storage:kv:self".into()];
            m
        }

        async fn activate(&self, api: &ScopedHostApi) -> RuntimeResult<()> {
            api.events_handle(
                "probe.show",
                Arc::new(|_| Box::pin(async { Ok(json!(true)) })),
            )?;
            *self.0.lock().unwrap() = Some(api.clone());
            Ok(())
        }
    }

    block_on(async {
        let k = HostKernel::new("test");
        let cached = Arc::new(Mutex::new(None));
        let change = k.defer_lifecycle([ID].into_iter()).unwrap();
        let api = change
            .view()
            .run(async {
                k.mount_plugin(Arc::new(Candidate(cached.clone())), None, None)
                    .await
                    .unwrap();
                let api = cached.lock().unwrap().take().unwrap();
                assert!(api
                    .events_publish(&PrincipalContext::system(), "probe.notify", json!({}))
                    .await
                    .is_err());
                assert!(api.storage_set("default", "data", json!(42)).await.is_err());
                assert!(api
                    .events_request(&PrincipalContext::system(), "probe.show", json!({}))
                    .await
                    .is_err());
                api
            })
            .await;
        assert!(!k.events().has_handler("probe.show"));
        change.commit().await;
        assert_eq!(api.storage_get("default", "data").await.unwrap(), None);
        api.storage_set("default", "data", json!(10)).await.unwrap();
        assert_eq!(
            api.events_request(&PrincipalContext::system(), "probe.show", json!({}))
                .await
                .unwrap(),
            true
        );
        k.dispose().await;
    });
}

#[test]
fn manager_inside_a_tenant_turn_announces_publication_in_the_host_scope() {
    block_on(async {
        let k = HostKernel::new("test");
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        k.events().subscribe(
            "observer",
            "host.plugin.activated",
            "*",
            Arc::new(move |event| {
                assert_eq!(event.tenant_id, "*");
                count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {})
            }),
            k.context().effects(),
        );
        let principal = PrincipalContext::system();
        let task = k
            .events()
            .bind_execution(&ScopePath::Global, &principal)
            .unwrap();
        task.run(async {
            k.mount_plugin(Arc::new(Probe::new("first")), None, None)
                .await
                .unwrap();
            replace_parallel(&k, Arc::new(Probe::new("new"))).await;
        })
        .await;
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        k.dispose().await;
    });
}
