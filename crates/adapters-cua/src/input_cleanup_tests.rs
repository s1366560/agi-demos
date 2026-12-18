//! Only confirmed downs belong in held_inputs. A missed receipt still needs a release attempt.
use crate::{
    cua_bridge::cua_run_failure, CuaPermissionStore, CuaProvider, CuaProviderRegistry,
    DshCuaEngine, DshCuaError, DshCuaRequest,
};
use agistack_core::CoreError;
use agistack_cua_contracts::CuaSystemPermissionStateDto;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Inputs {
    releases: Mutex<Vec<String>>,
}

#[async_trait]
impl CuaProvider for Inputs {
    fn provider_name(&self) -> &str {
        "test"
    }

    fn platform(&self) -> &str {
        "test"
    }

    async fn system_status(&self) -> CuaSystemPermissionStateDto {
        unreachable!()
    }

    async fn dispatch(&self, session: &str, req: &DshCuaRequest) -> Result<Value, DshCuaError> {
        if req.method == "releaseHeldInputs" {
            let mut calls = self.releases.lock().unwrap();
            calls.push(session.into());
            if session == "retry" && calls.len() == 1 {
                return Err(DshCuaError::new("LOST", "no release receipt"));
            }
            if session == "mixed" && calls.len() == 2 {
                return Ok(json!({"released":1}));
            }
            return Ok(json!({"released":0}));
        }
        match req.params["windowId"].as_str().unwrap() {
            "lost" => Err(DshCuaError::new("LOST", "no write receipt")),
            "null" => Ok(Value::Null),
            "contradictory" => Ok(json!({"dispatched":false})),
            "rejected" => Err(DshCuaError::new("DENIED", "never issued").rejected()),
            "interrupted" => std::future::pending().await,
            "confirmed" => Ok(json!({"dispatched":true})),
            _ => unreachable!(),
        }
    }
}

fn setup(session: &str) -> (DshCuaEngine, Arc<Inputs>) {
    let registry = Arc::new(CuaProviderRegistry::new());
    let inputs = Arc::new(Inputs::default());
    registry.register("test", inputs.clone()).unwrap();
    let engine = DshCuaEngine::new(registry, Arc::new(CuaPermissionStore::in_memory()), "")
        .with_unattended_consent(true);
    engine.sessions.register_handle(
        session,
        "h".into(),
        "com.example.Test".into(),
        "Test".into(),
    );
    (engine, inputs)
}

fn event(method: &str, target: &str, direction: &str) -> DshCuaRequest {
    let mut params = json!({"appHandle":"h", "windowId":target, "direction":direction});
    if method == "sendKeyEvent" {
        params["key"] = json!("Shift");
    }
    DshCuaRequest {
        method: method.into(),
        params,
    }
}

async fn failed(engine: &DshCuaEngine, session: &str) -> String {
    cua_run_failure(engine, session, CoreError::Tool("stopped".into())).await
}

#[tokio::test]
async fn first_unconfirmed_down_releases_once_without_inflating_confirmed_count() {
    for method in ["sendKeyEvent", "toggleMouse"] {
        for response in ["lost", "null", "contradictory", "interrupted"] {
            let (engine, inputs) = setup("s");
            let down = event(method, response, "down");
            if response == "interrupted" {
                let mut write = Box::pin(engine.execute("s", &down));
                tokio::select! {
                    biased;
                    result = &mut write => panic!("dispatch completed: {result:?}"),
                    () = std::future::ready(()) => {}
                }
                drop(write);
            } else {
                engine.execute("s", &down).await.unwrap_err();
            }
            assert!(engine.sessions.held_inputs("s").is_empty());
            failed(&engine, "other").await;
            assert!(!failed(&engine, "s").await.contains("Retry cua_reset"));
            failed(&engine, "s").await;
            assert_eq!(
                *inputs.releases.lock().unwrap(),
                ["s"],
                "{method} {response}"
            );
        }
    }
}

#[tokio::test]
async fn only_confirmed_down_contributes_to_minimum_release_count() {
    let (engine, inputs) = setup("mixed");
    engine
        .execute("mixed", &event("toggleMouse", "confirmed", "down"))
        .await
        .unwrap();
    engine
        .execute("mixed", &event("sendKeyEvent", "lost", "down"))
        .await
        .unwrap_err();
    assert_eq!(engine.sessions.held_inputs("mixed").len(), 1);
    assert!(failed(&engine, "mixed")
        .await
        .contains("INPUT_RELEASE_UNCONFIRMED"));
    assert_eq!(engine.sessions.held_inputs("mixed").len(), 1);
    assert!(!failed(&engine, "mixed").await.contains("Retry cua_reset"));
    assert!(engine.sessions.held_inputs("mixed").is_empty());
    failed(&engine, "mixed").await;
    assert_eq!(*inputs.releases.lock().unwrap(), ["mixed", "mixed"]);
}

#[tokio::test]
async fn rejected_or_balanced_input_does_not_create_cleanup() {
    let (engine, inputs) = setup("s");
    for method in ["sendKeyEvent", "toggleMouse"] {
        engine
            .execute("s", &event(method, "rejected", "down"))
            .await
            .unwrap_err();
        engine
            .execute("s", &event(method, "lost", "up"))
            .await
            .unwrap_err();
        for direction in ["down", "up"] {
            engine
                .execute("s", &event(method, "confirmed", direction))
                .await
                .unwrap();
        }
    }
    failed(&engine, "s").await;
    assert!(inputs.releases.lock().unwrap().is_empty());
}

#[tokio::test]
async fn previous_uncertainty_survives_rejection_success_revocation_and_failed_reset() {
    let (engine, inputs) = setup("retry");
    for response in ["lost", "rejected"] {
        engine
            .execute("retry", &event("sendKeyEvent", response, "down"))
            .await
            .unwrap_err();
    }
    for direction in ["down", "up"] {
        engine
            .execute("retry", &event("toggleMouse", "confirmed", direction))
            .await
            .unwrap();
    }
    engine.sessions.invalidate_app("com.example.Test");
    engine.reset_session("retry").await.unwrap_err();
    failed(&engine, "retry").await;
    assert_eq!(*inputs.releases.lock().unwrap(), ["retry", "retry"]);
}

#[tokio::test]
async fn failed_cleanup_warns_and_keeps_uncertainty_until_confirmed_reset() {
    let (engine, inputs) = setup("retry");
    engine
        .execute("retry", &event("toggleMouse", "lost", "down"))
        .await
        .unwrap_err();
    assert!(failed(&engine, "retry").await.contains("Retry cua_reset"));
    assert_eq!(
        engine.reset_session("retry").await.unwrap()["released_held_inputs"],
        0
    );
    failed(&engine, "retry").await;
    assert_eq!(*inputs.releases.lock().unwrap(), ["retry", "retry"]);
}
