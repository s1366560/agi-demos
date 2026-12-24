use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::executor::block_on;

use crate::context::{RuntimeError, RuntimeResult};
use crate::host_api::HostKernel;
use crate::manifest::{PluginManifestV2, PluginRuntimeKind};
use crate::scoped_api::service::GuestServiceGate;
use crate::scoped_api::ScopedHostApi;
use crate::security::PrincipalContext;
use crate::{PluginFactory, ZeroPrivilegePlugin};

#[derive(Debug)]
struct DummyRealtimeHandle(&'static str);

struct CapturePlugin {
    manifest: PluginManifestV2,
    api: Arc<Mutex<Option<ScopedHostApi>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for CapturePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        *self.api.lock().unwrap() = Some(host.clone());
        Ok(())
    }
}

async fn mount_capture(
    kernel: &HostKernel,
    id: &str,
    version: &str,
    caps: &[&str],
) -> ScopedHostApi {
    let mut manifest = PluginManifestV2::new(id, id, version, PluginRuntimeKind::NativeModule);
    manifest.permissions.required = caps.iter().map(|s| (*s).to_string()).collect();
    let api = Arc::new(Mutex::new(None));
    kernel
        .mount_plugin(
            Arc::new(CapturePlugin {
                manifest,
                api: Arc::clone(&api),
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let out = api.lock().unwrap().clone().unwrap();
    out
}

struct ParallelRouterService {
    manifest: PluginManifestV2,
    captured: Arc<Mutex<Vec<ScopedHostApi>>>,
}

impl PluginFactory for ParallelRouterService {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(ParallelRouterActivation {
            manifest: self.manifest.clone(),
            captured: Arc::clone(&self.captured),
        })
    }
}

struct ParallelRouterActivation {
    manifest: PluginManifestV2,
    captured: Arc<Mutex<Vec<ScopedHostApi>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for ParallelRouterActivation {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.captured.lock().unwrap().push(host.clone());
        Ok(())
    }
}

struct ParallelGate;

#[async_trait]
impl GuestServiceGate for ParallelGate {
    async fn select(&self, _: PrincipalContext, operation: &str) -> RuntimeResult<String> {
        assert_eq!(operation, "event:request:host.service.rt-router");
        Ok("rt-router".into())
    }
}

struct ParallelGuest {
    manifest: PluginManifestV2,
}

#[async_trait]
impl ZeroPrivilegePlugin for ParallelGuest {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.activate_guest_service(Arc::new(ParallelGate)).await
    }
}

fn parallel_router_manifest(version: &str) -> PluginManifestV2 {
    let mut m = PluginManifestV2::new(
        "demo.rt.router",
        "Realtime Router",
        version,
        PluginRuntimeKind::WasmModule,
    );
    m.schema_version = "2.1".into();
    m.runtime.parallel = true;
    m.runtime.entry = Some("backend/plugin.wasm".into());
    m.permissions.required = vec![
        "llm:bind".into(),
        "event:request:host.service.rt-router".into(),
    ];
    m
}

#[test]
fn realtime_model_unbind_enforces_capability_disposal_and_non_owner_isolation() {
    block_on(async {
        let kernel = HostKernel::new("desktop");
        let binder_a = mount_capture(&kernel, "demo.rt.a", "1.0.0", &["llm:bind"]).await;
        let binder_b = mount_capture(&kernel, "demo.rt.b", "1.0.0", &["llm:bind"]).await;
        let no_bind = mount_capture(&kernel, "demo.rt.nobind", "1.0.0", &[]).await;

        binder_a
            .realtime_model_bind(
                "openai",
                "gpt-realtime",
                None,
                Arc::new(DummyRealtimeHandle("a")),
            )
            .unwrap();

        // Missing llm:bind fails closed.
        let denied = no_bind.realtime_model_unbind();
        assert!(
            matches!(denied, Err(RuntimeError::PermissionDenied { ref capability, .. }) if capability == "llm:bind"),
            "expected PermissionDenied for llm:bind, got {denied:?}"
        );

        // Another plugin with llm:bind cannot clear binder_a's binding.
        binder_b.realtime_model_unbind().unwrap();
        assert_eq!(
            kernel
                .active_realtime_model_metadata()
                .unwrap()
                .owner_plugin,
            "demo.rt.a"
        );

        // Unloading binder_a clears its binding and prevents post-dispose unbind calls.
        kernel.unload_plugin("demo.rt.a", false).await.unwrap();
        assert!(kernel.active_realtime_model_metadata().is_none());
        let disposed_err = binder_a.realtime_model_unbind();
        assert!(
            matches!(disposed_err, Err(RuntimeError::Other(ref msg)) if msg.contains("dispos")),
            "expected disposed error, got {disposed_err:?}"
        );
    });
}

#[test]
fn realtime_model_parallel_candidate_isolation_rollback_and_draining_v1_cannot_clear_v2() {
    block_on(async {
        let kernel = HostKernel::new("desktop");
        let consumer = mount_capture(&kernel, "demo.rt.consumer", "1.0.0", &["llm:realtime"]).await;

        let captured = Arc::new(Mutex::new(Vec::<ScopedHostApi>::new()));
        let contract = parallel_router_manifest("1.0.0");
        let factory: Arc<dyn PluginFactory> = Arc::new(ParallelRouterService {
            manifest: contract.clone(),
            captured: Arc::clone(&captured),
        });
        kernel
            .register_guest_adapter(contract, move || Arc::clone(&factory))
            .unwrap();

        // Mount V1 and bind realtime model.
        kernel
            .mount_plugin(
                Arc::new(ParallelGuest {
                    manifest: parallel_router_manifest("1.0.0"),
                }),
                None,
                None,
            )
            .await
            .unwrap();
        let v1 = captured.lock().unwrap().last().unwrap().clone();
        v1.realtime_model_bind(
            "google",
            "gemini-v1",
            None,
            Arc::new(DummyRealtimeHandle("v1")),
        )
        .unwrap();

        // 1. Parallel candidate draft bind/unbind stays isolated and rolls back cleanly.
        let rollback_batch = kernel
            .defer_lifecycle(["demo.rt.router"].into_iter())
            .unwrap();
        let rollback_view = rollback_batch.view();
        rollback_view
            .run(kernel.unload_plugin("demo.rt.router", false))
            .await
            .unwrap();
        let candidate_rb = rollback_view
            .run(async {
                kernel
                    .mount_plugin(
                        Arc::new(ParallelGuest {
                            manifest: parallel_router_manifest("1.1.0"),
                        }),
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                let api = captured.lock().unwrap().last().unwrap().clone();
                api.realtime_model_bind(
                    "openai",
                    "gpt-candidate",
                    None,
                    Arc::new(DummyRealtimeHandle("cand")),
                )
                .unwrap();
                api.realtime_model_unbind().unwrap();
                api
            })
            .await;
        // Outside the draft view, unpublished candidate cannot mutate and V1's live binding is intact.
        assert!(candidate_rb.realtime_model_unbind().is_err());
        assert_eq!(
            kernel.active_realtime_model_metadata().unwrap().model,
            "gemini-v1"
        );
        rollback_batch.rollback().await;
        assert_eq!(
            kernel.active_realtime_model_metadata().unwrap().model,
            "gemini-v1"
        );

        // 2. Live cutover to V2 while V1 retains a preserved execution (draining).
        let caller = PrincipalContext::local_desktop();
        let admission = kernel
            .events()
            .bind_execution(kernel.scope(), &caller)
            .unwrap();
        let upgrade = kernel
            .defer_lifecycle(["demo.rt.router"].into_iter())
            .unwrap();
        upgrade.preserve_executions("demo.rt.router").unwrap();
        let view = upgrade.view();
        view.run(kernel.unload_plugin("demo.rt.router", false))
            .await
            .unwrap();
        let v2 = view
            .run(async {
                kernel
                    .mount_plugin(
                        Arc::new(ParallelGuest {
                            manifest: parallel_router_manifest("2.0.0"),
                        }),
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                let api = captured.lock().unwrap().last().unwrap().clone();
                api.realtime_model_bind(
                    "openai",
                    "gpt-v2",
                    None,
                    Arc::new(DummyRealtimeHandle("v2")),
                )
                .unwrap();
                api
            })
            .await;
        upgrade.commit().await;

        assert_eq!(
            kernel.active_realtime_model_metadata().unwrap().model,
            "gpt-v2"
        );
        assert!(v2.generation() > v1.generation());

        // Draining V1 (even inside its preserved execution) MUST NOT clear or overwrite V2!
        assert!(
            admission.select(|| v1.realtime_model_unbind()).is_err(),
            "draining V1 must be rejected on realtime_model_unbind"
        );
        assert!(
            admission
                .select(|| v1.realtime_model_bind(
                    "google",
                    "stale-v1",
                    None,
                    Arc::new(DummyRealtimeHandle("stale")),
                ))
                .is_err(),
            "draining V1 must be rejected on realtime_model_bind"
        );

        // Dropping V1's preserved execution disposes V1, which MUST NOT wipe V2's live binding.
        drop(admission);
        let (meta, handle) = consumer
            .realtime_model_handle::<DummyRealtimeHandle>()
            .unwrap()
            .expect("V2 live realtime binding must survive V1 drain & disposal");
        assert_eq!(meta.model, "gpt-v2");
        assert_eq!(handle.0, "v2");

        // V2 itself CAN clear its own binding cleanly.
        v2.realtime_model_unbind().unwrap();
        assert!(kernel.active_realtime_model_metadata().is_none());
    });
}

#[test]
fn realtime_model_non_stream_draining_v1_cannot_clear_v2() {
    block_on(async {
        let kernel = HostKernel::new("desktop");
        let v1 = mount_capture(&kernel, "demo.rt.native", "1.0.0", &["llm:bind"]).await;
        v1.realtime_model_bind(
            "google",
            "gemini-native-v1",
            None,
            Arc::new(DummyRealtimeHandle("nv1")),
        )
        .unwrap();

        let caller = PrincipalContext::local_desktop();
        let admission = kernel
            .events()
            .bind_execution(kernel.scope(), &caller)
            .unwrap();
        let upgrade = kernel
            .defer_lifecycle(["demo.rt.native"].into_iter())
            .unwrap();
        upgrade.preserve_executions("demo.rt.native").unwrap();
        let view = upgrade.view();
        view.run(kernel.unload_plugin("demo.rt.native", false))
            .await
            .unwrap();
        let v2 = view
            .run(mount_capture(
                &kernel,
                "demo.rt.native",
                "2.0.0",
                &["llm:bind"],
            ))
            .await;
        upgrade.commit().await;

        v2.realtime_model_bind(
            "openai",
            "gpt-native-v2",
            None,
            Arc::new(DummyRealtimeHandle("nv2")),
        )
        .unwrap();

        // Non-stream draining V1 (`!self.is_current()`) MUST fail closed on unbind & bind!
        assert!(admission.select(|| v1.realtime_model_unbind()).is_err());
        assert_eq!(
            kernel.active_realtime_model_metadata().unwrap().model,
            "gpt-native-v2"
        );
        drop(admission);
        // V1 final disposal MUST NOT wipe V2's generation-tagged live binding!
        assert_eq!(
            kernel.active_realtime_model_metadata().unwrap().model,
            "gpt-native-v2"
        );
    });
}

#[test]
fn realtime_model_handle_returns_none_when_owner_loses_llm_bind_grant() {
    block_on(async {
        let kernel = HostKernel::new("desktop");
        let binder = mount_capture(&kernel, "demo.rt.owner", "1.0.0", &["llm:bind"]).await;
        let consumer = mount_capture(&kernel, "demo.rt.reader", "1.0.0", &["llm:realtime"]).await;

        binder
            .realtime_model_bind(
                "openai",
                "gpt-realtime",
                None,
                Arc::new(DummyRealtimeHandle("live")),
            )
            .unwrap();
        assert!(consumer
            .realtime_model_handle::<DummyRealtimeHandle>()
            .unwrap()
            .is_some());

        // Revoking llm:bind from the owner plugin causes realtime_model_handle to fail closed.
        kernel
            .permissions()
            .set_plugin_grants("demo.rt.owner", Vec::<String>::new());
        assert!(
            consumer
                .realtime_model_handle::<DummyRealtimeHandle>()
                .unwrap()
                .is_none(),
            "realtime_model_handle must return None once owner loses llm:bind"
        );
    });
}
