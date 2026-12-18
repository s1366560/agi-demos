use std::sync::{Arc, Mutex};

use agistack_runtime::*;
use async_trait::async_trait;
use futures::executor::block_on;
use serde_json::{json, Value};

#[derive(Default)]
struct Probe(Mutex<Option<ScopedHostApi>>);

#[async_trait]
impl ZeroPrivilegePlugin for Probe {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m =
            PluginManifestV2::new("probe", "Probe", "1.0.0", PluginRuntimeKind::NativeModule);
        m.permissions.required = vec!["event:*".into(), "storage:kv:self".into()];
        m.schema_version = "2.1".into();
        m.events.publishes.push(EventPublishSpec {
            client_visible: false,
            mode: Some(DispatchMode::Parallel),
            topic: "probe.changed".into(),
            description: String::new(),
            payload_schema: None,
        });
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let reply = host.settings_get();
        host.events_handle(
            "probe.read",
            Arc::new(move |_| {
                let reply = reply.clone();
                Box::pin(async move { Ok(reply) })
            }),
        )?;
        *self.0.lock().unwrap() = Some(host.clone());
        Ok(())
    }
}

async fn install(kernel: &HostKernel, label: &str) -> ScopedHostApi {
    let plugin = Arc::new(Probe::default());
    kernel
        .mount_plugin(plugin.clone(), Some(json!({"value":label})), None)
        .await
        .unwrap();
    let host = plugin.0.lock().unwrap().take().unwrap();
    assert_eq!(host.scope(), kernel.scope());
    host
}

#[test]
fn child_scopes_shadow_only_their_own_path_and_dispose_recursively() {
    block_on(async {
        let agent = ScopePath::Session {
            tenant_id: "a".into(),
            workspace_id: "w".into(),
            session_id: "chat".into(),
            agent_id: Some("sub".into()),
        };
        let root = HostKernel::new("desktop");
        let mut kernels = vec![root.clone()];
        let mut hosts = vec![install(&root, "global").await];
        for (idx, path) in agent.ancestors().into_iter().rev().skip(1).enumerate() {
            let parent = kernels.last().unwrap();
            let child = parent.open_scope(path.clone()).await.unwrap();
            assert!(parent.open_scope(path).await.is_err());
            hosts.push(install(&child, &idx.to_string()).await);
            kernels.push(child);
        }
        let a = PrincipalContext::anonymous("a");
        let b = PrincipalContext::anonymous("b");
        let sub = hosts.last().unwrap();
        assert_eq!(
            sub.events_request_to(&a, "probe", "probe.read", json!({}))
                .await
                .unwrap()["value"],
            "3"
        );
        assert!(sub
            .events_request(&b, "probe.read", Value::Null)
            .await
            .is_err());
        assert!(sub.storage_set("b", "key", json!(1)).await.is_err());
        assert_eq!(
            hosts[0]
                .events_request(&b, "probe.read", Value::Null)
                .await
                .unwrap()["value"],
            "global"
        );
        assert_eq!(
            root.context()
                .settings()
                .resolve_in("plugin:probe", &agent)
                .unwrap()["value"],
            "3"
        );
        kernels[4].unload_plugin("probe", false).await.unwrap();
        let read = || {
            root.events().request_in(
                &agent,
                EventEnvelope::new("probe.read", "caller", &a, Value::Null),
            )
        };
        assert_eq!(read().await.unwrap()["value"], "2");
        assert!(sub
            .events_request(&a, "probe.read", Value::Null)
            .await
            .is_err());
        assert!(sub.settings_update(json!({})).is_err());
        kernels[2].dispose().await;
        assert_eq!(read().await.unwrap()["value"], "0");
        assert_eq!(
            root.context()
                .settings()
                .resolve_in("plugin:probe", &agent)
                .unwrap()["value"],
            "0"
        );
        assert!(kernels[3]
            .mount_plugin(Arc::new(Probe::default()), None, None)
            .await
            .is_err());
        let replacement = kernels[1]
            .open_scope(agent.ancestors()[2].clone())
            .await
            .unwrap();
        let _api = install(&replacement, "replacement").await;
        assert_eq!(read().await.unwrap()["value"], "replacement");
        root.dispose().await;
        assert!(read().await.is_err());
    });
}

#[test]
fn failed_duplicate_mount_does_not_change_live_grants_and_revocation_blocks_delivery() {
    block_on(async {
        let kernel = HostKernel::new("cloud");
        let api = install(&kernel, "live").await;
        assert!(kernel
            .mount_plugin(Arc::new(Probe::default()), None, Some(vec![]))
            .await
            .is_err());
        let principal = PrincipalContext::anonymous("a");
        assert!(api
            .events_request(&principal, "probe.read", Value::Null)
            .await
            .is_ok());
        assert_eq!(
            api.events_publish(&principal, "probe.changed", Value::Null)
                .await
                .unwrap(),
            0
        );
        assert!(api
            .events_serial(&principal, "probe.changed", Value::Null)
            .await
            .is_err());
        api.events_intercept(
            "probe.strict",
            0,
            Arc::new(|_, _| Box::pin(async { Ok(json!("dropped")) })),
        )
        .unwrap();
        assert!(api
            .events_run_intercept(
                &principal,
                "probe.strict",
                Value::Null,
                Arc::new(|_| Box::pin(async { Ok(Value::Null) }))
            )
            .await
            .is_err());
        kernel.permissions().revoke_plugin_grants("probe");
        let env = EventEnvelope::new("probe.read", "caller", &principal, Value::Null);
        assert!(kernel.events().request(env).await.is_err());
        kernel.dispose().await;
    });
}

#[test]
fn padded_tenant_ids_resolve_without_upgrading_padded_broadcast() {
    block_on(async {
        let root = HostKernel::new("cloud");
        let tenant = root
            .open_scope(ScopePath::for_tenant("tenant"))
            .await
            .unwrap();
        install(&tenant, "local").await;
        let read = |id: &str| {
            root.events().request(EventEnvelope::new(
                "probe.read",
                "caller",
                &PrincipalContext::anonymous(id),
                Value::Null,
            ))
        };
        assert_eq!(read(" tenant ").await.unwrap()["value"], "local");
        assert!(read(" * ").await.is_err());
        assert!(read("  ").await.is_err());
        root.dispose().await;
    });
}

#[test]
fn disposal_only_runs_prebound_requests_with_current_grants_and_original_provider() {
    block_on(async {
        let root = HostKernel::new("cloud");
        let tenant = root.open_scope(ScopePath::for_tenant("a")).await.unwrap();
        let principal = PrincipalContext::anonymous("a");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let listen = |topic: &'static str| {
            let calls = calls.clone();
            root.events()
                .handle_in(
                    tenant.scope(),
                    "provider",
                    topic,
                    Arc::new(move |env| {
                        assert_eq!(env.source_plugin, "probe");
                        assert_eq!(env.tenant_id, "a");
                        calls.lock().unwrap().push((topic, env.payload));
                        Box::pin(async move {
                            if topic == "reject" {
                                Err(RuntimeError::Other("already taken".into()))
                            } else {
                                Ok(Value::Null)
                            }
                        })
                    }),
                    tenant.context().effects(),
                )
                .unwrap();
        };
        for topic in ["open", "close", "reject"] {
            listen(topic);
        }
        let api = install(&tenant, "client").await;
        let other = PrincipalContext::anonymous("b");
        assert!(api
            .events_request_with_cleanup(&other, "open", Value::Null, "close", Value::Null)
            .await
            .is_err());
        tenant
            .permissions()
            .set_plugin_grants("probe", vec!["event:request:open".into()]);
        assert!(api
            .events_request_with_cleanup(&principal, "open", Value::Null, "close", Value::Null)
            .await
            .is_err());
        assert!(calls.lock().unwrap().is_empty());

        tenant
            .permissions()
            .set_plugin_grants("probe", vec!["event:request:*".into()]);
        api.events_request_with_cleanup(&principal, "open", json!(1), "close", json!(1))
            .await
            .unwrap();
        assert!(api
            .events_request_with_cleanup(&principal, "reject", json!(2), "close", json!(2))
            .await
            .is_err());
        let stale = api.clone();
        let caller = principal.clone();
        api.on_dispose_async(move || async move {
            assert!(stale
                .events_request(&caller, "close", json!(3))
                .await
                .is_err());
            assert!(stale
                .events_request_with_cleanup(&caller, "open", json!(3), "close", json!(3))
                .await
                .is_err());
        });
        tenant.unload_plugin("probe", false).await.unwrap();
        assert_eq!(
            *calls.lock().unwrap(),
            [
                ("open", json!(1)),
                ("reject", json!(2)),
                ("close", json!(1))
            ]
        );

        for revoked in [true, false] {
            let api = install(&tenant, "client").await;
            api.events_request_with_cleanup(&principal, "open", json!(4), "close", json!(4))
                .await
                .unwrap();
            if revoked {
                tenant.permissions().revoke_plugin_grants("probe");
            } else {
                assert!(root
                    .events()
                    .unregister_handler_in(tenant.scope(), "provider", "close"));
                listen("close");
            }
            tenant.unload_plugin("probe", false).await.unwrap();
        }
        root.dispose().await;
        assert_eq!(
            calls.lock().unwrap()[3..],
            [("open", json!(4)), ("open", json!(4))]
        );
    });
}

#[test]
fn settings_edits_validate_compare_and_publish_only_committed_values() {
    block_on(async {
        let kernel = HostKernel::new("desktop");
        let api = install(&kernel, "initial").await;
        let changes = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&changes);
        api.on_settings_update(move |old, new| {
            observed
                .lock()
                .unwrap()
                .push((old["value"].clone(), new["value"].clone()));
        });
        api.register_settings_validator(|value| {
            if value["value"] == "invalid" {
                Err("invalid".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert!(api
            .settings_edit(|v| v["value"] = json!("invalid"))
            .is_err());
        assert!(api
            .settings_edit(|v| {
                api.settings_update(json!({"value":"concurrent"})).unwrap();
                v["value"] = json!("stale");
            })
            .is_err());
        api.settings_edit(|v| v["value"] = json!("approved"))
            .unwrap();
        assert_eq!(
            *changes.lock().unwrap(),
            [
                (json!("initial"), json!("concurrent")),
                (json!("concurrent"), json!("approved")),
            ]
        );
        kernel.dispose().await;
    });
}

#[test]
fn stale_handle_cannot_resolve_or_update_settings_after_replacement() {
    block_on(async {
        let kernel = HostKernel::new("desktop");
        let prior = install(&kernel, "previous").await;
        let reader = prior.settings_cell();
        assert_eq!(reader.get()["value"], "previous");
        assert_eq!(
            prior.settings_update(json!({"value":"approved"})).unwrap(),
            2
        );
        assert_eq!(reader.get()["value"], "approved");
        let batch = kernel.defer_lifecycle(["probe"].into_iter()).unwrap();
        assert!(prior.settings_update(json!({"value":"denied"})).is_err());
        assert_eq!(reader.get()["value"], "approved");
        batch.rollback().await;
        kernel.unload_plugin("probe", false).await.unwrap();
        let current = install(&kernel, "current").await;
        let lookup = SettingsLookupContext::default();
        assert_eq!(prior.settings_resolve(&lookup), Value::Null);
        assert!(prior.settings_update(json!({"value":"stale"})).is_err());
        assert!(prior
            .register_settings_validator(|_| Err("stale".into()))
            .is_err());
        assert!(prior
            .settings_edit(|_| panic!("stale edit invoked"))
            .is_err());
        assert_eq!(current.settings_resolve(&lookup)["value"], "current");
        assert_eq!(reader.get()["value"], "approved");
        kernel.dispose().await;
    });
}

#[test]
fn host_configuration_keys_are_denied_before_secret_port_dispatch() {
    block_on(async {
        let kernel = HostKernel::new("desktop");
        let host = install(&kernel, "old").await;
        kernel
            .permissions()
            .set_plugin_grants("probe", ["secret:self".to_string()]);
        // Even without a vault attached the denial is a capability decision.
        for key in [
            "__host_cfg__.api_key",
            "__host_cfg_undo_abc",
            "__host_cfg_remove",
        ] {
            for result in [
                host.secret_get("default", key).await.map(|_| ()),
                host.secret_set("default", key, "test-marker").await,
                host.secret_delete("default", key).await.map(|_| ()),
            ] {
                assert!(matches!(result, Err(RuntimeError::PermissionDenied { .. })));
            }
        }
        let audit = kernel.permissions().audit_log(64);
        let denials: Vec<_> = audit
            .iter()
            .filter(|record| {
                record.plugin_id == "probe" && record.capability == "secret:self" && !record.allowed
            })
            .collect();
        assert_eq!(denials.len(), 9);
        assert!(denials
            .iter()
            .all(|record| !record.reason.contains("__host_cfg")
                && !record.reason.contains("test-marker")));
        assert!(matches!(
            host.secret_get("default", "provider.openai.api_key").await,
            Err(RuntimeError::Other(_))
        ));
        kernel.dispose().await;
    });
}

#[test]
fn lifecycle_callbacks_retain_the_desktop_tenant_without_relaxing_broadcasts() {
    block_on(async {
        for (profile, expected) in [("desktop", "default"), ("cloud", "*"), ("test", "*")] {
            let kernel = HostKernel::new(profile);
            let calls = Arc::new(Mutex::new(Vec::new()));
            let captured = calls.clone();
            let bus = kernel.events().clone();
            kernel.events().subscribe(
                "observer",
                "host.plugin.*",
                "*",
                Arc::new(move |event| {
                    let captured = captured.clone();
                    let bus = bus.clone();
                    Box::pin(async move {
                        let bind =
                            |principal| bus.bind_execution(&ScopePath::Global, &principal).is_ok();
                        captured.lock().unwrap().push((
                            event.tenant_id,
                            bind(PrincipalContext::system()),
                            bind(PrincipalContext::anonymous("foreign")),
                        ));
                    })
                }),
                kernel.context().effects(),
            );
            install(&kernel, "first").await;
            kernel.unload_plugin("probe", false).await.unwrap();
            assert_eq!(
                *calls.lock().unwrap(),
                vec![(expected.to_string(), profile == "desktop", false); 2]
            );
            kernel.dispose().await;
        }
    });
}
