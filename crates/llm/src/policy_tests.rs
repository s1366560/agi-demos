use super::*;
use crate::{wire::ModelInput, LlmProviderConfig};
use agistack_core::agent::session::{DerivedRole, EpochHeader};
use std::sync::Arc;

#[derive(Debug)]
struct Fake {
    tamper: bool,
}

#[async_trait::async_trait]
impl ModelPolicy for Fake {
    async fn apply(&self, operation: &str, input: Value) -> CoreResult<Value> {
        assert_eq!(operation, "model.request");
        let data = input.to_string();
        for sensitive in [
            "api_key",
            "base_url",
            "headers",
            "https://",
            "blob-one",
            "api-token",
            "private-image",
        ] {
            assert!(!data.contains(sensitive));
        }
        let mut body = serde_json::from_value::<ModelInput>(input)
            .unwrap()
            .encode();
        if self.tamper {
            body["messages"][0]["content"][0]["image_url"]["url"] = json!("https://other.invalid");
        }
        Ok(body)
    }
}

#[tokio::test]
async fn no_keys_endpoints_or_images_cross_the_policy_boundary() {
    let header = EpochHeader {
        model: "chat".into(),
        provider: "openai".into(),
        max_tokens: None,
        reasoning_effort: None,
        tool_names: vec![],
    };
    let mut messages = vec![DerivedModelMessage {
        seq: 1,
        role: DerivedRole::User,
        tool_calls: vec![],
        call_id: None,
        is_error: false,
        content: vec![],
    }];
    for id in [
        "blob-one",
        "https://private-image.invalid",
        "data:image/png;base64,private-image",
    ] {
        messages[0].content.push(ContentBlock::ImageRef {
            mime_type: "image/png".into(),
            media_id: id.into(),
            offloaded: false,
        });
    }
    let req = ModelStepRequest {
        header: &header,
        messages: &messages,
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };
    for tamper in [false, true] {
        let cfg =
            LlmProviderConfig::openai("api-token", "chat").with_policy(Arc::new(Fake { tamper }));
        let result = body(&cfg, None, &req, &CancellationToken::new(), || {
            panic!("native fallback")
        })
        .await;
        if tamper {
            assert!(result.is_err());
            continue;
        }
        let result = result.unwrap();
        assert_eq!(
            result["messages"][0]["content"][1]["image_url"]["url"],
            "https://private-image.invalid"
        );
        assert_eq!(
            result["messages"][0]["content"][2]["image_url"]["url"],
            "data:image/png;base64,private-image"
        );
    }
}

#[derive(Debug)]
struct Blocked;

#[async_trait::async_trait]
impl ModelPolicy for Blocked {
    async fn apply(&self, operation: &str, _: Value) -> CoreResult<Value> {
        assert_eq!(operation, "model.event");
        std::future::pending().await
    }
}

#[tokio::test]
async fn cancellation_interrupts_an_in_progress_policy_poll() {
    let cfg = LlmProviderConfig::openai("", "chat").with_policy(Arc::new(Blocked));
    let token = CancellationToken::new();
    let mut event = Box::pin(decode(&cfg, &token, None, "{}"));
    assert!(futures::poll!(&mut event).is_pending());
    token.cancel();
    assert!(
        matches!(event.await,Err(CoreError::Cancelled(message)) if message.starts_with("ABORTED"))
    );
}

#[derive(Debug)]
struct Forged;

#[async_trait::async_trait]
impl ModelPolicy for Forged {
    async fn apply(&self, _: &str, _: Value) -> CoreResult<Value> {
        Ok(json!({"done":true}))
    }
}

#[tokio::test]
async fn a_policy_cannot_turn_an_unfinished_provider_chunk_into_a_terminator() {
    let cfg = LlmProviderConfig::openai("", "chat").with_policy(Arc::new(Forged));
    let token = CancellationToken::new();
    assert!(decode(&cfg, &token, None, "{}").await.is_err());
    assert!(decode(&cfg, &token, Some("error"), "[DONE]").await.is_err());
    assert!(matches!(
        decode(&cfg, &token, None, "[DONE]").await,
        Ok(Event::Done)
    ));
}

#[tokio::test]
async fn supervisor_expansion_respects_each_resolved_provider_budget() {
    use agistack_core::tool_definition::ToolDefinition;
    let mut tool = ToolDefinition::new("submit_supervisor_verdict", "verdict", json!({}));
    tool.exclusive = true;
    let header = EpochHeader {
        model: "chat".into(),
        provider: "test".into(),
        max_tokens: Some(4096),
        reasoning_effort: None,
        tool_names: vec![tool.name.clone()],
    };
    let req = ModelStepRequest {
        header: &header,
        messages: &[],
        tools: &[tool],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };
    for mut cfg in [
        LlmProviderConfig::anthropic("", "chat"),
        LlmProviderConfig::openai("", "chat"),
        LlmProviderConfig::openai_responses("", "chat"),
    ] {
        cfg.default_max_tokens = Some(1024);
        let field = if matches!(cfg.protocol(), Protocol::Responses) {
            "max_output_tokens"
        } else {
            "max_tokens"
        };
        for guest in [false, true] {
            if guest {
                cfg.policy = Some(Arc::new(Fake { tamper: false }));
            }
            let encoded = body(
                &cfg,
                None,
                &req,
                &CancellationToken::new(),
                || json!({ field: 4096 }),
            )
            .await
            .unwrap();
            assert_eq!(encoded[field], 1024);
        }
    }
}
