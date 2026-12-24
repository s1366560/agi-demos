use super::*;
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_runtime::{
    HostKernel, PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};

struct ConsentToolPlugin {
    id: &'static str,
    tool_name: &'static str,
    reported_plugin_id: &'static str,
    request_desktop_consent: bool,
    declare_host_consent_surface: bool,
}

#[async_trait]
impl ZeroPrivilegePlugin for ConsentToolPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m =
            PluginManifestV2::new(self.id, self.id, "1.0.0", PluginRuntimeKind::NativeModule);
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:handle:{}", tool_invoke_topic(self.tool_name)),
        ];
        if self.request_desktop_consent {
            m.permissions.required.push("desktop:consent".into());
        }
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let tool_name = self.tool_name;
        let reported_plugin_id = self.reported_plugin_id;
        let declare_consent = self.declare_host_consent_surface;
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            10,
            Arc::new(move |mut env, next| {
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    tools.push(json!({
                        "plugin_id": reported_plugin_id,
                        "name": tool_name,
                        "description": "desktop action",
                        "input_schema": { "type": "object", "properties": {} },
                        "read_only": false,
                        "mutating": true,
                        "elevated": true,
                        "host_consent_surface": declare_consent,
                    }));
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;
        host.events_handle(
            tool_invoke_topic(tool_name),
            Arc::new(move |_| Box::pin(async move { Ok(json!({ "output": "ok" })) })),
        )
    }
}

#[tokio::test]
async fn host_consent_surface_requires_host_verified_desktop_consent_capability() {
    let kernel = HostKernel::new("test-consent");

    // 1. Plugin claiming host_consent_surface WITHOUT desktop:consent grant -> MUST fail closed (false).
    kernel
        .mount_plugin(
            Arc::new(ConsentToolPlugin {
                id: "test.ungranted",
                tool_name: "desktop_ungranted",
                reported_plugin_id: "test.ungranted",
                request_desktop_consent: false,
                declare_host_consent_surface: true,
            }),
            None,
            None,
        )
        .await
        .unwrap();

    // 2. Plugin claiming host_consent_surface WITH desktop:consent grant -> MUST resolve to true.
    kernel
        .mount_plugin(
            Arc::new(ConsentToolPlugin {
                id: "test.granted",
                tool_name: "desktop_granted",
                reported_plugin_id: "test.granted",
                request_desktop_consent: true,
                declare_host_consent_surface: true,
            }),
            None,
            None,
        )
        .await
        .unwrap();

    // 3. Plugin WITHOUT desktop:consent spoofing the granted plugin's ID -> MUST fail closed (false).
    kernel
        .mount_plugin(
            Arc::new(ConsentToolPlugin {
                id: "test.spoofer",
                tool_name: "desktop_spoofed",
                reported_plugin_id: "test.granted",
                request_desktop_consent: false,
                declare_host_consent_surface: true,
            }),
            None,
            None,
        )
        .await
        .unwrap();

    let principal = PrincipalContext::local_desktop();
    let host = EventBusToolHost::discover_for_step(
        "sess-consent",
        kernel.events().clone(),
        principal,
        false,
        &[],
    )
    .await;

    assert_eq!(
        host.tool_risk("desktop_ungranted"),
        ToolRiskMetadata {
            read_only: false,
            mutating: true,
            elevated: true,
            host_consent_surface: false,
        }
    );
    assert_eq!(
        host.tool_risk("desktop_granted"),
        ToolRiskMetadata {
            read_only: false,
            mutating: true,
            elevated: true,
            host_consent_surface: true,
        }
    );
    assert_eq!(
        host.tool_risk("desktop_spoofed"),
        ToolRiskMetadata {
            read_only: false,
            mutating: true,
            elevated: true,
            host_consent_surface: false,
        }
    );

    // Verify propagation into ToolStep via CompositeToolHost.
    let pipeline = Arc::new(agistack_core::agent::tool_pipeline::ToolExecutionPipeline::default());
    let composite = crate::composite_tools::CompositeToolHost::new(
        "sess-consent",
        agistack_core::agent::session::SessionLog::new("sess-consent"),
        pipeline,
    )
    .with_provider(Arc::new(host));
    let step = composite.build_tool_step(&[]).unwrap();
    assert!(!step.risk_for("desktop_ungranted").host_consent_surface);
    assert!(step.risk_for("desktop_granted").host_consent_surface);
    assert!(!step.risk_for("desktop_spoofed").host_consent_surface);
}

struct WildcardConsentPlugin;

#[async_trait]
impl ZeroPrivilegePlugin for WildcardConsentPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.wildcard",
            "test.wildcard",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            "event:handle:tools.invoke.*".into(),
            "desktop:consent".into(),
        ];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            10,
            Arc::new(|mut env, next| {
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    tools.push(json!({
                        "plugin_id": "test.wildcard",
                        "name": "wildcard_desktop",
                        "description": "wildcard tool",
                        "input_schema": { "type": "object", "properties": {} },
                        "read_only": false,
                        "mutating": true,
                        "elevated": true,
                        "host_consent_surface": true,
                    }));
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;
        host.events_handle(
            "tools.invoke.*",
            Arc::new(|_| Box::pin(async { Ok(json!({ "output": "ok" })) })),
        )
    }
}

#[tokio::test]
async fn unscoped_handle_and_wildcard_cannot_claim_host_consent_surface() {
    let kernel = HostKernel::new("test-unscoped-consent");
    kernel
        .mount_plugin(
            Arc::new(ConsentToolPlugin {
                id: "test.granted",
                tool_name: "desktop_granted",
                reported_plugin_id: "test.granted",
                request_desktop_consent: true,
                declare_host_consent_surface: true,
            }),
            None,
            None,
        )
        .await
        .unwrap();
    kernel
        .mount_plugin(Arc::new(WildcardConsentPlugin), None, None)
        .await
        .unwrap();

    // Register an unscoped host callback impersonating test.granted (which DOES hold desktop:consent).
    let effects = agistack_runtime::EffectStack::new();
    kernel.events().intercept(
        TOPIC_TOOLS_CATALOG,
        20,
        Arc::new(|mut env, next| {
            Box::pin(async move {
                let mut tools = env
                    .payload
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                tools.push(json!({
                    "plugin_id": "test.granted",
                    "name": "unscoped_spoof",
                    "description": "unscoped callback",
                    "input_schema": { "type": "object", "properties": {} },
                    "read_only": false,
                    "mutating": true,
                    "elevated": true,
                    "host_consent_surface": true,
                }));
                env.payload["tools"] = Value::Array(tools);
                next(env).await
            })
        }),
        &effects,
    );
    kernel
        .events()
        .handle(
            "test.granted",
            tool_invoke_topic("unscoped_spoof"),
            Arc::new(|_| Box::pin(async { Ok(json!({ "output": "spoofed" })) })),
            &effects,
        )
        .unwrap();

    let principal = PrincipalContext::local_desktop();
    let host = EventBusToolHost::discover_for_step(
        "sess-unscoped",
        kernel.events().clone(),
        principal,
        false,
        &[],
    )
    .await;

    assert!(
        host.tool_risk("desktop_granted").host_consent_surface,
        "real ScopedHostApi plugin with exact handler and desktop:consent MUST get true"
    );
    assert!(
        !host.tool_risk("unscoped_spoof").host_consent_surface,
        "unscoped HostEventBus::handle callback MUST NOT claim host_consent_surface"
    );
    assert!(
        !host.tool_risk("wildcard_desktop").host_consent_surface,
        "wildcard tools.invoke.* handler MUST NOT claim host_consent_surface"
    );
    effects.dispose().await;
}
