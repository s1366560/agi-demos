//! `agistack-api`: unified Axum HTTP + multiplexed WebSocket RPC server with
//! automatic `ts-rs` TypeScript contract export.

pub mod contracts;
pub mod routes;
pub mod state;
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
    }
}
