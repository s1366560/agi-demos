//! `agistack-api`: unified Axum HTTP + multiplexed WebSocket RPC server with
//! automatic `ts-rs` TypeScript contract export.

pub mod contracts;
pub mod contracts_dev;
pub mod contracts_stage5;
pub mod routes;
pub mod routes_dev;
pub mod routes_stage5;
pub mod routes_workspace;
pub mod state;
pub mod terminal_ws;
pub mod ws;

pub use routes::build_router;
pub use state::ApiState;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agistack_adapters_mem::InMemorySessionPersistence;
    use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
    use agistack_core::agent::session::{
        CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, StopReason,
    };
    use agistack_core::ports::CoreResult;
    use agistack_harness::{HarnessConfig, HarnessRuntime};
    use agistack_runtime::Context;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::*;

    struct StaticModel;
    #[async_trait::async_trait]
    impl SurfaceModelPort for StaticModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "hello from unified api".into(),
                }],
                tool_calls: vec![],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: "hello from unified api".into(),
                }],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
            })
        }
    }

    #[tokio::test]
    async fn api_enforces_ipc_secret_and_completes_session_turn() {
        let store = Arc::new(InMemorySessionPersistence::new());
        let model = Arc::new(StaticModel);
        let cfg = HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        };
        let harness = Arc::new(HarnessRuntime::new(cfg, store, model));

        let state = ApiState::new("desktop", Context::root("desktop"), harness)
            .with_ipc_secret("one-shot-secret-xyz");
        let app = build_router(state, None);

        // Unauthorized request to /api/v1/sessions MUST return 401.
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Authorized POST /api/v1/sessions/s1/messages completes cleanly.
        let ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/sessions/s1/messages")
                    .header("authorization", "Bearer one-shot-secret-xyz")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"message":"hi"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert!(ok.headers().contains_key("x-trace-id"));
        assert!(ok.headers().contains_key("traceparent"));
    }

    #[tokio::test]
    async fn cloud_auth_enforces_jwt_and_as_sk_api_keys_and_live_permissions() {
        let store = Arc::new(InMemorySessionPersistence::new());
        let model = Arc::new(StaticModel);
        let cfg = HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        };
        let harness = Arc::new(HarnessRuntime::new(cfg, store, model));
        let state = ApiState::new("cloud", Context::root("cloud"), Arc::clone(&harness))
            .with_require_auth(true)
            .with_jwt_secret(b"test-cloud-secret-key".to_vec());
        let app = build_router(state, None);

        // Unauthenticated call to protected route -> 401.
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/permissions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Login issues signed HMAC token.
        let login = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"email":"ops@agistack.dev","password":"secret"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let login_bytes = axum::body::to_bytes(login.into_body(), 16_384)
            .await
            .unwrap();
        let login_json: serde_json::Value = serde_json::from_slice(&login_bytes).unwrap();
        let jwt = login_json["token"].as_str().unwrap().to_string();

        // Mint an `as_sk_` API key with the JWT.
        let mint = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/api-keys")
                    .header("authorization", format!("Bearer {jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"label":"ci-runner","role":"admin"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(mint.status(), StatusCode::OK);
        let mint_bytes = axum::body::to_bytes(mint.into_body(), 16_384)
            .await
            .unwrap();
        let mint_json: serde_json::Value = serde_json::from_slice(&mint_bytes).unwrap();
        let api_key = mint_json["plaintext_key"].as_str().unwrap().to_string();
        assert!(api_key.starts_with("as_sk_"));

        // Authenticate PUT /api/v1/permissions with the minted `as_sk_` key.
        let set_perm = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/permissions")
                    .header("x-api-key", &api_key)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"preset":"workspace_write"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(set_perm.status(), StatusCode::OK);
        assert_eq!(
            harness.permission_preset(),
            agistack_harness::PermissionPreset::WorkspaceWrite
        );
    }
}
