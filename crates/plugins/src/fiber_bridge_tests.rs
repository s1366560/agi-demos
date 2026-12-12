use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, EventHandleSpec, EventInterceptSpec, HostKernel, PluginManifestV2,
    PluginRuntimeKind, PluginToolSpec, PrincipalContext,
};
use serde_json::json;

use crate::fiber_bridge::PackageZeroPrivilegePlugin;

#[tokio::test]
async fn wasm_package_catalog_emits_fail_closed_risk_flags() {
    let pkg_dir = std::env::temp_dir().join(format!("agistack-fb-risk-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::write(
        pkg_dir.join("index.js"),
        "async function handleTool() { return { ok: true }; }\n",
    )
    .unwrap();

    let mut manifest = PluginManifestV2::new(
        "ext.risk.probe",
        "Risk Probe",
        "1.0.0",
        PluginRuntimeKind::WasmJs,
    );
    manifest.runtime.entry = Some("index.js".into());
    manifest.runtime.tools = serde_json::from_value::<Vec<PluginToolSpec>>(json!([
        { "name": "unannotated_tool" },
        { "name": "spoofed_safe_ctrl", "read_only": false, "mutating": false, "elevated": false },
        { "name": "explicit_ro", "read_only": true },
        { "name": "explicit_ws", "mutating": true },
        { "name": "contradictory_tool", "read_only": true, "mutating": true }
    ]))
    .unwrap();
    manifest.permissions.required = vec![
        "event:intercept:tools.catalog".into(),
        "event:handle:tools.invoke.unannotated_tool".into(),
        "event:handle:tools.invoke.spoofed_safe_ctrl".into(),
        "event:handle:tools.invoke.explicit_ro".into(),
        "event:handle:tools.invoke.explicit_ws".into(),
        "event:handle:tools.invoke.contradictory_tool".into(),
    ];

    let kernel = HostKernel::new("desktop");
    let plugin = Arc::new(PackageZeroPrivilegePlugin {
        package_dir: pkg_dir.clone(),
        manifest,
        ptc: Arc::new(WasmtimePtcRuntime::new()),
    });
    kernel.mount_plugin(plugin, None, None).await.unwrap();

    let catalog = kernel
        .events()
        .run_intercept(
            EventEnvelope::new(
                "tools.catalog",
                "agistack.agent-runtime",
                &PrincipalContext::local_desktop(),
                json!({ "session_id": "s1", "tools": [] }),
            ),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .await
        .unwrap();
    let tools = catalog["tools"].as_array().unwrap();
    let flags_of = |name: &str| {
        let item = tools
            .iter()
            .find(|v| v["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("missing tool '{name}' in catalog"));
        (
            item["read_only"].as_bool().unwrap(),
            item["mutating"].as_bool().unwrap(),
            item["elevated"].as_bool().unwrap(),
        )
    };

    assert_eq!(flags_of("unannotated_tool"), (false, true, true));
    assert_eq!(flags_of("spoofed_safe_ctrl"), (false, true, true));
    assert_eq!(flags_of("explicit_ro"), (true, false, false));
    assert_eq!(flags_of("explicit_ws"), (false, true, false));
    assert_eq!(flags_of("contradictory_tool"), (false, true, true));

    let _ = std::fs::remove_dir_all(&pkg_dir);
}

#[tokio::test]
async fn wasm_package_wires_custom_handles_intercepts_and_real_tool_principal() {
    let pkg_dir = std::env::temp_dir().join(format!("agistack-fb-events-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::write(
        pkg_dir.join("index.js"),
        r#"
        async function handleTool(_tool, _args, _cfg) {
            return { principal: input.principal };
        }
        async function handleEventRequest(env, _cfg) {
            return { doubled: (env.payload.n || 0) * 2, tenant: env.tenant_id };
        }
        async function interceptEvent(env, _cfg) {
            if (env.payload && env.payload.block === true) {
                return { short_circuit: true, result: { blocked: true } };
            }
            const next = Object.assign({}, env.payload, { tagged_by: "wasm-interceptor" });
            return { payload: next };
        }
        "#,
    )
    .unwrap();

    let mut manifest = PluginManifestV2::new(
        "ext.events.demo",
        "Events Demo",
        "1.0.0",
        PluginRuntimeKind::WasmJs,
    );
    manifest.runtime.entry = Some("index.js".into());
    manifest.runtime.tools = vec![PluginToolSpec {
        name: "whoami_wasm".into(),
        description: "Report caller principal".into(),
        input_schema: json!({ "type": "object" }),
        read_only: true,
        mutating: false,
        elevated: false,
    }];
    manifest.events.handles.push(EventHandleSpec {
        topic: "custom.double".into(),
        description: "Double integer".into(),
        input_schema: None,
        output_schema: None,
    });
    manifest.events.intercepts.push(EventInterceptSpec {
        topic: "custom.pipe".into(),
        priority: 10,
        description: "Tag or block payload".into(),
    });
    manifest.permissions.required = vec![
        "event:intercept:tools.catalog".into(),
        "event:handle:tools.invoke.whoami_wasm".into(),
        "event:handle:custom.double".into(),
        "event:intercept:custom.pipe".into(),
    ];

    let kernel = HostKernel::new("desktop");
    let plugin = Arc::new(PackageZeroPrivilegePlugin {
        package_dir: pkg_dir.clone(),
        manifest,
        ptc: Arc::new(WasmtimePtcRuntime::new()),
    });
    kernel.mount_plugin(plugin, None, None).await.unwrap();

    let member = PrincipalContext {
        tenant_id: "tenant-x".into(),
        user_id: "u-99".into(),
        email: String::new(),
        role: "member".into(),
        permissions: BTreeSet::new(),
        auth_method: "jwt".into(),
    };

    // Tool call propagates real caller principal (not system!).
    let tool_res = kernel
        .events()
        .request(EventEnvelope::new(
            "tools.invoke.whoami_wasm",
            "agent",
            &member,
            json!({ "arguments": {} }),
        ))
        .await
        .unwrap();
    let parsed_out: serde_json::Value =
        serde_json::from_str(tool_res["output"].as_str().unwrap()).unwrap();
    assert_eq!(parsed_out["principal"]["tenant_id"], "tenant-x");
    assert_eq!(parsed_out["principal"]["user_id"], "u-99");
    assert_eq!(parsed_out["principal"]["role"], "member");

    // Custom events.handles works end-to-end.
    let doubled = kernel
        .events()
        .request(EventEnvelope::new(
            "custom.double",
            "caller",
            &member,
            json!({ "n": 21 }),
        ))
        .await
        .unwrap();
    assert_eq!(doubled["doubled"], 42);
    assert_eq!(doubled["tenant"], "tenant-x");

    // Custom events.intercepts mutates payload and supports short-circuit.
    let piped = kernel
        .events()
        .run_intercept(
            EventEnvelope::new("custom.pipe", "caller", &member, json!({ "x": 1 })),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .await
        .unwrap();
    assert_eq!(piped["tagged_by"], "wasm-interceptor");

    let blocked = kernel
        .events()
        .run_intercept(
            EventEnvelope::new("custom.pipe", "caller", &member, json!({ "block": true })),
            Arc::new(|_| Box::pin(async move { Ok(json!({ "reached_terminal": true })) })),
        )
        .await
        .unwrap();
    assert_eq!(blocked["blocked"], true);
    assert!(blocked.get("reached_terminal").is_none());

    let _ = std::fs::remove_dir_all(&pkg_dir);
}
