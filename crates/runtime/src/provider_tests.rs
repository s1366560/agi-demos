//! Resolve a provider by its actual event registration, including during drain.
use super::*;
use std::sync::OnceLock;

const REQUESTER: &str = "demo.client";
const PROVIDER: &str = "other.model";
const TOPIC: &str = "model.generate";
const CAP: &str = "capability:model";
const GRANT: &str = "other.model:generate";

struct Model(bool);

#[async_trait]
impl ZeroPrivilegePlugin for Model {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            PROVIDER,
            "Other model",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        if self.0 {
            m.provides.push(CAP.into());
            m.provides.push("capability:other".into());
        }
        m.permissions.required.push(format!("event:handle:{TOPIC}"));
        m.events
            .handles
            .push(serde_json::from_value(json!({"topic":TOPIC})).unwrap());
        m.permissions
            .declares
            .push(serde_json::from_value(json!({"id":GRANT})).unwrap());
        m
    }

    async fn activate(&self, api: &ScopedHostApi) -> RuntimeResult<()> {
        api.events_handle(TOPIC, Arc::new(|_| Box::pin(async { Ok(json!("ok")) })))
    }
}

#[test]
fn capability_bound_requests_require_the_original_caller_and_exact_provider() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        let client = Arc::new(Client::default());
        kernel
            .mount_plugin(client.clone(), None, None)
            .await
            .unwrap();
        let host = client.0.get().unwrap();
        let principal = PrincipalContext::local_desktop();
        let request = || {
            host.events_request_capability_bound(
                &principal,
                CAP,
                TOPIC,
                json!({"source_instance":"fake"}),
            )
        };
        kernel
            .mount_plugin(Arc::new(Model(false)), None, None)
            .await
            .unwrap();
        let task = host.bind_execution(&principal).unwrap();
        assert!(task.run(request()).await.is_err(), "missing capability");
        kernel.unload_plugin(PROVIDER, false).await.unwrap();
        kernel
            .mount_plugin(Arc::new(Model(true)), None, None)
            .await
            .unwrap();
        assert!(request().await.is_err(), "missing execution");
        let task = host.bind_execution(&principal).unwrap();
        let expected = host.execution_activation(PROVIDER).unwrap().to_string();
        assert_eq!(task.run(request()).await.unwrap(), (expected, json!("ok")));
        task.run(async {
            let mut incompatible = host.clone();
            incompatible.manifest.dependencies[0].version_range = Some("^2.0.0".into());
            assert!(incompatible
                .events_request_capability_bound(&principal, CAP, TOPIC, json!({}),)
                .await
                .is_err());
            for (capability, topic) in [
                ("capability:other", TOPIC),
                (CAP, "model.*"),
                (CAP, "host.service.private"),
            ] {
                assert!(host
                    .events_request_capability_bound(&principal, capability, topic, json!({}),)
                    .await
                    .is_err());
            }
            let impostor = PrincipalContext::system();
            assert!(host
                .events_request_capability_bound(&impostor, CAP, TOPIC, json!({}),)
                .await
                .is_err());
            let guard = task
                .register_callback(
                    PROVIDER,
                    TOPIC,
                    Arc::new(|_| panic!("private callback must never replace a scoped handler")),
                )
                .unwrap();
            assert!(request().await.is_err());
            drop(guard);
            assert!(request().await.is_ok());
            kernel.permissions().revoke_plugin_grants(PROVIDER);
            assert!(request().await.is_err());
            kernel
                .permissions()
                .set_plugin_grants(PROVIDER, [format!("event:handle:{TOPIC}")]);
            assert!(request().await.is_ok());
            kernel.permissions().revoke_plugin_grants(REQUESTER);
            assert!(request().await.is_err());
        })
        .await;
    });
}

#[test]
fn capability_bound_request_retains_the_admitted_activation_and_rejects_tenant_shadows() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        let client = Arc::new(Client::default());
        kernel
            .mount_plugin(Arc::new(Model(true)), None, None)
            .await
            .unwrap();
        kernel
            .mount_plugin(client.clone(), None, None)
            .await
            .unwrap();
        let host = client.0.get().unwrap();
        let principal = PrincipalContext::local_desktop();
        let request = || host.events_request_capability_bound(&principal, CAP, TOPIC, json!({}));
        let old = host.bind_execution(&principal).unwrap();
        let source = old.run(request()).await.unwrap().0;
        let draft = kernel.defer_lifecycle([PROVIDER].into_iter()).unwrap();
        draft.preserve_executions(PROVIDER).unwrap();
        draft
            .view()
            .run(async {
                kernel.unload_plugin(PROVIDER, false).await.unwrap();
                kernel
                    .mount_plugin(Arc::new(Model(true)), None, None)
                    .await
                    .unwrap();
            })
            .await;
        draft.commit().await;
        let new = host.bind_execution(&principal).unwrap();
        assert_ne!(new.run(request()).await.unwrap().0, source);
        assert_eq!(old.run(request()).await.unwrap().0, source);

        kernel
            .events()
            .handle_in(
                &crate::ScopePath::for_tenant(&principal.tenant_id),
                PROVIDER,
                "model.*",
                Arc::new(|_| panic!("a shadowing handler has no provider authority")),
                kernel.context().effects(),
            )
            .unwrap();
        assert!(new.run(request()).await.is_err());
    });
}

#[derive(Default)]
struct Client(OnceLock<ScopedHostApi>);

#[async_trait]
impl ZeroPrivilegePlugin for Client {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            REQUESTER,
            "Client",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions
            .required
            .push(format!("event:request:{TOPIC}"));
        m.dependencies
            .push(serde_json::from_value(json!({"target":CAP,"optional":true})).unwrap());
        m
    }

    async fn activate(&self, api: &ScopedHostApi) -> RuntimeResult<()> {
        self.0.get_or_init(|| api.clone());
        Ok(())
    }
}

#[test]
fn retained_requester_requires_live_provider_and_original_request_grant() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        let client = Arc::new(Client::default());
        kernel
            .mount_plugin(client.clone(), None, None)
            .await
            .unwrap();
        let host = client.0.get().unwrap();
        let principal = PrincipalContext::local_desktop();
        let select = || host.request_provider(&principal.tenant_id, CAP, TOPIC);
        kernel
            .mount_plugin(Arc::new(Model(false)), None, None)
            .await
            .unwrap();
        assert!(select().is_err(), "topic alone is insufficient");
        kernel.unload_plugin(PROVIDER, false).await.unwrap();
        kernel
            .mount_plugin(Arc::new(Model(true)), None, None)
            .await
            .unwrap();
        assert_eq!(select().unwrap(), PROVIDER);
        assert!(host
            .request_provider(&principal.tenant_id, "capability:other", TOPIC)
            .is_err());
        let task = host.bind_execution(&principal).unwrap();
        let draft = kernel.defer_lifecycle([REQUESTER].into_iter()).unwrap();
        draft.preserve_executions(REQUESTER).unwrap();
        draft
            .view()
            .run(async {
                kernel.unload_plugin(REQUESTER, false).await.unwrap();
                kernel
                    .mount_plugin(Arc::new(Client::default()), None, None)
                    .await
                    .unwrap();
            })
            .await;
        draft.commit().await;
        let check = || host.check_provider_permission(&principal, PROVIDER, GRANT, TOPIC);
        assert!(check().is_err());
        task.run(async {
            check().unwrap();
            assert!(host
                .check_provider_permission(&principal, PROVIDER, "unrelated:use", TOPIC)
                .is_err());
            let response = host
                .events_request_to(&principal, &select().unwrap(), TOPIC, json!({}))
                .await
                .unwrap();
            assert_eq!(response, "ok");
            kernel.permissions().revoke_plugin_grants(PROVIDER);
            assert!(
                check().is_err(),
                "revoked provider should stop an ongoing renewal"
            );
            kernel
                .permissions()
                .set_plugin_grants(PROVIDER, [format!("event:handle:{TOPIC}")]);
            check().unwrap();
            kernel.permissions().revoke_plugin_grants(REQUESTER);
            assert!(check().is_err());
        })
        .await;
    });
}

#[test]
fn adapters_are_lazy_contract_checked_and_shared_across_revisions() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Adapter(PluginManifestV2);
    impl crate::PluginFactory for Adapter {
        fn manifest(&self) -> PluginManifestV2 {
            self.0.clone()
        }
        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            unreachable!()
        }
    }
    let kernel = HostKernel::new("desktop");
    let mut guest =
        PluginManifestV2::new(PROVIDER, "model", "1.0.0", PluginRuntimeKind::WasmModule);
    guest
        .permissions
        .required
        .push("event:request:host.service.model".into());
    let mounts = Arc::new(AtomicUsize::new(0));
    let counter = mounts.clone();
    let template = guest.clone();
    kernel
        .register_guest_adapter(guest.clone(), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Arc::new(Adapter(template))
        })
        .unwrap();
    assert!(kernel
        .register_guest_adapter(guest.clone(), || unreachable!())
        .is_err());
    assert_eq!(kernel.guest_service_contracts().len(), 1);
    kernel.preflight_guest_service(&guest).unwrap();
    let mut forged = guest.clone();
    forged.id = REQUESTER.into();
    assert!(kernel.preflight_guest_service(&forged).is_err());
    kernel.effective_settings(&forged);
    assert_eq!(mounts.load(Ordering::SeqCst), 0);
    std::thread::scope(|s| {
        for i in 1..=8 {
            let mut revision = guest.clone();
            revision.version = format!("1.0.{i}");
            let host = &kernel;
            s.spawn(move || {
                host.effective_settings(&revision);
            });
        }
    });
    assert_eq!(mounts.load(Ordering::SeqCst), 1);
}

#[test]
fn only_an_explicit_older_parallel_contract_can_drop_a_route_grant() {
    struct Adapter(PluginManifestV2);
    impl crate::PluginFactory for Adapter {
        fn manifest(&self) -> PluginManifestV2 {
            self.0.clone()
        }
        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            unreachable!()
        }
        fn legacy_guest_contract(&self, _: &str, version: &str) -> Option<PluginManifestV2> {
            let mut prior = self.manifest();
            prior.permissions.required.pop()?;
            if version != "0.2.4" {
                prior.version = version.to_owned();
            }
            prior.runtime.parallel = version != "0.2.3";
            Some(prior)
        }
    }
    let host = HostKernel::new("desktop");
    let mut contract =
        PluginManifestV2::new(PROVIDER, "model", "0.3.1", PluginRuntimeKind::WasmModule);
    contract.runtime.parallel = true;
    contract.permissions.required.extend([
        "event:request:host.service.model".into(),
        "route:register:/resume".into(),
    ]);
    let template = contract.clone();
    host.register_guest_adapter(contract.clone(), move || Arc::new(Adapter(template)))
        .unwrap();
    contract.permissions.required.pop();
    for invalid in ["0.2.3", "0.2.4", "0.3.1", "0.3.10", "bad"] {
        contract.version = invalid.into();
        assert!(
            host.preflight_guest_service(&contract).is_err(),
            "{invalid}"
        );
    }
    contract.version = "0.3.0-local.1".into();
    host.preflight_guest_service(&contract).unwrap();
    contract.permissions.required.push("sandbox:exec".into());
    assert!(host.preflight_guest_service(&contract).is_err());
}
