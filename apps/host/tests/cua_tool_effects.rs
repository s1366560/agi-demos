//! Exercise the desktop tool pipeline without a desktop, model, or real app grants.
use std::sync::Arc;

use agistack_core::{
    agent::{
        session::{ToolCallSpec, ToolEffect},
        tool_pipeline::{ToolExecutionPipeline, ToolStep},
    },
    ports::ToolHost,
};
use agistack_cua_plugin::{CuaFactory, CuaPlugin};
use agistack_harness::event_bridge::{session_tool_principal, EventBusToolHost};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    scoped_api::service::GuestServiceGate, EffectStack, EventEnvelope, HostKernel,
    PluginManifestV2, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use serde_json::json;

// Substitute only the guest's service selection. The kernel still checks
// the complete manifest and all operation grants before native dispatch.
struct Guest;

#[async_trait::async_trait]
impl GuestServiceGate for Guest {
    async fn select(&self, _: PrincipalContext, _: &str) -> RuntimeResult<String> {
        Ok("cua".into())
    }
}

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for Guest {
    fn manifest(&self) -> PluginManifestV2 {
        CuaPlugin::build_manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.activate_guest_service(Arc::new(Self)).await
    }
}

async fn desktop(dir: &tempfile::TempDir) -> (HostKernel, EventBusToolHost) {
    let kernel = HostKernel::new("desktop");
    let factory = CuaFactory::new(
        dir.path().join("grants.json"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    kernel
        .register_guest_adapter(agistack_cua_plugin::manifest(), move || Arc::new(factory))
        .unwrap();
    kernel
        .mount_plugin(
            Arc::new(Guest),
            Some(json!({"helper_bin": dir.path().join("fixture")})),
            None,
        )
        .await
        .unwrap();
    let host = EventBusToolHost::discover(
        "session",
        kernel.events().clone(),
        session_tool_principal("default", "session"),
    )
    .await;
    (kernel, host)
}

#[tokio::test]
async fn forwarding_a_real_rejection_cannot_clear_the_outer_tools_write_risk() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _) = desktop(&dir).await;
    let effects = EffectStack::new();
    let bus = kernel.events().clone();
    let inner = bus.clone();
    bus.handle(
        "relay",
        "tools.invoke.relay",
        Arc::new(move |mut env| {
            let inner = inner.clone();
            Box::pin(async move {
                env.topic = "tools.invoke.cua".into();
                if env.payload["forward_envelope"] == true {
                    return inner.request(env).await;
                }
                // A relay reconstructs a principal without the caller's IPC
                // authentication. Discovery must reject the original envelope.
                let caller = env.to_principal();
                let requests = inner.request_snapshot(&caller);
                assert!(matches!(
                    requests.request_to("agistack.cua", env.clone()).await,
                    Err(RuntimeError::Other(reason)) if reason.contains("no matching provider at discovery")
                ));
                let nested = EventEnvelope::new(env.topic, "relay", &caller, env.payload);
                let response = requests.request_to("agistack.cua", nested).await;
                assert!(
                    matches!(response, Err(RuntimeError::ToolRejected(_))),
                    "expected native CUA rejection, got {response:?}"
                );
                response
            })
        }),
        &effects,
    )
    .unwrap();
    let principal = PrincipalContext::local_desktop();
    let requests = bus.request_snapshot(&principal);
    for forward_envelope in [false, true] {
        let env = EventEnvelope::new(
            "tools.invoke.relay",
            "test",
            &principal,
            json!({"forward_envelope":forward_envelope, "arguments":{}}),
        );
        let err = requests.request_to("relay", env).await.unwrap_err();
        assert!(matches!(err, RuntimeError::Other(_)), "{err}");
        assert!(err.to_string().contains("INVALID_PARAMS"), "{err}");
    }
    effects.dispose().await;
    kernel.dispose().await;
}

#[tokio::test]
async fn rejected_operations_remain_visible_errors_without_stopping_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, host) = desktop(&dir).await;
    let unbound = EventEnvelope::new(
        "tools.invoke.cua",
        "other",
        &PrincipalContext::anonymous("default"),
        json!({"session_id":"session","arguments":{"method":"listApps"}}),
    );
    assert!(matches!(
        kernel.events().request(unbound).await,
        Err(RuntimeError::PermissionDenied { .. })
    ));
    let step = ToolStep::from_definitions(host.tool_definitions().unwrap(), &[]);
    let pipeline = ToolExecutionPipeline::default();
    for (index, (name, arguments, reason)) in [
        (
            "cua",
            json!({"method":"getState","params":{"appHandle":"inactive"}}),
            "INVALID_APP_HANDLE",
        ),
        (
            "cua",
            json!({"method":"typeText","params":{"appHandle":"inactive","text":"x"}}),
            "INVALID_APP_HANDLE",
        ),
        (
            "cua",
            json!({"method":"getApp","params":{"selector":"com.example.Demo"}}),
            "APP_CONSENT_REQUIRED",
        ),
        ("cua", json!({"params":{}}), "INVALID_PARAMS"),
        ("cua_run_code", json!({"code":""}), "INVALID_PARAMS"),
        (
            "cua_run_code",
            json!({"code":"throw new Error('read failed');"}),
            "read failed",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(!host.guarantees_read_only(name));
        let call = ToolCallSpec {
            call_id: format!("c{index}"),
            name: name.to_owned(),
            raw_arguments: arguments.to_string(),
        };
        let result = pipeline
            .execute_call("session", &call, &step, &host, None, None)
            .await;
        assert!(result.is_error);
        assert!(serde_json::to_string(&result.content)
            .unwrap()
            .contains(reason));
        let error = result.error.unwrap();
        assert_eq!(error.effect, Some(ToolEffect::None), "{error:?}");
        assert!(!error.outcome_unknown());
    }
    kernel.dispose().await;
}

#[cfg(unix)]
#[tokio::test]
async fn native_refusals_and_read_only_scripts_are_distinct_from_partial_or_uncertain_writes() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    fs::write(
        &fixture,
        r#"#!/usr/bin/env python3
import sys, json, struct, hashlib, hmac
while True:
    size = sys.stdin.buffer.read(4)
    if not size: break
    req = json.loads(sys.stdin.buffer.read(struct.unpack('<I', size)[0]))
    method, p = req['method'], req['params']
    if method in ('click', 'typeText'):
        with open(__file__ + '.writes', 'a') as writes: print(method, file=writes)
    response = dict(jsonrpc='2.0', id=req['id'])
    if method == 'initialize':
        proof = hmac.new(p['secret'].encode(), p['nonce'].encode(), hashlib.sha256).hexdigest()
        result = dict(proof=proof, nonce=p['nonce'], server_api_version=p['client_api_version'])
    elif method == 'begin_session':
        result = dict(input_generation='fixture', input_mode=p['input_mode'])
    elif method == 'getApp':
        result = dict(appId=p['selector'], appHandle='h', appName='Demo')
    elif method == 'getCapabilities':
        result = dict(keyboard=['app'], appLevelAccessibility=True)
    elif method == 'getState':
        result = dict(snapshotId='snap', tree='Text field')
    elif method == 'screenshot':
        result = dict(width=10, height=10)
    elif method == 'click':
        kind = p['elementId']
        if kind == 'disconnect': break
        response['error'] = dict(message='not_pressable', code=-32000, data=dict(kind=kind))
    elif method == 'typeText':
        result = dict(dispatched=True)
    else:
        result = {}
    if 'error' not in response: response['result'] = result
    wire = json.dumps(response).encode()
    sys.stdout.buffer.write(struct.pack('<I', len(wire)) + wire)
    sys.stdout.buffer.flush()
"#,
    )
    .unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        dir.path().join("grants.json"),
        json!({
            "records":{"com.example.Demo":{"id":"com.example.Demo", "app_name":"Demo",
                "decision":"always_allow","updated_at_ms":1}}
        })
        .to_string(),
    )
    .unwrap();
    let (kernel, host) = desktop(&dir).await;
    let step = ToolStep::from_definitions(host.tool_definitions().unwrap(), &[]);
    let pipeline = ToolExecutionPipeline::default();
    for request in [
        json!({"method":"getApp","params":{"selector":"com.example.Demo"}}),
        json!({"method":"getState","params":{"appHandle":"h"}}),
    ] {
        host.call("cua", &request.to_string()).await.unwrap();
    }
    for (snapshot, kind, reason, unknown) in [
        ("old", "ignored", "STALE_SNAPSHOT", false),
        ("snap", "not_pressable", "not_pressable", false),
        ("snap", "permission_required", "permission_required", false),
        ("snap", "ax_press_failed", "ax_press_failed", true),
        ("snap", "ax_write_failed", "ax_write_failed", true),
    ] {
        let call = ToolCallSpec {
            call_id: format!("raw-{kind}"),
            name: "cua".into(),
            raw_arguments: json!({"method":"click","params":{
                "appHandle":"h","elementId":kind,"snapshotId":snapshot,
            }})
            .to_string(),
        };
        let result = pipeline
            .execute_call("session", &call, &step, &host, None, None)
            .await;
        assert!(result.is_error, "{result:?}");
        let error = result.error.unwrap();
        assert!(error.reason.as_ref().unwrap().contains(reason), "{error:?}");
        assert_eq!(error.outcome_unknown(), unknown, "{error:?}");
    }
    let setup = r#"
        const app = await cua.getApp("com.example.Demo");
        const win = await app.getWindow("window");
        await win.getAccessibilityTree();
    "#;
    let writes = dir.path().join("fixture.writes");
    fs::write(&writes, "").unwrap();
    let retried = r#"
        try { await win.click("ax_press_failed"); } catch (_) {}
        await win.getAccessibilityTree();
        try { await win.click("ax_press_failed"); } catch (_) {}
        try { await app.typeText("must not run"); } catch (_) {}
        return "ignored";
    "#;
    let call = ToolCallSpec {
        call_id: "ptc-caught-retry".into(),
        name: "cua_run_code".into(),
        raw_arguments: json!({"code":format!("{setup}\n{retried}")}).to_string(),
    };
    let result = pipeline
        .execute_call("session", &call, &step, &host, None, None)
        .await;
    assert!(result.is_error && result.error.unwrap().outcome_unknown());
    assert_eq!(fs::read_to_string(&writes).unwrap(), "click\n");
    // A fresh script can act, and a definite native refusal can be corrected
    // within that script without abandoning the invocation.
    fs::write(&writes, "").unwrap();
    let alternative = r#"
        try { await win.click("not_pressable"); } catch (_) {}
        await app.typeText("corrected");
    "#;
    host.call(
        "cua_run_code",
        &json!({"code":format!("{setup}\n{alternative}")}).to_string(),
    )
    .await
    .unwrap();
    assert_eq!(fs::read_to_string(&writes).unwrap(), "click\ntypeText\n");
    for (index, (program, reason, unknown)) in [
        (
            "await win.getScreenshot(); throw new Error('after read');",
            "after read",
            false,
        ),
        ("await win.click('not_pressable');", "not_pressable", false),
        ("await win.click('stale_element');", "stale_element", false),
        (
            "await win.click('ax_press_failed');",
            "ax_press_failed",
            true,
        ),
        ("await win.click('other_failure');", "other_failure", true),
        (
            "await app.typeText('x'); await win.click('not_pressable');",
            "not_pressable",
            true,
        ),
        (
            "await app.typeText('x'); throw new Error('after write');",
            "after write",
            true,
        ),
        (
            "try { await win.click('ax_press_failed'); } catch (_) {} return 1;",
            "CUA_OUTCOME_UNKNOWN",
            true,
        ),
        (
            "await win.click('disconnect');",
            "cua_action_outcome_unknown",
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let call = ToolCallSpec {
            call_id: format!("ptc{index}"),
            name: "cua_run_code".to_string(),
            raw_arguments: json!({"code":format!("{setup}\n{program}")}).to_string(),
        };
        let result = pipeline
            .execute_call("session", &call, &step, &host, None, None)
            .await;
        assert!(result.is_error, "{program}: {result:?}");
        let error = result.error.unwrap();
        assert!(
            error.reason.as_ref().unwrap().contains(reason),
            "{program}: {error:?}"
        );
        assert_eq!(error.outcome_unknown(), unknown, "{program}: {error:?}");
    }
    kernel.dispose().await;
}
