#![cfg(feature = "in-host")]

use std::sync::Arc;

use agistack_adapters_cua::MockCuaProvider;
use agistack_cua_plugin::{CuaPlugin, PLUGIN_ID};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext, RouteAuthMode, RuntimeResult,
};
use serde_json::{json, Value};

const DECISION: &str = "/access/decision";
const NOTES: &str = "com.demo.Notes";

async fn request(
    kernel: &HostKernel,
    principal: PrincipalContext,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let method = if body.is_null() { "GET" } else { "POST" };
    let route = kernel
        .routes()
        .match_route(PLUGIN_ID, method, path)
        .unwrap();
    assert_eq!(route.info.auth, RouteAuthMode::Required);
    if method == "POST" {
        assert_eq!(
            route.info.permission.as_deref(),
            Some("agistack.cua:manage")
        );
    }
    let res = (route.handler)(PluginHttpRequest {
        method: method.into(),
        plugin_id: PLUGIN_ID.into(),
        relative_path: path.into(),
        full_path: format!("/api/v1/p/{PLUGIN_ID}{path}"),
        path_params: Default::default(),
        query: Default::default(),
        headers: Default::default(),
        body: serde_json::to_vec(&body).unwrap(),
        principal,
        trace_id: "cua-test".into(),
    })
    .await;
    (
        res.status,
        serde_json::from_slice(res.body.as_bytes().unwrap()).unwrap(),
    )
}

async fn owner(kernel: &HostKernel, path: &str, body: Value) -> Value {
    let (status, response) = request(kernel, PrincipalContext::local_desktop(), path, body).await;
    assert_eq!(status, 200, "{response}");
    response
}

async fn invoke(kernel: &HostKernel, method: &str, params: Value) -> RuntimeResult<Value> {
    kernel
        .events()
        .request(EventEnvelope::new(
            "tools.invoke.cua",
            "test",
            &PrincipalContext::local_desktop(),
            json!({"session_id":"permissions", "arguments":{"method": method, "params":params}}),
        ))
        .await
}

async fn with_mock(profile: &str) -> (HostKernel, Arc<MockCuaProvider>) {
    let kernel = HostKernel::new(profile);
    let provider = Arc::new(MockCuaProvider::default());
    let plugin =
        CuaPlugin::with_provider_for_tests(Arc::new(WasmtimePtcRuntime::new()), provider.clone());
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    (kernel, provider)
}

#[tokio::test]
async fn explicit_managed_consent_permits_exact_id_then_denies_and_invalidates_handles() {
    let (kernel, provider) = with_mock("desktop").await;
    let select = |id: &str| invoke(&kernel, "getApp", json!({"selector":id}));
    let allow = json!({"id":NOTES,"decision":"always_allow"});
    assert!(select(NOTES)
        .await
        .unwrap_err()
        .to_string()
        .contains("APP_CONSENT_REQUIRED"));
    assert_eq!(
        request(
            &kernel,
            PrincipalContext::anonymous("default"),
            DECISION,
            allow.clone()
        )
        .await
        .0,
        403
    );
    assert_eq!(
        owner(&kernel, DECISION, allow).await["grants"][0]["id"],
        NOTES
    );
    assert!(select("Notes").await.is_err());
    assert!(select("com.demo.Notes2").await.is_err());
    assert!(provider.dispatched_methods().is_empty());

    let handle = select(NOTES).await.unwrap()["output"]["appHandle"].clone();
    let windows = || invoke(&kernel, "listWindows", json!({"appHandle":handle}));
    assert!(windows().await.is_ok());
    let denied = owner(
        &kernel,
        DECISION,
        json!({"id":NOTES,"decision":"always_deny"}),
    )
    .await;
    assert_eq!(denied["grants"], json!([]));
    assert_eq!(denied["refusals"][0]["id"], NOTES);
    assert!(select(NOTES)
        .await
        .unwrap_err()
        .to_string()
        .contains("APP_ACCESS_DENIED"));
    assert!(windows().await.is_err());
    owner(&kernel, "/access/retry-approval", json!({"id":NOTES})).await;
    assert!(select(NOTES)
        .await
        .unwrap_err()
        .to_string()
        .contains("APP_CONSENT_REQUIRED"));
    owner(
        &kernel,
        DECISION,
        json!({"id":NOTES,"decision":"always_allow"}),
    )
    .await;
    assert!(
        windows().await.is_err(),
        "a newly granted app must still need a fresh handle"
    );
    assert!(select(NOTES).await.is_ok());
    owner(&kernel, "/access/revoke", json!({"id":NOTES})).await;
    assert!(select(NOTES).await.is_err());
    kernel.dispose().await;
}

#[tokio::test]
async fn malformed_or_forbidden_selectors_cannot_create_a_grant() {
    let (kernel, _) = with_mock("desktop").await;
    for (id, expected) in [
        ("", 400),
        ("Notes", 400),
        ("com..Notes", 400),
        ("com.demo.*", 400),
        ("/tmp/Notes.app", 400),
        (" com.demo.Notes", 400),
        ("com.apple.KeychainAccess", 403),
        ("COM.APPLE.PASSWORDS", 403),
        ("com.apple.systempreferences", 403),
    ] {
        let body = json!({"id":id,"decision":"always_allow"});
        assert_eq!(
            request(&kernel, PrincipalContext::local_desktop(), DECISION, body)
                .await
                .0,
            expected,
            "{id}"
        );
    }
    for body in [
        json!({"id":NOTES}),
        json!({"id":NOTES, "decision":"allow"}),
        json!({"id":NOTES,"decision":"always_allow","attributes":{"name":"Notes"}}),
    ] {
        assert_eq!(
            request(&kernel, PrincipalContext::local_desktop(), DECISION, body)
                .await
                .0,
            400
        );
    }
    assert_eq!(
        owner(&kernel, "/access/applications", Value::Null).await["grants"],
        json!([])
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn desktop_policy_and_grant_survive_remount_but_are_never_loaded_in_cloud() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("permissions.json");
    let run = async |profile: &str| {
        let kernel = HostKernel::new(profile);
        let plugin = CuaPlugin::new(path.clone(), Arc::new(WasmtimePtcRuntime::new()));
        kernel
            .mount_plugin(Arc::new(plugin), None, None)
            .await
            .unwrap();
        kernel
    };
    let input = "/access/system-input";
    let apps = "/access/applications";
    let allow = json!({"id":NOTES,"decision":"always_allow"});
    let first = run("desktop").await;
    assert_eq!(owner(&first, input, Value::Null).await["blocked"], true);
    owner(&first, input, json!({"blocked":false})).await;
    owner(&first, DECISION, allow.clone()).await;
    first.dispose().await;
    let cloud = run("cloud").await;
    assert_eq!(owner(&cloud, apps, Value::Null).await["grants"], json!([]));
    assert_eq!(owner(&cloud, input, Value::Null).await["writable"], false);
    let sys = owner(&cloud, "/access/system", Value::Null).await;
    assert_eq!(sys["helper_available"], false);
    assert_eq!(sys["supports_system_input"], false);
    assert_eq!(sys["platform"], "unsupported");
    assert_eq!(
        request(&cloud, PrincipalContext::local_desktop(), DECISION, allow)
            .await
            .0,
        403
    );
    cloud.dispose().await;
    let second = run("desktop").await;
    assert_eq!(owner(&second, input, Value::Null).await["blocked"], false);
    assert_eq!(
        owner(&second, apps, Value::Null).await["grants"][0]["id"],
        NOTES
    );
    second.dispose().await;
}

#[tokio::test]
async fn cloud_cannot_dispatch_to_a_local_provider() {
    let (kernel, provider) = with_mock("cloud").await;
    assert!(invoke(&kernel, "listApps", json!({})).await.is_err());
    assert!(provider.dispatched_methods().is_empty());
    kernel.dispose().await;
}

#[tokio::test]
async fn plugin_quickjs_checks_consent_redacts_unselected_values_and_releases_on_failure() {
    let (kernel, provider) = with_mock("desktop").await;
    let run = |args: Value| {
        kernel.events().request(EventEnvelope::new(
            "tools.invoke.cua_run_code",
            "test",
            &PrincipalContext::local_desktop(),
            json!({"session_id":"permissions", "arguments":args}),
        ))
    };
    let code = r#"
        const app = await cua.getApp("com.demo.Notes");
        await app.typeText("for-the-editor-only");
        return (await app.getWindows()).length;
    "#;
    let err = run(json!({"code":code,"timeout_ms":"100"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("INVALID_PARAMS"));
    assert!(provider.dispatched_methods().is_empty());
    let denied = run(json!({"code":code})).await.unwrap_err();
    assert!(
        denied.to_string().contains("APP_CONSENT_REQUIRED"),
        "{denied}"
    );
    assert!(provider.dispatched_methods().is_empty());
    owner(
        &kernel,
        DECISION,
        json!({"id":NOTES,"decision":"always_allow"}),
    )
    .await;
    let success = run(json!({"code":code})).await.unwrap();
    assert_eq!(success["output"]["result"], 1);
    assert_eq!(success["output_truncated"], false);
    let summary = success.to_string();
    assert!(summary.contains("typeText"));
    assert!(!summary.contains("for-the-editor-only"));
    assert!(!summary.contains("Main Window"));
    let err = run(json!({"code":r#"
        const app = await cua.getApp("com.demo.Notes");
        await app.sendKeyEvent("Shift", "down");
        throw new Error("test interruption");
    "#}))
    .await
    .unwrap_err();
    assert!(err.to_string().contains("test interruption"), "{err}");
    assert_eq!(
        provider.dispatched_methods().last().unwrap(),
        "releaseHeldInputs"
    );
    assert_eq!(
        invoke(&kernel, "getHeldInputs", json!({})).await.unwrap()["output"]["held"],
        json!([])
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn caller_cannot_borrow_another_sessions_app_handles_or_reset_it() {
    let (kernel, _) = with_mock("desktop").await;
    owner(
        &kernel,
        DECISION,
        json!({"id":NOTES,"decision":"always_allow"}),
    )
    .await;
    let handle = invoke(&kernel, "getApp", json!({"selector":NOTES}))
        .await
        .unwrap()["output"]["appHandle"]
        .clone();
    let mut principal = PrincipalContext::anonymous("default");
    principal.user_id = "session:other".into();
    principal.auth_method = "session_tool".into();
    principal.role = "member".into();
    let call = |tool: &str, args: Value| {
        kernel.events().request(EventEnvelope::new(
            format!("tools.invoke.{tool}"),
            "agistack.agent-runtime",
            &principal,
            json!({"session_id":"permissions","tool":tool,"arguments":args}),
        ))
    };
    let read = json!({"method":"listWindows","params":{"appHandle":handle}});
    assert!(call("cua", read.clone()).await.is_err());
    assert!(call("cua_run_code", json!({"code":"return 1;"}))
        .await
        .is_err());
    assert!(call("cua_reset", json!({})).await.is_err());
    assert!(invoke(&kernel, "listWindows", read["params"].clone())
        .await
        .is_ok());
    kernel.dispose().await;
}

#[tokio::test]
async fn malformed_reset_never_falls_back_to_the_default_session() {
    let (kernel, provider) = with_mock("desktop").await;
    for body in [
        json!({"session_id": 42}),
        json!({"session_id": ""}),
        json!({"session_id":"bad/name"}),
        json!({"sessionId":"mistyped"}),
        json!([]),
    ] {
        let (status, _) = request(&kernel, PrincipalContext::local_desktop(), "/reset", body).await;
        assert_eq!(status, 400);
    }
    assert!(provider.dispatched_methods().is_empty());
    assert_eq!(
        owner(&kernel, "/reset", json!({})).await["session_id"],
        "default"
    );
    kernel.dispose().await;
}

fn deletion(session: &str) -> EventEnvelope {
    use agistack_agent_runtime_contracts::{AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_SESSION_DELETED};
    let mut principal = PrincipalContext::anonymous("default");
    principal.user_id = format!("session:{session}");
    principal.auth_method = "session_tool".into();
    principal.role = "member".into();
    EventEnvelope::new(
        TOPIC_AGENT_SESSION_DELETED,
        AGENT_RUNTIME_PLUGIN_ID,
        &principal,
        json!({"session_id":session,"tenant_id":"default"}),
    )
}

#[tokio::test]
async fn authenticated_deletion_cleans_only_the_deleted_session() {
    let (kernel, provider) = with_mock("desktop").await;
    owner(
        &kernel,
        DECISION,
        json!({"id":NOTES,"decision":"always_allow"}),
    )
    .await;
    let run = |sid: &str, method: &str, params: Value| {
        kernel.events().request(EventEnvelope::new(
            "tools.invoke.cua",
            "test",
            &PrincipalContext::local_desktop(),
            json!({"session_id":sid,"arguments":{"method":method,"params":params}}),
        ))
    };
    let mut handles = vec![];
    for id in ["first", "second"] {
        let selected = run(id, "getApp", json!({"selector":NOTES})).await.unwrap();
        let handle = selected["output"]["appHandle"].clone();
        run(
            id,
            "sendKeyEvent",
            json!({"appHandle":handle,"key":"Shift","direction":"down"}),
        )
        .await
        .unwrap();
        handles.push(handle);
    }
    let good = deletion("first");
    let mut wrong_source = good.clone();
    wrong_source.source_plugin = "unrelated".into();
    let mut wrong_caller = good.clone();
    wrong_caller.user_id = "session:second".into();
    let mut wrong_tenant = good.clone();
    wrong_tenant.payload["tenant_id"] = json!("other");
    let mut cross_tenant = wrong_tenant.clone();
    cross_tenant.tenant_id = "other".into();
    let mut wrong_auth = good.clone();
    wrong_auth.caller_auth_method = "none".into();
    let mut privileged = good.clone();
    privileged.caller_superadmin = true;
    for fake in [
        wrong_source,
        wrong_caller,
        wrong_tenant,
        cross_tenant,
        wrong_auth,
        privileged,
        deletion("bad/id"),
    ] {
        kernel.events().publish(fake).await;
    }
    assert!(!provider
        .dispatched_methods()
        .iter()
        .any(|name| name == "releaseHeldInputs"));
    kernel.events().publish(good).await;
    assert_eq!(
        provider.dispatched_methods().last().unwrap(),
        "releaseHeldInputs"
    );
    assert!(run("first", "listWindows", json!({"appHandle":handles[0]}))
        .await
        .is_err());
    assert!(
        run("second", "listWindows", json!({"appHandle":handles[1]}))
            .await
            .is_ok()
    );
    assert_eq!(
        run("first", "getHeldInputs", json!({})).await.unwrap()["output"]["held"],
        json!([])
    );
    assert_eq!(
        run("second", "getHeldInputs", json!({})).await.unwrap()["output"]["held"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        owner(&kernel, "/access/applications", Value::Null).await["grants"][0]["id"],
        NOTES
    );
    kernel.dispose().await;
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_an_unused_session_never_starts_the_helper() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let helper = dir.path().join("helper");
    std::fs::write(&helper, "#!/bin/sh\n: > \"$0.started\"\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let kernel = HostKernel::new("desktop");
    let plugin = CuaPlugin::new(
        dir.path().join("permissions.json"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    kernel
        .mount_plugin(Arc::new(plugin), Some(json!({"helper_bin":helper})), None)
        .await
        .unwrap();
    assert_eq!(kernel.events().publish(deletion("unused")).await, 1);
    assert!(!dir.path().join("helper.started").exists());
    kernel.dispose().await;
}
