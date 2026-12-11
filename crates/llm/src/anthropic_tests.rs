use super::*;
use agistack_core::tool_definition::ToolDefinition;

#[test]
fn anthropic_request_applies_cache_control_breakpoints() {
    let client =
        AnthropicClient::new(LlmProviderConfig::anthropic("k", "claude-3-7-sonnet")).unwrap();
    let header = EpochHeader {
        provider: "anthropic".into(),
        model: "claude-3-7-sonnet".into(),
        reasoning_effort: None,
        max_tokens: Some(4096),
        tool_names: vec!["read".into()],
    };
    let messages = vec![
        DerivedModelMessage {
            seq: 0,
            role: DerivedRole::System,
            content: vec![ContentBlock::Text {
                text: "static system".into(),
            }],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
        DerivedModelMessage {
            seq: 1,
            role: DerivedRole::User,
            content: vec![ContentBlock::Text {
                text: "hello".into(),
            }],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
    ];
    let tools = vec![ToolDefinition::new(
        "read",
        "Read file",
        json!({"type":"object"}),
    )];
    let req = ModelStepRequest {
        header: &header,
        messages: &messages,
        tools: &tools,
        cache_hints: vec![
            CacheControlHint::SystemPrefix,
            CacheControlHint::ToolDefinitions,
            CacheControlHint::LastUserTurn,
        ],
        turn: 1,
        step: 1,
    };
    let body = client.build_messages_request_body(&req);
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
}

#[test]
fn anthropic_accumulator_parses_cache_usage_thinking_and_tool_use() {
    let mut acc = AnthropicStreamAccumulator::default();
    let frames = std::sync::Mutex::new(Vec::new());
    let cb = |f: CompactStreamFrame| frames.lock().unwrap().push(f);
    acc.apply_event(
        Some("message_start"),
        &json!({"message":{"usage":{"input_tokens":50,"cache_read_input_tokens":1000,"cache_creation_input_tokens":200}}}),
        &cb,
    );
    acc.apply_event(
        Some("content_block_start"),
        &json!({"index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"read"}}),
        &cb,
    );
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"x\"}"}}),
        &cb,
    );
    acc.apply_event(
        Some("message_delta"),
        &json!({"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":33}}),
        &cb,
    );

    let emitted = frames.lock().unwrap().clone();
    assert_eq!(
        emitted[0],
        CompactStreamFrame::ToolCallDelta {
            call_id: "toolu_1".into(),
            name: Some("read".into()),
            delta: String::new(),
        }
    );
    assert_eq!(
        emitted[1],
        CompactStreamFrame::ToolCallDelta {
            call_id: "toolu_1".into(),
            name: Some("read".into()),
            delta: "{\"path\":\"x\"}".into(),
        }
    );

    let out = acc.finalize("anthropic", "claude").unwrap();
    assert_eq!(out.tool_calls.len(), 1);
    assert_eq!(out.tool_calls[0].call_id, "toolu_1");
    assert_eq!(out.stop_reason, Some(StopReason::ToolUse));
    let u = out.usage.unwrap();
    assert_eq!(u.prompt_tokens, 50);
    assert_eq!(u.completion_tokens, 33);
    assert_eq!(u.cached_tokens, 1000);
    assert_eq!(u.cache_write_tokens, 200);
}

struct MockAnthropicBlobResolver;
impl ImageBlobResolver for MockAnthropicBlobResolver {
    fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
        if media_id == "att-shot-7" {
            Ok(Some(("image/webp".into(), "UklGRg==".into())))
        } else {
            Ok(None)
        }
    }
}

#[test]
fn anthropic_hydrates_local_image_blob_base64() {
    let client = AnthropicClient::new(LlmProviderConfig::anthropic("k", "claude-sonnet-4"))
        .unwrap()
        .with_image_resolver(Arc::new(MockAnthropicBlobResolver));
    let header = EpochHeader {
        provider: "anthropic".into(),
        model: "claude-sonnet-4".into(),
        reasoning_effort: None,
        max_tokens: Some(1024),
        tool_names: vec![],
    };
    let messages = vec![DerivedModelMessage {
        seq: 1,
        role: DerivedRole::User,
        content: vec![ContentBlock::ImageRef {
            media_id: "att-shot-7".into(),
            mime_type: "image/png".into(),
            offloaded: false,
        }],
        tool_calls: vec![],
        call_id: None,
        is_error: false,
    }];
    let req = ModelStepRequest {
        header: &header,
        messages: &messages,
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };
    let body = client.build_messages_request_body(&req);
    assert_eq!(
        body["messages"][0]["content"][0]["source"]["media_type"],
        "image/webp"
    );
    assert_eq!(
        body["messages"][0]["content"][0]["source"]["data"],
        "UklGRg=="
    );
}

#[test]
fn resolves_messages_and_models_urls_without_duplicate_v1() {
    let std_client =
        AnthropicClient::new(LlmProviderConfig::anthropic("k", "claude-sonnet-4-6")).unwrap();
    assert_eq!(
        std_client.messages_url(),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        std_client.models_url(),
        "https://api.anthropic.com/v1/models"
    );

    let minimax_client = AnthropicClient::new(
        LlmProviderConfig::anthropic("k", "MiniMax-M2.5")
            .with_base_url(Some("https://api.minimax.io/anthropic/v1")),
    )
    .unwrap();
    assert_eq!(
        minimax_client.messages_url(),
        "https://api.minimax.io/anthropic/v1/messages"
    );
    assert_eq!(
        minimax_client.models_url(),
        "https://api.minimax.io/anthropic/v1/models"
    );
}

#[test]
fn anthropic_client_enforces_ssrf_policy_and_loopback_toggle() {
    for blocked in [
        "http://127.0.0.1:8080",
        "http://localhost:8080",
        "http://169.254.169.254",
        "http://10.0.0.1",
        "http://[::ffff:169.254.169.254]",
    ] {
        let cfg = LlmProviderConfig::anthropic("k", "claude").with_base_url(Some(blocked));
        let err = AnthropicClient::new(cfg).err().unwrap().to_string();
        assert!(
            err.contains("SSRF_DENIED"),
            "expected SSRF_DENIED for {blocked}, got {err}"
        );
    }

    let loopback_ok = LlmProviderConfig::anthropic("k", "claude")
        .with_base_url(Some("http://127.0.0.1:8080"))
        .with_allow_loopback(true);
    assert!(AnthropicClient::new(loopback_ok).is_ok());

    let metadata_still_blocked = LlmProviderConfig::anthropic("k", "claude")
        .with_base_url(Some("http://169.254.169.254"))
        .with_allow_loopback(true);
    let err = AnthropicClient::new(metadata_still_blocked)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("SSRF_DENIED"));
}
