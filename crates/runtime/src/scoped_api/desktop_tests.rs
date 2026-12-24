use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::executor::block_on;
use serde_json::json;

use crate::context::{Fiber, RuntimeError, RuntimeResult};
use crate::host_api::{HostKernel, ZeroPrivilegePlugin};
use crate::host_ports::{
    DesktopAudioFrame, DesktopAudioOpenRequest, DesktopAudioRequest, DesktopAudioResponse,
    DesktopAudioStream, DesktopBrowserRequest, DesktopBrowserResponse, DesktopConsentProposal,
    DesktopConsentVerdict, DesktopHotkeyBinding, DesktopInputRequest, DesktopInputResponse,
    DesktopInspectRequest, DesktopInspectResponse, DesktopLeaseScope, DesktopMouseButton,
    DesktopSurfaceRequest, DesktopSurfaceResponse, ScopedDesktopPort,
};
use crate::manifest::{PluginManifestV2, PluginRuntimeKind};
use crate::scoped_api::ScopedHostApi;
use crate::security::PrincipalContext;

const ALL_DESKTOP_CAPS: &[&str] = &[
    "desktop:surface",
    "desktop:consent",
    "desktop:input",
    "desktop:inspect",
    "desktop:browser_isolated",
    "desktop:audio",
];

struct MockAudioStream {
    frames: Vec<DesktopAudioFrame>,
    closed: bool,
}

#[async_trait]
impl DesktopAudioStream for MockAudioStream {
    async fn next_frame(&mut self) -> Option<DesktopAudioFrame> {
        if self.closed || self.frames.is_empty() {
            return None;
        }
        Some(self.frames.remove(0))
    }

    async fn close(&mut self) -> RuntimeResult<()> {
        self.closed = true;
        Ok(())
    }
}

#[derive(Default)]
struct MockDesktopPort {
    scopes: Mutex<Vec<DesktopLeaseScope>>,
    released: Mutex<Vec<(String, u64)>>,
    revoked: Mutex<Vec<String>>,
}

impl MockDesktopPort {
    fn record_scope(&self, scope: DesktopLeaseScope) {
        self.scopes.lock().unwrap().push(scope);
    }

    fn recorded_scopes(&self) -> Vec<DesktopLeaseScope> {
        self.scopes.lock().unwrap().clone()
    }

    fn recorded_releases(&self) -> Vec<(String, u64)> {
        self.released.lock().unwrap().clone()
    }
}

#[async_trait]
impl ScopedDesktopPort for MockDesktopPort {
    async fn surface_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopSurfaceRequest,
    ) -> RuntimeResult<DesktopSurfaceResponse> {
        self.record_scope(scope);
        Ok(DesktopSurfaceResponse::ok(json!({ "request": request })))
    }

    async fn consent_request(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        _proposal: DesktopConsentProposal,
    ) -> RuntimeResult<DesktopConsentVerdict> {
        self.record_scope(scope);
        Ok(DesktopConsentVerdict {
            approved: true,
            token: Some("consent-tok-1".into()),
            reason: None,
        })
    }

    async fn input_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        _request: DesktopInputRequest,
    ) -> RuntimeResult<DesktopInputResponse> {
        self.record_scope(scope);
        Ok(DesktopInputResponse::ok(json!({ "dispatched": true })))
    }

    async fn inspect_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopInspectRequest,
    ) -> RuntimeResult<DesktopInspectResponse> {
        self.record_scope(scope);
        Ok(DesktopInspectResponse::ok(json!({ "request": request })))
    }

    async fn browser_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        _request: DesktopBrowserRequest,
    ) -> RuntimeResult<DesktopBrowserResponse> {
        self.record_scope(scope);
        Ok(DesktopBrowserResponse::ok(json!({ "ok": true })))
    }

    async fn audio_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        _request: DesktopAudioRequest,
    ) -> RuntimeResult<DesktopAudioResponse> {
        self.record_scope(scope);
        Ok(DesktopAudioResponse::ok(json!({ "muted": false })))
    }

    async fn open_audio_stream(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopAudioOpenRequest,
    ) -> RuntimeResult<Box<dyn DesktopAudioStream>> {
        self.record_scope(scope);
        Ok(Box::new(MockAudioStream {
            frames: vec![DesktopAudioFrame {
                sample_rate_hz: request.sample_rate_hz,
                pcm_le: vec![0, 1, 2, 3],
                rms: 0.25,
            }],
            closed: false,
        }))
    }

    async fn release_plugin_generation(
        &self,
        plugin_id: &str,
        generation: u64,
    ) -> RuntimeResult<()> {
        self.released
            .lock()
            .unwrap()
            .push((plugin_id.to_string(), generation));
        Ok(())
    }

    async fn revoke_plugin(&self, plugin_id: &str) -> RuntimeResult<()> {
        self.revoked.lock().unwrap().push(plugin_id.to_string());
        Ok(())
    }
}

struct CaptureApiPlugin {
    id: String,
    version: String,
    parallel: bool,
    caps: Vec<String>,
    slot: Arc<Mutex<Option<ScopedHostApi>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for CaptureApiPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            &self.id,
            &self.id,
            &self.version,
            PluginRuntimeKind::NativeModule,
        );
        if self.parallel {
            m.schema_version = "2.1".into();
            m.runtime.parallel = true;
        }
        m.permissions.required = self.caps.clone();
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        *self.slot.lock().unwrap() = Some(host.clone());
        Ok(())
    }
}

fn capture_plugin(
    id: &str,
    version: &str,
    parallel: bool,
    caps: &[&str],
    slot: Arc<Mutex<Option<ScopedHostApi>>>,
) -> Arc<CaptureApiPlugin> {
    Arc::new(CaptureApiPlugin {
        id: id.into(),
        version: version.into(),
        parallel,
        caps: caps.iter().map(|c| (*c).to_string()).collect(),
        slot,
    })
}

async fn mount_capture(
    kernel: &HostKernel,
    id: &str,
    version: &str,
    parallel: bool,
    caps: &[&str],
) -> (Fiber, ScopedHostApi) {
    let slot = Arc::new(Mutex::new(None));
    let plugin = capture_plugin(id, version, parallel, caps, Arc::clone(&slot));
    let fiber = kernel.mount_plugin(plugin, None, None).await.unwrap();
    let api = slot.lock().unwrap().take().unwrap();
    (fiber, api)
}

fn sample_proposal() -> DesktopConsentProposal {
    DesktopConsentProposal {
        title: "Confirm action".into(),
        summary: "Click submit button".into(),
        action_kind: "click".into(),
        preview_image_base64: None,
        request_hash: "sha256:abc".into(),
        timeout_ms: Some(30_000),
        requires_scroll: false,
    }
}

fn sample_input() -> DesktopInputRequest {
    DesktopInputRequest::Click {
        x: 100.0,
        y: 200.0,
        button: DesktopMouseButton::Left,
        clicks: 1,
        modifiers: Vec::new(),
        takeover_threshold_px: None,
    }
}

fn sample_browser() -> DesktopBrowserRequest {
    DesktopBrowserRequest::Commit {
        session_id: "sess-1".into(),
        control_id: "btn-submit".into(),
        action: "click".into(),
        request_hash: "sha256:abc".into(),
        consent_token: "consent-tok-1".into(),
    }
}

fn sample_audio_open() -> DesktopAudioOpenRequest {
    DesktopAudioOpenRequest {
        sample_rate_hz: 16_000,
        channels: 1,
        frame_ms: 20,
    }
}

fn assert_denied_cap<T>(res: RuntimeResult<T>, expected: &str) {
    assert!(matches!(
        res,
        Err(RuntimeError::PermissionDenied { ref capability, .. }) if capability == expected
    ));
}

fn assert_denied<T>(res: RuntimeResult<T>) {
    assert!(matches!(res, Err(RuntimeError::PermissionDenied { .. })));
}

fn assert_other_err<T>(res: RuntimeResult<T>) {
    assert!(matches!(res, Err(RuntimeError::Other(_))));
}

async fn call_all_desktop_ports(
    api: &ScopedHostApi,
    p: &PrincipalContext,
) -> [(&'static str, RuntimeResult<()>); 7] {
    [
        (
            "desktop:surface",
            api.desktop_surface_call(p, DesktopSurfaceRequest::QueryState)
                .await
                .map(|_| ()),
        ),
        (
            "desktop:consent",
            api.desktop_consent_request(p, sample_proposal())
                .await
                .map(|_| ()),
        ),
        (
            "desktop:input",
            api.desktop_input_call(p, sample_input()).await.map(|_| ()),
        ),
        (
            "desktop:inspect",
            api.desktop_inspect_call(p, DesktopInspectRequest::Capabilities)
                .await
                .map(|_| ()),
        ),
        (
            "desktop:browser_isolated",
            api.desktop_browser_call(p, sample_browser())
                .await
                .map(|_| ()),
        ),
        (
            "desktop:audio",
            api.desktop_audio_call(p, DesktopAudioRequest::QueryDevices)
                .await
                .map(|_| ()),
        ),
        (
            "desktop:audio",
            api.desktop_open_audio_stream(p, sample_audio_open())
                .await
                .map(|_| ()),
        ),
    ]
}

#[test]
fn desktop_ports_fail_closed_when_unattached_or_missing_capability() {
    block_on(async {
        let principal = PrincipalContext::local_desktop();

        // Missing capabilities fail closed with PermissionDenied even when port is attached.
        let kernel_with_port = HostKernel::new("desktop");
        kernel_with_port.attach_desktop_port(Arc::new(MockDesktopPort::default()));
        let (_, denied) =
            mount_capture(&kernel_with_port, "demo.denied", "1.0.0", false, &[]).await;
        for (cap, res) in call_all_desktop_ports(&denied, &principal).await {
            assert_denied_cap(res, cap);
        }

        // With all capabilities granted but no desktop port attached (Cloud/Headless),
        // every desktop_* call fails closed with RuntimeError::Other(_).
        let cloud_kernel = HostKernel::new("cloud");
        assert!(cloud_kernel.desktop_port().is_none());
        let (_, cloud) = mount_capture(
            &cloud_kernel,
            "demo.cloud",
            "1.0.0",
            false,
            ALL_DESKTOP_CAPS,
        )
        .await;
        for (_, res) in call_all_desktop_ports(&cloud, &principal).await {
            assert_other_err(res);
        }
    });
}

#[test]
fn candidate_preparation_blocks_mutating_desktop_calls_and_allows_inspect_probe() {
    block_on(async {
        let principal = PrincipalContext::local_desktop();
        let kernel = HostKernel::new("desktop");
        let port = Arc::new(MockDesktopPort::default());
        kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

        let batch = kernel
            .defer_lifecycle(["demo.opensky"].into_iter())
            .unwrap();
        let api = batch
            .view()
            .run(async {
                let (_, api) =
                    mount_capture(&kernel, "demo.opensky", "1.0.0", true, ALL_DESKTOP_CAPS).await;
                assert!(api.private_candidate());

                // Mutating and active desktop operations fail closed inside candidate preparation.
                assert_denied(api.desktop_input_call(&principal, sample_input()).await);
                assert_denied(
                    api.desktop_consent_request(&principal, sample_proposal())
                        .await,
                );
                assert_denied(api.desktop_browser_call(&principal, sample_browser()).await);
                assert_denied(
                    api.desktop_audio_call(&principal, DesktopAudioRequest::StopPlayback)
                        .await,
                );
                assert_denied(
                    api.desktop_open_audio_stream(&principal, sample_audio_open())
                        .await,
                );
                let open_bar = || DesktopSurfaceRequest::OpenFloatingBar {
                    route: Some("/bar".into()),
                    width: Some(640),
                    height: Some(88),
                    payload: None,
                };
                assert_denied(
                    api.desktop_surface_call(
                        &principal,
                        DesktopSurfaceRequest::BindHotkeys {
                            bindings: vec![DesktopHotkeyBinding {
                                id: "summon".into(),
                                accelerator: "CommandOrControl+Shift+K".into(),
                                description: None,
                            }],
                        },
                    )
                    .await,
                );
                assert_denied(api.desktop_surface_call(&principal, open_bar()).await);
                assert_denied(
                    api.desktop_inspect_call(
                        &principal,
                        DesktopInspectRequest::DirectInvoke {
                            control_id: "c1".into(),
                            action: "press".into(),
                            window_id: None,
                            value: None,
                        },
                    )
                    .await,
                );

                // Read-only probes succeed inside candidate preparation.
                assert!(
                    api.desktop_inspect_call(&principal, DesktopInspectRequest::Capabilities)
                        .await
                        .expect("Capabilities probe should succeed in candidate preparation")
                        .ok
                );
                assert!(
                    api.desktop_surface_call(&principal, DesktopSurfaceRequest::QueryState)
                        .await
                        .expect("QueryState probe should succeed in candidate preparation")
                        .ok
                );
                api
            })
            .await;

        // After publication, mutating calls succeed.
        batch.commit().await;
        assert!(!api.private_candidate());
        let open_bar = DesktopSurfaceRequest::OpenFloatingBar {
            route: Some("/bar".into()),
            width: Some(640),
            height: Some(88),
            payload: None,
        };
        assert!(
            api.desktop_surface_call(&principal, open_bar)
                .await
                .unwrap()
                .ok
        );
        assert!(
            api.desktop_input_call(&principal, sample_input())
                .await
                .unwrap()
                .ok
        );
    });
}

#[test]
fn effect_stack_disposal_releases_desktop_leases_by_generation() {
    block_on(async {
        let principal = PrincipalContext::local_desktop();
        let kernel = HostKernel::new("desktop");
        let port = Arc::new(MockDesktopPort::default());
        kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

        let (fiber, api) =
            mount_capture(&kernel, "demo.leases", "1.0.0", false, ALL_DESKTOP_CAPS).await;
        let (idle_fiber, _) =
            mount_capture(&kernel, "demo.idle", "1.0.0", false, ALL_DESKTOP_CAPS).await;

        api.desktop_inspect_call(&principal, DesktopInspectRequest::Capabilities)
            .await
            .unwrap();
        api.desktop_surface_call(&principal, DesktopSurfaceRequest::QueryState)
            .await
            .unwrap();
        let mut stream = api
            .desktop_open_audio_stream(&principal, sample_audio_open())
            .await
            .unwrap();
        assert!(stream.next_frame().await.is_some());
        stream.close().await.unwrap();

        let scopes = port.recorded_scopes();
        assert_eq!(scopes.len(), 3);
        let generation = scopes[0].generation;
        assert_eq!(generation, api.generation());
        assert!(scopes.iter().all(|s| s.plugin_id == "demo.leases"));
        assert!(scopes.iter().all(|s| s.generation == generation));
        assert!(port.recorded_releases().is_empty());

        // Disposing an idle plugin triggers zero releases (lazy cleanup registration).
        idle_fiber.dispose().await;
        assert!(port.recorded_releases().is_empty());

        // Disposing the active plugin's EffectStack releases its generation exactly once.
        fiber.dispose().await;
        assert_eq!(
            port.recorded_releases(),
            vec![("demo.leases".to_string(), generation)]
        );

        // Kernel disposal is idempotent and does not double-fire.
        kernel.dispose().await;
        assert_eq!(
            port.recorded_releases(),
            vec![("demo.leases".to_string(), generation)]
        );
    });
}

#[test]
fn realtime_model_binding_enforces_bind_and_realtime_capabilities() {
    #[derive(Debug)]
    struct DummyRealtimeHandle(&'static str);
    #[derive(Debug)]
    struct OtherRealtimeHandle;

    block_on(async {
        let kernel = HostKernel::new("desktop");

        // Binder without llm:bind fails closed.
        let (_, no_bind) = mount_capture(&kernel, "demo.rt.nobind", "1.0.0", false, &[]).await;
        assert_denied_cap(
            no_bind.realtime_model_bind(
                "openai",
                "gpt-realtime",
                Some("wss://api.openai.com/v1/realtime".into()),
                Arc::new(DummyRealtimeHandle("denied")),
            ),
            "llm:bind",
        );
        assert!(kernel.active_realtime_model_metadata().is_none());

        // Authorized binder A binds realtime model.
        let (_, binder_a) =
            mount_capture(&kernel, "demo.rt.binder_a", "1.0.0", false, &["llm:bind"]).await;
        binder_a
            .realtime_model_bind(
                "openai",
                "gpt-realtime",
                Some("wss://api.openai.com/v1/realtime".into()),
                Arc::new(DummyRealtimeHandle("from-a")),
            )
            .unwrap();

        let meta = kernel.active_realtime_model_metadata().unwrap();
        assert_eq!(meta.owner_plugin, "demo.rt.binder_a");
        assert_eq!(meta.provider, "openai");
        assert_eq!(meta.model, "gpt-realtime");
        assert_eq!(
            meta.base_url.as_deref(),
            Some("wss://api.openai.com/v1/realtime")
        );
        assert_eq!(
            kernel
                .active_realtime_model_handle::<DummyRealtimeHandle>()
                .unwrap()
                .1
                 .0,
            "from-a"
        );

        // Consumer without llm:realtime (even with llm:use) fails closed.
        let (_, denied_consumer) = mount_capture(
            &kernel,
            "demo.rt.denied_consumer",
            "1.0.0",
            false,
            &["llm:use"],
        )
        .await;
        assert_denied_cap(
            denied_consumer.realtime_model_handle::<DummyRealtimeHandle>(),
            "llm:realtime",
        );

        // Consumer with llm:realtime reads zero-copy handle; wrong type returns Other error.
        let (_, consumer_ok) = mount_capture(
            &kernel,
            "demo.rt.consumer",
            "1.0.0",
            false,
            &["llm:realtime"],
        )
        .await;
        let (read_meta, read_handle) = consumer_ok
            .realtime_model_handle::<DummyRealtimeHandle>()
            .unwrap()
            .expect("expected active realtime binding");
        assert_eq!(read_meta.owner_plugin, "demo.rt.binder_a");
        assert_eq!(read_handle.0, "from-a");
        assert_other_err(consumer_ok.realtime_model_handle::<OtherRealtimeHandle>());

        // Non-owner clear leaves active binding intact.
        kernel.clear_active_realtime_model_if_owner("demo.rt.other");
        assert_eq!(
            kernel
                .active_realtime_model_metadata()
                .unwrap()
                .owner_plugin,
            "demo.rt.binder_a"
        );

        // Binder B replaces binder A; unloading binder A does NOT clear binder B.
        let (_, binder_b) =
            mount_capture(&kernel, "demo.rt.binder_b", "1.0.0", false, &["llm:bind"]).await;
        binder_b
            .realtime_model_bind(
                "gemini",
                "gemini-live",
                None,
                Arc::new(DummyRealtimeHandle("from-b")),
            )
            .unwrap();

        kernel
            .unload_plugin("demo.rt.binder_a", false)
            .await
            .unwrap();
        let after_a = kernel
            .active_realtime_model_metadata()
            .expect("binder B's realtime model must remain active");
        assert_eq!(after_a.owner_plugin, "demo.rt.binder_b");
        assert_eq!(after_a.provider, "gemini");

        // Unloading binder B clears its own binding automatically via EffectStack.
        kernel
            .unload_plugin("demo.rt.binder_b", false)
            .await
            .unwrap();
        assert!(kernel.active_realtime_model_metadata().is_none());
        assert!(consumer_ok
            .realtime_model_handle::<DummyRealtimeHandle>()
            .unwrap()
            .is_none());
    });
}

#[test]
fn generation_id_increments_across_activations() {
    block_on(async {
        let principal = PrincipalContext::local_desktop();
        let kernel = HostKernel::new("desktop");
        let port = Arc::new(MockDesktopPort::default());
        kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

        let (_, v1_api) =
            mount_capture(&kernel, "demo.versioned", "1.0.0", true, ALL_DESKTOP_CAPS).await;
        v1_api
            .desktop_inspect_call(&principal, DesktopInspectRequest::Capabilities)
            .await
            .unwrap();

        // Replace V1 with V2 via transactional parallel lifecycle batch.
        let v2_slot = Arc::new(Mutex::new(None));
        let v2_plugin = capture_plugin(
            "demo.versioned",
            "2.0.0",
            true,
            ALL_DESKTOP_CAPS,
            Arc::clone(&v2_slot),
        );
        let batch = kernel
            .defer_lifecycle(["demo.versioned"].into_iter())
            .unwrap();
        batch.preserve_executions("demo.versioned").unwrap();
        let v2_api = batch
            .view()
            .run(async {
                batch.retire_provider(&v2_plugin.manifest()).unwrap();
                kernel.mount_plugin(v2_plugin, None, None).await.unwrap();
                v2_slot.lock().unwrap().take().unwrap()
            })
            .await;
        batch.commit().await;

        v2_api
            .desktop_inspect_call(&principal, DesktopInspectRequest::Capabilities)
            .await
            .unwrap();

        let scopes = port.recorded_scopes();
        assert_eq!(scopes.len(), 2);
        assert_eq!(scopes[0].plugin_id, "demo.versioned");
        assert_eq!(scopes[1].plugin_id, "demo.versioned");
        assert_ne!(scopes[0].generation, scopes[1].generation);
        assert!(scopes[1].generation > scopes[0].generation);
        assert_ne!(scopes[0].lease_id, scopes[1].lease_id);
        assert_eq!(
            port.recorded_releases(),
            vec![("demo.versioned".to_string(), scopes[0].generation)]
        );
    });
}

#[test]
fn desktop_lease_cleanup_arming_is_synchronized_across_threads_and_rejects_after_disposal() {
    use std::sync::Barrier;

    block_on(async {
        // 1. Concurrent arming across 8 threads registers exactly one disposer and releases once.
        let kernel = HostKernel::new("desktop");
        let port = Arc::new(MockDesktopPort::default());
        let dyn_port = Arc::clone(&port) as Arc<dyn ScopedDesktopPort>;
        kernel.attach_desktop_port(Arc::clone(&dyn_port));

        let (fiber, api) =
            mount_capture(&kernel, "demo.concurrent", "1.0.0", false, ALL_DESKTOP_CAPS).await;
        let effects_before = api.effects().len();
        let barrier = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let api = api.clone();
                let port = Arc::clone(&dyn_port);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    api.arm_desktop_lease_cleanup(&port)
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap().unwrap();
        }
        assert_eq!(api.effects().len(), effects_before + 1);
        assert!(*api.desktop_lease_cleanup_armed.lock().unwrap());

        fiber.dispose().await;
        assert_eq!(
            port.recorded_releases(),
            vec![("demo.concurrent".to_string(), api.generation())]
        );

        // 2. Once armed and disposed, re-entering arm_desktop_lease_cleanup fails closed.
        assert_other_err(api.arm_desktop_lease_cleanup(&dyn_port));

        // 3. Disposing before ever arming rejects arming and leaves armed=false with zero releases.
        let (unarmed_fiber, unarmed_api) =
            mount_capture(&kernel, "demo.unarmed", "1.0.0", false, ALL_DESKTOP_CAPS).await;
        unarmed_fiber.dispose().await;
        assert_other_err(unarmed_api.arm_desktop_lease_cleanup(&dyn_port));
        assert!(!*unarmed_api.desktop_lease_cleanup_armed.lock().unwrap());

        // 4. Racing concurrent arm calls against fiber.dispose() never leaks a lease.
        for iter in 0..16u32 {
            let race_port = Arc::new(MockDesktopPort::default());
            let race_dyn = Arc::clone(&race_port) as Arc<dyn ScopedDesktopPort>;
            let id = format!("demo.race{iter}");
            let (race_fiber, race_api) =
                mount_capture(&kernel, &id, "1.0.0", false, ALL_DESKTOP_CAPS).await;
            let generation = race_api.generation();
            let race_barrier = Arc::new(Barrier::new(5));
            let armers: Vec<_> = (0..4)
                .map(|_| {
                    let api = race_api.clone();
                    let port = Arc::clone(&race_dyn);
                    let b = Arc::clone(&race_barrier);
                    std::thread::spawn(move || {
                        b.wait();
                        api.arm_desktop_lease_cleanup(&port).is_ok()
                    })
                })
                .collect();
            let disposer = {
                let b = Arc::clone(&race_barrier);
                std::thread::spawn(move || {
                    b.wait();
                    block_on(race_fiber.dispose());
                })
            };
            let any_armed = armers.into_iter().any(|h| h.join().unwrap());
            disposer.join().unwrap();
            let expected = if any_armed {
                vec![(id, generation)]
            } else {
                vec![]
            };
            assert_eq!(race_port.recorded_releases(), expected);
        }
    });
}
