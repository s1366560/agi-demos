//! DSH adapter regressions. All actions stay in process.
use agistack_adapters_cua::{
    dsh_engine::CuaEffects, validate_dsh_request, CuaAppDescriptor, CuaConsentChoice,
    CuaPermissionStore, CuaProvider, CuaProviderRegistry, DshCuaEngine, DshCuaError, DshCuaRequest,
    MockCuaProvider,
};
use agistack_cua_contracts::CuaSystemPermissionStateDto;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

fn req(method: &str, params: Value) -> DshCuaRequest {
    DshCuaRequest {
        method: method.into(),
        params,
    }
}

fn engine(provider: Arc<dyn CuaProvider>) -> DshCuaEngine {
    let reg = Arc::new(CuaProviderRegistry::new());
    reg.register("fixture", provider).unwrap();
    DshCuaEngine::new(reg, Arc::new(CuaPermissionStore::in_memory()), "")
}

fn grant(engine: &DshCuaEngine, app_id: &str, choice: CuaConsentChoice) {
    engine
        .permissions
        .record_decision(
            "s",
            &CuaAppDescriptor {
                id: app_id.into(),
                app_name: "Fixture".into(),
                executable_path: None,
                icon_target: None,
                attributes: Default::default(),
            },
            choice,
        )
        .unwrap();
}

#[tokio::test]
async fn reset_forgets_session_only_consent_and_keeps_saved_grants() {
    let engine = engine(Arc::new(MockCuaProvider::default()));
    grant(
        &engine,
        "com.example.Session",
        CuaConsentChoice::SessionOnly,
    );
    grant(&engine, "com.example.Saved", CuaConsentChoice::AlwaysAllow);
    let select = req("getApp", json!({"selector":"com.example.Session"}));
    let handle = engine.execute("s", &select).await.unwrap()["appHandle"].clone();
    engine.reset_session("s").await.unwrap();
    assert_eq!(
        engine
            .execute("s", &req("listWindows", json!({"appHandle":handle})))
            .await
            .unwrap_err()
            .code,
        "INVALID_APP_HANDLE"
    );
    assert_eq!(
        engine.execute("s", &select).await.unwrap_err().code,
        "APP_CONSENT_REQUIRED"
    );
    engine
        .execute("s", &req("getApp", json!({"selector":"com.example.Saved"})))
        .await
        .unwrap();
}

#[tokio::test]
async fn raw_element_operations_require_current_same_window_snapshot_in_same_session() {
    let mock = Arc::new(MockCuaProvider::default());
    let engine = engine(mock.clone()).with_unattended_consent(true);
    let selected = engine
        .execute("s", &req("getApp", json!({"selector":"com.example.App"})))
        .await
        .unwrap();
    let handle = selected["appHandle"].as_str().unwrap();
    let observe = req("getState", json!({"appHandle":handle,"windowId":"A"}));
    let first = engine.execute("s", &observe).await.unwrap();
    let second = engine.execute("s", &observe).await.unwrap();
    let action = |window, snapshot: &Value| {
        req(
            "invoke",
            json!({"appHandle":handle, "windowId":window, "elementId":"el-1", "snapshotId":snapshot}),
        )
    };
    let fresh = action("A", &second["snapshotId"]);
    assert_eq!(
        engine.execute("another", &fresh).await.unwrap_err().code,
        "INVALID_APP_HANDLE"
    );
    for request in [
        action("A", &first["snapshotId"]),
        action("B", &second["snapshotId"]),
        req(
            "invoke",
            json!({"appHandle":handle, "elementId":"el-1", "snapshotId":second["snapshotId"]}),
        ),
        req(
            "click",
            json!({"appHandle":handle,"windowId":"A","elementId":"el-1"}),
        ),
    ] {
        let err = engine.execute("s", &request).await.unwrap_err();
        assert_eq!(err.code, "STALE_SNAPSHOT");
        if request.params.get("windowId").is_none() {
            assert!(err.message.contains("windowId"));
        }
    }
    assert_eq!(
        mock.dispatched_methods(),
        ["getApp", "getState", "getState"]
    );
    engine.execute("s", &fresh).await.unwrap();
}

#[test]
fn invalid_input_shapes_do_not_silently_choose_defaults() {
    for (method, params) in [
        ("click", json!({"clickCount":0})),
        ("click", json!({"clickCount":4})),
        ("click", json!({"clickCount":1.2})),
        ("click", json!({"mouseButton":"extra"})),
        ("click", json!({"relative":"true"})),
        ("click", json!({"x":5})),
        ("mouseMove", json!({})),
        ("drag", json!({"fromX":4,"toX":0})),
        ("scroll", json!({"deltaLinesX":"invalid","deltaLinesY":1})),
        ("toggleMouse", json!({"direction":"left"})),
        ("sendKeyEvent", json!({"key":"a"})),
        ("sendKeyEvent", json!({"direction":"down"})),
        ("getState", json!({"maxElements":0})),
        ("invoke", json!({"elementId":"  "})),
        ("setValue", json!({"elementId":"el-1"})),
    ] {
        let request = req(method, params);
        assert_eq!(
            validate_dsh_request(&request, Default::default())
                .unwrap_err()
                .code,
            "INVALID_PARAMS",
            "{request:?}"
        );
    }
}

struct ReceiptProvider(Value);

#[async_trait]
impl CuaProvider for ReceiptProvider {
    fn provider_name(&self) -> &str {
        "receipt"
    }
    fn platform(&self) -> &str {
        "test"
    }
    async fn system_status(&self) -> CuaSystemPermissionStateDto {
        unreachable!()
    }
    async fn dispatch(&self, _: &str, req: &DshCuaRequest) -> Result<Value, DshCuaError> {
        match req.method.as_str() {
            "getApp" => Ok(json!({"appId":"com.example.App", "appHandle":"h"})),
            "sendKeyEvent" if req.params["direction"] == "down" => Ok(json!({"dispatched":true})),
            _ => Ok(self.0.clone()),
        }
    }
}

async fn receipt_engine(receipt: Value) -> DshCuaEngine {
    let engine = engine(Arc::new(ReceiptProvider(receipt))).with_unattended_consent(true);
    engine
        .execute("s", &req("getApp", json!({"selector":"com.example.App"})))
        .await
        .unwrap();
    engine
}

#[tokio::test]
async fn get_state_rejects_conflicting_echoes_without_installing_a_snapshot() {
    for (window, mut reply) in [
        (true, json!({"appHandle":"other","windowId":"w"})),
        (true, json!({"appHandle":"h","windowId":"other"})),
        (true, json!({"windowId":null})),
        (false, json!({"windowId":"w"})),
        (false, json!({"windowId":42})),
        (false, json!({"appHandle":null})),
    ] {
        reply["snapshotId"] = json!("new");
        let engine = receipt_engine(reply).await;
        engine
            .sessions
            .set_snapshot("s", "h", "old".into(), Some("w".into()));
        let mut params = json!({"appHandle":"h"});
        if window {
            params["windowId"] = json!("w");
        }
        let err = engine
            .execute("s", &req("getState", params))
            .await
            .unwrap_err();
        assert_eq!(err.code, "INVALID_PROVIDER_RESPONSE");
        let handle = engine.sessions.lookup_handle("s", "h").unwrap();
        assert!(handle.latest_snapshot_id.is_none());
        assert!(handle.latest_window_id.is_none());
    }
}

#[tokio::test]
async fn get_state_accepts_matching_and_omitted_echoes() {
    for (window, mut reply) in [
        (Some("w"), json!({"appHandle":"h","windowId":"w"})),
        (Some("w"), json!({})),
        (None, json!({"appHandle":"h","windowId":null})),
        (None, json!({})),
    ] {
        reply["snapshotId"] = json!("new");
        let engine = receipt_engine(reply.clone()).await;
        let mut params = json!({"appHandle":"h"});
        if let Some(window) = window {
            params["windowId"] = json!(window);
        }
        assert_eq!(
            engine.execute("s", &req("getState", params)).await.unwrap(),
            reply
        );
        let handle = engine.sessions.lookup_handle("s", "h").unwrap();
        assert_eq!(handle.latest_snapshot_id.as_deref(), Some("new"));
        assert_eq!(handle.latest_window_id.as_deref(), window);
    }
}

#[tokio::test]
async fn invalid_write_receipts_block_replay_but_do_not_change_read_results() {
    for receipt in [
        Value::Null,
        json!(false),
        json!({"dispatched":false}),
        json!({"dispatched":"true"}),
        json!({"dispatched":null}),
        json!({"dispatched":1}),
    ] {
        let engine = receipt_engine(receipt.clone()).await;
        let effects = CuaEffects::default();
        let write = req("typeText", json!({"appHandle":"h", "text":"example"}));
        let err = engine
            .execute_tracked("s", &write, &effects)
            .await
            .unwrap_err();
        assert_eq!(err.code, "INVALID_PROVIDER_RESPONSE", "{receipt}");
        assert!(effects.unconfirmed());
        assert_eq!(
            engine
                .execute_tracked("s", &write, &effects)
                .await
                .unwrap_err()
                .code,
            "CUA_OUTCOME_UNKNOWN"
        );
        let read = req("listWindows", json!({"appHandle":"h"}));
        assert_eq!(
            engine.execute_tracked("s", &read, &effects).await.unwrap(),
            receipt
        );
    }
}

#[tokio::test]
async fn write_receipts_preserve_provider_specific_success_values() {
    for receipt in [
        json!(true),
        json!({}),
        json!({"dispatched":true}),
        json!({"status":"ok"}),
    ] {
        let engine = receipt_engine(receipt.clone()).await;
        let effects = CuaEffects::default();
        let write = req("typeText", json!({"appHandle":"h", "text":"example"}));
        assert_eq!(
            engine.execute_tracked("s", &write, &effects).await.unwrap(),
            receipt
        );
        assert!(!effects.unconfirmed());
        assert!(effects.may_have_written());
    }
}

#[tokio::test]
async fn contradictory_receipt_cannot_forget_a_held_key_on_up_release_or_reset() {
    let engine = receipt_engine(json!({"dispatched":false,"released":1})).await;
    let key = |direction| {
        req(
            "sendKeyEvent",
            json!({"appHandle":"h","key":"Shift","direction":direction}),
        )
    };
    engine.execute("s", &key("down")).await.unwrap();
    for request in [key("up"), req("releaseHeldInputs", json!({}))] {
        assert!(engine.execute("s", &request).await.is_err());
        assert_eq!(engine.sessions.held_inputs("s").len(), 1);
    }
    assert!(engine.reset_session("s").await.is_err());
    assert_eq!(engine.sessions.held_inputs("s").len(), 1);
}

struct FaultyProvider;

#[async_trait]
impl CuaProvider for FaultyProvider {
    fn provider_name(&self) -> &str {
        "faulty"
    }
    fn platform(&self) -> &str {
        "test"
    }
    async fn system_status(&self) -> CuaSystemPermissionStateDto {
        unreachable!()
    }
    async fn dispatch(&self, _: &str, req: &DshCuaRequest) -> Result<Value, DshCuaError> {
        match req.method.as_str() {
            "getApp" => Ok(match req.params["selector"].as_str().unwrap() {
                "empty" => json!({}),
                "alias" => json!({"appId":"com.example.Other", "appHandle":"h"}),
                "forbidden" => json!({"appId":"com.apple.passwords", "appHandle":"h"}),
                _ => json!({"appId":"com.example.App","appHandle":"h"}),
            }),
            "releaseHeldInputs" => Err(DshCuaError::new("HELPER_FAILED", "release failed")),
            "sendKeyEvent" => Ok(json!({"dispatched":true})),
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn malformed_or_retargeted_native_handle_never_becomes_authorized() {
    let engine = engine(Arc::new(FaultyProvider)).with_unattended_consent(true);
    for (selector, code) in [
        ("forbidden", "APP_TARGET_FORBIDDEN"),
        ("alias", "APP_TARGET_MISMATCH"),
        ("empty", "INVALID_PROVIDER_RESPONSE"),
    ] {
        let response = engine
            .execute("s", &req("getApp", json!({"selector":selector})))
            .await;
        assert_eq!(response.unwrap_err().code, code);
        assert_eq!(engine.sessions.active_session_count(), 0);
    }
}

#[tokio::test]
async fn reset_fences_handles_even_when_native_release_failed_and_never_claims_success() {
    let engine = engine(Arc::new(FaultyProvider)).with_unattended_consent(true);
    engine
        .execute("s", &req("getApp", json!({"selector":"com.example.App"})))
        .await
        .unwrap();
    engine
        .execute(
            "s",
            &req(
                "sendKeyEvent",
                json!({"appHandle":"h","direction":"down","key":"A"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        engine.reset_session("s").await.unwrap_err().code,
        "HELPER_FAILED"
    );
    assert!(engine.sessions.lookup_handle("s", "h").is_none());
    assert_eq!(engine.sessions.held_inputs("s").len(), 1);
}

#[test]
fn catalog_and_runtime_apply_the_same_active_limits() {
    let engine = engine(Arc::new(MockCuaProvider::default())).with_max_click_hold_ms(17);
    for blocked in [true, false] {
        engine.set_system_input_blocked(blocked).unwrap();
        let entries = engine.catalog_entries("agistack.cua");
        let raw = entries.iter().find(|entry| entry["name"] == "cua").unwrap();
        let params = &raw["input_schema"]["properties"]["params"]["properties"];
        assert_eq!(params["holdMs"]["maximum"], 17);
        assert_eq!(params.get("useSystemInput").is_none(), blocked);
        for ms in [17, 18] {
            let request = req("click", json!({"x":2,"y":3,"holdMs":ms}));
            assert_eq!(
                validate_dsh_request(&request, engine.validation_policy()).is_ok(),
                ms == 17
            );
        }
    }
}

#[tokio::test]
async fn release_one_key_preserves_the_other_window_and_revocation_preserves_cleanup() {
    let engine = engine(Arc::new(MockCuaProvider::default()));
    grant(&engine, "com.example.App", CuaConsentChoice::AlwaysAllow);
    let selected = engine
        .execute("s", &req("getApp", json!({"selector":"com.example.App"})))
        .await
        .unwrap();
    for (window, direction) in [("a", "down"), ("a", "down"), ("b", "down"), ("a", "up")] {
        let action = req(
            "sendKeyEvent",
            json!({"appHandle":selected["appHandle"],"windowId":window, "key":"A", "direction":direction}),
        );
        engine.execute("s", &action).await.unwrap();
    }
    assert!(engine.revoke("com.example.App").unwrap());
    let held = engine.sessions.held_inputs("s");
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].window_id.as_deref(), Some("b"));
    let reset = engine.reset_session("s").await.unwrap();
    assert_eq!(reset["released_held_inputs"], 1);
    assert_eq!(engine.sessions.active_session_count(), 0);
}

#[derive(Default)]
struct SlowProvider {
    started: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[async_trait]
impl CuaProvider for SlowProvider {
    fn provider_name(&self) -> &str {
        "slow"
    }
    fn platform(&self) -> &str {
        "test"
    }
    async fn system_status(&self) -> CuaSystemPermissionStateDto {
        unreachable!()
    }
    async fn dispatch(&self, _: &str, req: &DshCuaRequest) -> Result<Value, DshCuaError> {
        match req.method.as_str() {
            "getApp" => {
                self.started.notify_one();
                self.resume.notified().await;
                Ok(json!({"appId":"com.example.App","appHandle":"h"}))
            }
            "releaseHeldInputs" => Ok(json!({"released":0})),
            "listApps" => Ok(json!([])),
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn reset_waits_for_existing_dispatch_but_other_sessions_can_proceed() {
    let slow = Arc::new(SlowProvider::default());
    let engine = engine(slow.clone());
    grant(&engine, "com.example.App", CuaConsentChoice::SessionOnly);
    let select = req("getApp", json!({"selector":"com.example.App"}));
    let (selected, reset) = tokio::join!(engine.execute("s", &select), async {
        slow.started.notified().await;
        let reset = engine.reset_session("s");
        tokio::pin!(reset);
        let list = req("listApps", json!({}));
        tokio::select! {
            biased;
            _ = &mut reset => panic!("reset raced an active selection"),
            response = engine.execute("other", &list) => assert_eq!(response.unwrap(), json!([])),
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => panic!("unrelated session blocked"),
        }
        slow.resume.notify_one();
        reset.await
    });
    selected.unwrap();
    reset.unwrap();
    assert!(engine.sessions.lookup_handle("s", "h").is_none());
    assert_eq!(
        engine.execute("s", &select).await.unwrap_err().code,
        "APP_CONSENT_REQUIRED"
    );
}
