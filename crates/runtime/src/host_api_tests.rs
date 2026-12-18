use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;

use crate::context::{RuntimeError, RuntimeResult};
use crate::host_api::{route_handler, HostKernel, ZeroPrivilegePlugin};
use crate::host_ports::{
    SandboxAvailability, SandboxExecRequest, SandboxExecResult, ScopedSandboxPort,
};
use crate::manifest::{PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, RouteAuthMode};
use crate::routes::PluginHttpResponse;
use crate::scoped_api::ScopedHostApi;
use crate::security::PrincipalContext;
use crate::volatile::{SettingsLookupContext, SettingsScopeKey};
use crate::ws_routes::{ws_channel_pair, PluginWsSession, ScopedWsPort, WsFrame, WsSink, WsStream};

struct UnauthorizedPlugin;

#[async_trait]
impl ZeroPrivilegePlugin for UnauthorizedPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        PluginManifestV2::new("unauth", "Unauth", "1.0.0", PluginRuntimeKind::NativeModule)
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let p = PrincipalContext::system();
        host.events_publish(&p, "forbidden.topic", json!({}))
            .await?;
        Ok(())
    }
}

struct EchoPlugin;

#[async_trait]
impl ZeroPrivilegePlugin for EchoPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "demo.echo",
            "Echo",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.provides = vec!["capability:echo".into()];
        m.permissions.required = vec![
            "event:handle:echo.ping".into(),
            "route:register:/ping".into(),
            "storage:kv:self".into(),
        ];
        m.routes.push(PluginRouteSpec {
            response_mode: Default::default(),
            method: "GET".into(),
            path: "/ping".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Echo ping".into(),
            request_schema: None,
            response_schema: None,
        });
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(
            "echo.ping",
            Arc::new(|env| Box::pin(async move { Ok(json!({ "pong": env.payload })) })),
        )?;
        host.routes_register(
            "GET",
            "/ping",
            route_handler(|_| async { PluginHttpResponse::ok_json(&json!({ "ok": true })) }),
        )?;
        host.storage_set("default", "status", json!("ready"))
            .await?;
        Ok(())
    }
}

#[test]
fn zero_privilege_plugin_enforces_permissions_and_clean_teardown() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        assert!(kernel
            .mount_plugin(Arc::new(UnauthorizedPlugin), None, None)
            .await
            .is_err());

        kernel
            .mount_plugin(Arc::new(EchoPlugin), None, None)
            .await
            .unwrap();
        assert!(kernel
            .routes()
            .match_route("demo.echo", "GET", "/ping")
            .is_some());
        assert!(kernel.events().has_handler("echo.ping"));

        let unloaded = kernel.unload_plugin("demo.echo", false).await.unwrap();
        assert_eq!(unloaded, vec!["demo.echo"]);
        assert!(kernel
            .routes()
            .match_route("demo.echo", "GET", "/ping")
            .is_none());
        assert!(!kernel.events().has_handler("echo.ping"));
        assert!(kernel.active_manifest("demo.echo").is_none());
    });
}

#[derive(Debug, PartialEq, Eq)]
struct DummyModelHandle(&'static str);

struct ModelBinderPlugin {
    grant_bind: bool,
}

#[async_trait]
impl ZeroPrivilegePlugin for ModelBinderPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "demo.binder",
            "Binder",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        if self.grant_bind {
            m.permissions.required = vec!["llm:bind".into()];
        }
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.model_bind(
            "openai",
            "gpt-4o",
            true,
            Some(128_000),
            Arc::new(DummyModelHandle("live")),
        )
    }
}

struct ModelConsumerPlugin {
    grant_use: bool,
}

#[async_trait]
impl ZeroPrivilegePlugin for ModelConsumerPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "demo.consumer",
            "Consumer",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        if self.grant_use {
            m.permissions.required = vec!["llm:use".into()];
        }
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let current = host.model_current::<DummyModelHandle>()?;
        let (meta, handle) = current.expect("expected bound model");
        assert_eq!(meta.provider, "openai");
        assert_eq!(meta.model, "gpt-4o");
        assert_eq!(meta.context_limit, Some(128_000));
        assert_eq!(handle.0, "live");
        Ok(())
    }
}

#[test]
fn host_model_binding_enforces_capabilities_and_auto_clears_on_unload() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        // Missing llm:bind fails closed.
        let err = kernel
            .mount_plugin(
                Arc::new(ModelBinderPlugin { grant_bind: false }),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                RuntimeError::PermissionDenied { .. } | RuntimeError::PluginMountFailed { .. }
            ) && err.to_string().contains("llm:bind"),
            "unexpected error: {err}"
        );
        assert!(kernel.active_model_metadata().is_none());

        // Authorized binder binds handle.
        kernel
            .mount_plugin(Arc::new(ModelBinderPlugin { grant_bind: true }), None, None)
            .await
            .unwrap();
        assert_eq!(
            kernel.active_model_metadata().unwrap().owner_plugin,
            "demo.binder"
        );

        // Unauthorized consumer fails closed.
        let err = kernel
            .mount_plugin(
                Arc::new(ModelConsumerPlugin { grant_use: false }),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                RuntimeError::PermissionDenied { .. } | RuntimeError::PluginMountFailed { .. }
            ) && err.to_string().contains("llm:use"),
            "unexpected error: {err}"
        );

        // Authorized consumer reads zero-copy handle.
        kernel
            .mount_plugin(
                Arc::new(ModelConsumerPlugin { grant_use: true }),
                None,
                None,
            )
            .await
            .unwrap();

        // Unloading binder automatically clears active_model via EffectStack.
        kernel.unload_plugin("demo.binder", false).await.unwrap();
        assert!(kernel.active_model_metadata().is_none());
    });
}

struct WsEchoPlugin {
    requested_auth: RouteAuthMode,
    requested_perm: Option<String>,
    declare_ws_route: bool,
}

#[async_trait]
impl ZeroPrivilegePlugin for WsEchoPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "demo.ws",
            "WS Echo",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec!["route:register:/terminals/{id}".into()];
        if self.declare_ws_route {
            m.routes.push(PluginRouteSpec {
                response_mode: Default::default(),
                method: "WS".into(),
                path: "/terminals/{id}".into(),
                auth: RouteAuthMode::Required,
                permission: Some("dev:exec".into()),
                description: "Terminal WS".into(),
                request_schema: None,
                response_schema: None,
            });
        }
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.ws_register(
            "/terminals/{id}",
            self.requested_auth,
            self.requested_perm.clone(),
            Arc::new(|mut session: PluginWsSession| {
                Box::pin(async move {
                    let tid = session.param("id").unwrap_or("unknown").to_string();
                    while let Some(frame) = session.stream.next_frame().await {
                        match frame {
                            WsFrame::Text(txt) => {
                                let _ = session
                                    .sink
                                    .send_frame(WsFrame::Text(format!("{tid}:{txt}")))
                                    .await;
                            }
                            WsFrame::Binary(bin) => {
                                let _ = session.sink.send_frame(WsFrame::Binary(bin)).await;
                            }
                            WsFrame::Close => break,
                        }
                    }
                    let _ = session.sink.close().await;
                })
            }),
        )?;
        Ok(())
    }
}

#[test]
fn ws_register_validates_manifest_prevents_downgrade_and_disposes_cleanly() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");

        // Undeclared WS route fails closed.
        assert!(kernel
            .mount_plugin(
                Arc::new(WsEchoPlugin {
                    requested_auth: RouteAuthMode::Required,
                    requested_perm: Some("dev:exec".into()),
                    declare_ws_route: false,
                }),
                None,
                None,
            )
            .await
            .is_err());

        // Weakening auth Required -> Public fails closed.
        assert!(kernel
            .mount_plugin(
                Arc::new(WsEchoPlugin {
                    requested_auth: RouteAuthMode::Public,
                    requested_perm: Some("dev:exec".into()),
                    declare_ws_route: true,
                }),
                None,
                None,
            )
            .await
            .is_err());

        // Dropping declared permission fails closed.
        assert!(kernel
            .mount_plugin(
                Arc::new(WsEchoPlugin {
                    requested_auth: RouteAuthMode::Required,
                    requested_perm: None,
                    declare_ws_route: true,
                }),
                None,
                None,
            )
            .await
            .is_err());

        // Valid WS route registers and pumps frames via bounded channels.
        kernel
            .mount_plugin(
                Arc::new(WsEchoPlugin {
                    requested_auth: RouteAuthMode::Required,
                    requested_perm: Some("dev:exec".into()),
                    declare_ws_route: true,
                }),
                None,
                None,
            )
            .await
            .unwrap();

        let matched = kernel
            .ws_routes()
            .match_ws("demo.ws", "/terminals/term-7")
            .expect("WS route matched");
        assert_eq!(matched.info.method, "WS");
        assert_eq!(
            matched.info.full_path,
            "/api/v1/p/demo.ws/ws/terminals/{id}"
        );
        assert_eq!(matched.info.permission.as_deref(), Some("dev:exec"));
        assert_eq!(
            matched.path_params.get("id").map(String::as_str),
            Some("term-7")
        );

        // Root "/" WS route formats full_path as "/api/v1/p/{plugin_id}/ws".
        let root_effects = crate::EffectStack::new();
        let root_info = kernel
            .ws_routes()
            .register_ws(
                "demo.ws.root",
                &PluginRouteSpec {
                    response_mode: Default::default(),
                    method: "WS".into(),
                    path: "/".into(),
                    auth: RouteAuthMode::Required,
                    permission: None,
                    description: "root ws".into(),
                    request_schema: None,
                    response_schema: None,
                },
                Arc::new(|_session| Box::pin(async {})),
                &root_effects,
            )
            .unwrap();
        assert_eq!(root_info.full_path, "/api/v1/p/demo.ws.root/ws");
        root_effects.dispose().await;

        let ((mut client_sink, mut client_stream), (plugin_sink, plugin_stream)) =
            ws_channel_pair(16);
        let session = PluginWsSession {
            plugin_id: "demo.ws".into(),
            relative_path: "/terminals/term-7".into(),
            path_params: matched.path_params,
            query: BTreeMap::new(),
            principal: PrincipalContext::system(),
            stream: Box::new(plugin_stream),
            sink: Box::new(plugin_sink),
        };
        let handler_fut = (matched.handler)(session);
        let client_fut = async move {
            client_sink
                .send_frame(WsFrame::Text("hello".into()))
                .await
                .unwrap();
            let reply = client_stream.next_frame().await.unwrap();
            assert_eq!(reply, WsFrame::Text("term-7:hello".into()));
            client_sink.send_frame(WsFrame::Close).await.unwrap();
        };
        futures::future::join(handler_fut, client_fut).await;

        // Unloading plugin removes WS route automatically.
        kernel.unload_plugin("demo.ws", false).await.unwrap();
        assert!(kernel
            .ws_routes()
            .match_ws("demo.ws", "/terminals/term-7")
            .is_none());
    });
}

struct MockSandbox;

#[async_trait]
impl ScopedSandboxPort for MockSandbox {
    async fn exec(
        &self,
        _principal: &PrincipalContext,
        _plugin_id: &str,
        _request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult> {
        Ok(SandboxExecResult::default())
    }

    async fn availability(&self) -> RuntimeResult<SandboxAvailability> {
        Ok(SandboxAvailability {
            os_confinement_available: true,
            docker_available: false,
            ..Default::default()
        })
    }
}

struct SettingsAndSandboxPlugin;

#[async_trait]
impl ZeroPrivilegePlugin for SettingsAndSandboxPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m =
            PluginManifestV2::new("demo.cfg", "Cfg", "1.0.0", PluginRuntimeKind::NativeModule);
        m.permissions.required = vec!["sandbox:exec".into()];
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "api_token": { "type": "string", "format": "password" },
                "label": { "type": "string" }
            }
        }));
        m.settings.defaults = json!({ "api_token": "tok-123", "label": "default" });
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let avail = host
            .sandbox_availability(&PrincipalContext::system())
            .await?;
        assert!(avail.os_confinement_available);
        assert!(!avail.docker_available);
        assert_eq!(
            host.settings_resolve(&SettingsLookupContext::default())["label"],
            "default"
        );
        Ok(())
    }
}

#[test]
fn sandbox_availability_scoped_settings_and_schema_password_redaction() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        kernel.attach_sandbox_port(Arc::new(MockSandbox));
        kernel
            .mount_plugin(Arc::new(SettingsAndSandboxPlugin), None, None)
            .await
            .unwrap();

        // Effective secret fields from schema format="password" auto-redacted!
        let redacted = kernel
            .context()
            .settings()
            .get_redacted("plugin:demo.cfg")
            .unwrap();
        assert_eq!(redacted["api_token"], "[REDACTED]");

        kernel
            .context()
            .settings()
            .set_scoped_override(
                "plugin:demo.cfg",
                SettingsScopeKey::Tenant {
                    tenant_id: "t1".into(),
                },
                json!({ "label": "tenant-one" }),
            )
            .unwrap();
        let resolved = kernel
            .context()
            .settings()
            .resolve_scoped(
                "plugin:demo.cfg",
                &SettingsLookupContext {
                    tenant_id: Some("t1".into()),
                    user_id: None,
                    workspace_id: None,
                },
            )
            .unwrap();
        assert_eq!(resolved["label"], "tenant-one");
    });
}

struct CapturingModelBinderPlugin {
    captured_host: Arc<std::sync::Mutex<Option<ScopedHostApi>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for CapturingModelBinderPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "demo.binder.race",
            "Binder Race",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec!["llm:bind".into()];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        *self.captured_host.lock().unwrap() = Some(host.clone());
        host.model_bind(
            "openai",
            "gpt-4o",
            true,
            Some(128_000),
            Arc::new(DummyModelHandle("initial")),
        )
    }
}

#[test]
fn model_bind_fails_closed_after_plugin_dispose() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        let captured = Arc::new(std::sync::Mutex::new(None));
        kernel
            .mount_plugin(
                Arc::new(CapturingModelBinderPlugin {
                    captured_host: Arc::clone(&captured),
                }),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            kernel.active_model_metadata().unwrap().owner_plugin,
            "demo.binder.race"
        );

        let host_handle = captured
            .lock()
            .unwrap()
            .take()
            .expect("captured ScopedHostApi");

        // Unload plugin (disposes its EffectStack and clears active_model).
        kernel
            .unload_plugin("demo.binder.race", false)
            .await
            .unwrap();
        assert!(kernel.active_model_metadata().is_none());
        assert_eq!(
            host_handle.effects().state(),
            crate::effect::EffectState::Disposed
        );

        // Stale in-flight handler attempting to re-bind after dispose MUST fail closed!
        let err = host_handle
            .model_bind(
                "openai",
                "gpt-4o-stale",
                true,
                Some(128_000),
                Arc::new(DummyModelHandle("stale")),
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("disposing or disposed"),
            "expected disposing/disposed error, got: {err}"
        );
        assert!(
            kernel.active_model_metadata().is_none(),
            "stale model_bind after dispose must not leave dangling active_model"
        );
    });
}

#[test]
fn admission_pins_model_and_publication_never_activates_discarded_effects() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Owner(&'static str, Arc<AtomicUsize>);
    #[async_trait]
    impl ZeroPrivilegePlugin for Owner {
        fn manifest(&self) -> PluginManifestV2 {
            ModelBinderPlugin { grant_bind: true }.manifest()
        }
        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            let count = self.1.clone();
            let live = host.clone();
            host.on_published(move || async move {
                assert!(live.is_current());
                count.fetch_add(1, Ordering::SeqCst);
            })?;
            host.model_bind(
                "demo",
                self.0,
                true,
                None,
                Arc::new(DummyModelHandle(self.0)),
            )
        }
    }
    futures::executor::block_on(async {
        let host = HostKernel::new("test");
        let count = Arc::new(AtomicUsize::new(0));
        let mount = |name| host.mount_plugin(Arc::new(Owner(name, count.clone())), None, None);
        mount("one").await.unwrap();
        let p = PrincipalContext::local_desktop();
        let first = host.events().bind_execution(host.scope(), &p).unwrap();
        let selected = || {
            host.execution_model_handle::<DummyModelHandle>()
                .unwrap()
                .1
                 .0
        };
        for version in ["invalid", "two"] {
            let batch = host.defer_lifecycle(["demo.binder"].into_iter()).unwrap();
            batch.preserve_executions("demo.binder").unwrap();
            batch
                .view()
                .run(async {
                    host.unload_plugin("demo.binder", false).await.unwrap();
                    mount(version).await.unwrap();
                })
                .await;
            assert_eq!(selected(), "one");
            assert_eq!(count.load(Ordering::SeqCst), 1);
            if version == "invalid" {
                batch.rollback().await;
            } else {
                batch.commit().await;
            }
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert_eq!(selected(), "two");
        assert_eq!(first.run(async { selected() }).await, "one");
        host.unload_plugin("demo.binder", false).await.unwrap();
        assert!(first
            .run(async { host.execution_model_handle::<DummyModelHandle>() })
            .await
            .is_none());
    });
}

#[test]
fn stream_guest_memory_requires_the_same_execution_even_for_system_calls() {
    let host = HostKernel::new("test");
    let bus = host.events();
    let bind = || {
        bus.bind_execution(host.scope(), &PrincipalContext::system())
            .unwrap()
    };
    let first = bind();
    let owner = first.select(|| bus.execution_identity().unwrap());
    assert!(first.select(|| owner.matches(bus)));
    assert!(!owner.matches(bus));
    assert!(!bind().select(|| owner.matches(bus)));
    drop(first);
    assert!(!bind().select(|| owner.matches(bus)));
}

#[test]
fn activation_selection_is_pinned_even_after_a_discarded_draft() {
    use std::sync::Mutex;
    struct Owner(Arc<Mutex<Vec<ScopedHostApi>>>);
    #[async_trait]
    impl ZeroPrivilegePlugin for Owner {
        fn manifest(&self) -> PluginManifestV2 {
            ModelBinderPlugin { grant_bind: true }.manifest()
        }
        async fn activate(&self, api: &ScopedHostApi) -> RuntimeResult<()> {
            assert!(api.execution_activation("demo.binder").is_some());
            self.0.lock().unwrap().push(api.clone());
            Ok(())
        }
    }
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        let loaded = Arc::new(Mutex::new(Vec::new()));
        let mount = || kernel.mount_plugin(Arc::new(Owner(loaded.clone())), None, None);
        let selected = || loaded.lock().unwrap()[0].execution_activation("demo.binder");
        mount().await.unwrap();
        let before = selected().unwrap();
        let task = kernel
            .events()
            .bind_execution(kernel.scope(), &PrincipalContext::local_desktop())
            .unwrap();
        let mut prior = before;
        for commit in [false, true] {
            let draft = kernel.defer_lifecycle(["demo.binder"].into_iter()).unwrap();
            draft.preserve_executions("demo.binder").unwrap();
            let next = draft
                .view()
                .run(async {
                    kernel.unload_plugin("demo.binder", false).await.unwrap();
                    mount().await.unwrap();
                    selected().unwrap()
                })
                .await;
            assert_ne!(next, prior);
            assert_eq!(selected(), Some(before));
            prior = next;
            if commit {
                draft.commit().await;
            } else {
                draft.rollback().await;
            }
        }
        assert_eq!(selected(), Some(prior));
        assert_eq!(task.select(selected), Some(before));
        let prior_api = loaded.lock().unwrap()[0].clone();
        assert!(task.select(|| prior_api.has_published_replacement()));
        assert!(!loaded
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .has_published_replacement());
        assert!(!kernel
            .events()
            .recent_events(None, 100)
            .iter()
            .any(|e| e.topic == "host.plugin.deactivated"));
        kernel.unload_plugin("demo.binder", false).await.unwrap();
        assert_eq!(task.select(selected), None);
        assert!(!prior_api.has_published_replacement());
        assert!(kernel
            .events()
            .recent_events(None, 100)
            .iter()
            .any(|e| e.topic == "host.plugin.deactivated"));
        loaded.lock().unwrap().clear();
    });
}

#[path = "provider_tests.rs"]
mod provider_tests;
