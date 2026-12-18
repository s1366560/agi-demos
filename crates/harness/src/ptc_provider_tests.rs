//! Real scoped registrations for nested tool and authority tests.
use super::*;
use agistack_runtime::{
    EventHandleSpec, EventRequestHandler, Fiber, HostKernel, PluginManifestV2, PluginRuntimeKind,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};

pub(super) const PTC: &str = "test.alternate-ptc";

struct ScopedProvider {
    topic: String,
    capability: &'static str,
    handler: EventRequestHandler,
}

#[async_trait]
impl ZeroPrivilegePlugin for ScopedProvider {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            PTC,
            "Test provider",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.provides.push(self.capability.into());
        m.permissions.required = vec![
            format!("event:handle:{}", self.topic),
            "event:request:ptc.callback.*".into(),
        ];
        m.events.handles.push(EventHandleSpec {
            topic: self.topic.clone(),
            description: String::new(),
            input_schema: None,
            output_schema: None,
        });
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(&self.topic, self.handler.clone())
    }
}

pub(super) async fn mount_ptc(kernel: &HostKernel, handler: EventRequestHandler) -> Fiber {
    let provider = ScopedProvider {
        topic: tool_invoke_topic(RUN_CODE_TOOL),
        capability: "capability:ptc-wasm",
        handler,
    };
    kernel
        .mount_plugin(Arc::new(provider), None, None)
        .await
        .unwrap()
}

fn ptc_host(kernel: &HostKernel, sid: &str) -> CompositeToolHost {
    CompositeToolHost::new(
        sid,
        SessionLog::new(sid),
        Arc::new(ToolExecutionPipeline::default()),
    )
    .with_provider(Arc::new(RunCodeAdvertiser))
    .with_event_bus(
        kernel.events().clone(),
        crate::event_bridge::session_tool_principal("tenant", sid),
    )
}

#[tokio::test]
async fn ptc_does_not_escape_a_shadowing_layer_or_hold_a_removed_handler() {
    let kernel = HostKernel::new("test");
    let calls = Arc::new(AtomicUsize::new(0));
    let kept = Arc::new(());
    let weak = Arc::downgrade(&kept);
    let seen = calls.clone();
    let registration = mount_ptc(
        &kernel,
        Arc::new(move |_| {
            let _alive = &kept;
            seen.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(json!({"output":"original"})) })
        }),
    )
    .await;
    let original = ptc_host(&kernel, "s");
    let program = r#"{"source":"return 1"}"#;
    let shadow = EffectStack::new();
    kernel
        .events()
        .handle_in(
            &ScopePath::for_session("tenant", "s"),
            PTC,
            "tools.invoke.*",
            Arc::new(|_| panic!("a wildcard must not receive the program")),
            &shadow,
        )
        .unwrap();
    let hidden = ptc_host(&kernel, "s");
    assert!(original.call(RUN_CODE_TOOL, program).await.is_err());
    assert!(hidden.call(RUN_CODE_TOOL, program).await.is_err());
    assert!(ptc_host(&kernel, "other")
        .call(RUN_CODE_TOOL, program)
        .await
        .is_ok());
    shadow.dispose().await;
    assert!(hidden.call(RUN_CODE_TOOL, program).await.is_err());
    assert!(original.call(RUN_CODE_TOOL, program).await.is_ok());
    kernel
        .permissions()
        .set_plugin_grants(PTC, ["event:handle:tools.invoke.run_code".into()]);
    assert!(original.call(RUN_CODE_TOOL, program).await.is_err());
    kernel
        .permissions()
        .set_plugin_grants(PTC, ["event:request:ptc.callback.*".into()]);
    assert!(original.call(RUN_CODE_TOOL, program).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    registration.dispose().await;
    assert!(weak.upgrade().is_none());
    let replacement = mount_ptc(
        &kernel,
        Arc::new(|_| panic!("stale request reached replacement")),
    )
    .await;
    assert!(original.call(RUN_CODE_TOOL, program).await.is_err());
    replacement.dispose().await;
}
