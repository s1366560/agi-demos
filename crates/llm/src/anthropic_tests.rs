use super::*;
use agistack_core::agent::session::{StopReason, ToolCallSpec};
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
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_start"),
        &json!({"index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"read"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"x\"}"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(Some("content_block_stop"), &json!({"index":0}), &cb)
        .unwrap();
    acc.apply_event(
        Some("message_delta"),
        &json!({"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":33}}),
        &cb,
    )
    .unwrap();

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

    acc.apply_event(Some("message_stop"), &json!({"type":"message_stop"}), &cb)
        .unwrap();
    let out = acc.finalize("anthropic", "claude").unwrap();
    assert_eq!(out.tool_calls.len(), 1);
    assert_eq!(out.tool_calls[0].call_id, "toolu_1");
    assert_eq!(out.stop_reason, Some(StopReason::ToolUse));
    let u = out.usage.unwrap();
    assert_eq!(u.prompt_tokens, 1250);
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

#[tokio::test]
async fn anthropic_client_enforces_ssrf_policy_and_loopback_toggle() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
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
        },
    )
    .await;
}

#[test]
fn anthropic_usage_cumulative_and_zero_delta_do_not_double_count_or_clobber() {
    let cb = |_: CompactStreamFrame| {};

    // Case 1: message_delta repeats cumulative input/cache values -> no double-counting.
    let mut acc1 = AnthropicStreamAccumulator::default();
    acc1.apply_event(
        Some("message_start"),
        &json!({"message":{"usage":{"input_tokens":50,"cache_read_input_tokens":1000,"cache_creation_input_tokens":200}}}),
        &cb,
    )
    .unwrap();
    acc1.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"text_delta","text":"ok"}}),
        &cb,
    )
    .unwrap();
    acc1.apply_event(
        Some("message_delta"),
        &json!({"delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":50,"cache_read_input_tokens":1000,"cache_creation_input_tokens":200,"output_tokens":33}}),
        &cb,
    )
    .unwrap();
    acc1.apply_event(Some("message_stop"), &json!({"type":"message_stop"}), &cb)
        .unwrap();
    let u1 = acc1.finalize("anthropic", "claude").unwrap().usage.unwrap();
    assert_eq!(u1.prompt_tokens, 1250);
    assert_eq!(u1.cached_tokens, 1000);
    assert_eq!(u1.cache_write_tokens, 200);
    assert_eq!(u1.completion_tokens, 33);

    // Case 2: message_delta emits zero defaults -> .max() preserves message_start totals.
    let mut acc2 = AnthropicStreamAccumulator::default();
    acc2.apply_event(
        Some("message_start"),
        &json!({"message":{"usage":{"input_tokens":50,"cache_read_input_tokens":1000,"cache_creation_input_tokens":200}}}),
        &cb,
    )
    .unwrap();
    acc2.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"text_delta","text":"ok"}}),
        &cb,
    )
    .unwrap();
    acc2.apply_event(
        Some("message_delta"),
        &json!({"delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":null,"output_tokens":33}}),
        &cb,
    )
    .unwrap();
    acc2.apply_event(Some("message_stop"), &json!({"type":"message_stop"}), &cb)
        .unwrap();
    let u2 = acc2.finalize("anthropic", "claude").unwrap().usage.unwrap();
    assert_eq!(u2.prompt_tokens, 1250);
    assert_eq!(u2.completion_tokens, 33);

    // Case 3: message_delta upgrades cumulative counters -> recomputes prompt_tokens.
    let mut acc3 = AnthropicStreamAccumulator::default();
    acc3.apply_event(
        Some("message_start"),
        &json!({"message":{"usage":{"input_tokens":50,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}),
        &cb,
    )
    .unwrap();
    acc3.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"text_delta","text":"ok"}}),
        &cb,
    )
    .unwrap();
    acc3.apply_event(
        Some("message_delta"),
        &json!({"delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":55,"cache_creation_input_tokens":200,"output_tokens":33}}),
        &cb,
    )
    .unwrap();
    acc3.apply_event(Some("message_stop"), &json!({"type":"message_stop"}), &cb)
        .unwrap();
    let u3 = acc3.finalize("anthropic", "claude").unwrap().usage.unwrap();
    assert_eq!(u3.prompt_tokens, 255);
    assert_eq!(u3.cache_write_tokens, 200);

    // Case 4: 100% cache hit (input_tokens: 0, cache_read_input_tokens: 1000).
    let mut acc4 = AnthropicStreamAccumulator::default();
    acc4.apply_event(
        Some("message_start"),
        &json!({"message":{"usage":{"input_tokens":0,"cache_read_input_tokens":1000,"cache_creation_input_tokens":0}}}),
        &cb,
    )
    .unwrap();
    acc4.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"text_delta","text":"cached"}}),
        &cb,
    )
    .unwrap();
    acc4.apply_event(Some("message_stop"), &json!({"type":"message_stop"}), &cb)
        .unwrap();
    let u4 = acc4.finalize("anthropic", "claude").unwrap().usage.unwrap();
    assert_eq!(u4.prompt_tokens, 1000);
    assert_eq!(u4.cached_tokens, 1000);
}

#[test]
fn anthropic_accumulator_preserves_interleaved_thinking_signatures_and_redacted() {
    let mut acc = AnthropicStreamAccumulator::default();
    let frames = std::sync::Mutex::new(Vec::new());
    let cb = |f: CompactStreamFrame| frames.lock().unwrap().push(f);

    acc.apply_event(
        Some("content_block_start"),
        &json!({"index":0,"content_block":{"type":"thinking","thinking":""}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"thinking_delta","thinking":"step 1 "}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"thinking_delta","thinking":"step 2"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"signature_delta","signature":"sig_part1_"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"signature_delta","signature":"part2"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_start"),
        &json!({"index":1,"content_block":{"type":"redacted_thinking","data":"enc_blob_1"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_start"),
        &json!({"index":2,"content_block":{"type":"text","text":""}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":2,"delta":{"type":"text_delta","text":"Final"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_start"),
        &json!({"index":3,"content_block":{"type":"tool_use","id":"toolu_9","name":"read"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":3,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.rs\"}"}}),
        &cb,
    )
    .unwrap();

    acc.apply_event(Some("content_block_stop"), &json!({"index":3}), &cb)
        .unwrap();
    acc.apply_event(
        Some("message_delta"),
        &json!({"delta":{"stop_reason":"tool_use"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(Some("message_stop"), &json!({"type":"message_stop"}), &cb)
        .unwrap();
    let out = acc.finalize("anthropic", "claude").unwrap();
    assert_eq!(
        out.content,
        vec![
            ContentBlock::Thinking {
                text: "step 1 step 2".into(),
                signature: Some("sig_part1_part2".into()),
                redacted: false,
            },
            ContentBlock::Thinking {
                text: "enc_blob_1".into(),
                signature: None,
                redacted: true,
            },
            ContentBlock::Text {
                text: "Final".into(),
            },
        ]
    );
    assert_eq!(out.tool_calls.len(), 1);
    assert_eq!(out.tool_calls[0].call_id, "toolu_9");

    let emitted = frames.lock().unwrap().clone();
    assert!(emitted.iter().any(|f| f
        == &CompactStreamFrame::ThinkingDelta {
            text: "step 1 ".into()
        }));
    assert!(emitted.iter().any(|f| f
        == &CompactStreamFrame::TextDelta {
            text: "Final".into()
        }));
    for frame in &emitted {
        let serialized = serde_json::to_string(frame).unwrap();
        assert!(!serialized.contains("enc_blob_1"));
        assert!(!serialized.contains("sig_part1"));
    }
}

#[test]
fn anthropic_outbound_roundtrips_signed_and_redacted_thinking_and_omits_unsigned() {
    let client =
        AnthropicClient::new(LlmProviderConfig::anthropic("k", "claude-sonnet-4")).unwrap();
    let header = EpochHeader {
        provider: "anthropic".into(),
        model: "claude-sonnet-4".into(),
        reasoning_effort: None,
        max_tokens: Some(4096),
        tool_names: vec!["read".into()],
    };
    let messages = vec![
        DerivedModelMessage {
            seq: 0,
            role: DerivedRole::System,
            content: vec![
                ContentBlock::Thinking {
                    text: "system thought".into(),
                    signature: Some("sig_sys".into()),
                    redacted: false,
                },
                ContentBlock::Text {
                    text: "system prompt".into(),
                },
            ],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
        DerivedModelMessage {
            seq: 1,
            role: DerivedRole::User,
            content: vec![
                ContentBlock::Thinking {
                    text: "user thought".into(),
                    signature: Some("sig_usr".into()),
                    redacted: false,
                },
                ContentBlock::Text {
                    text: "inspect file".into(),
                },
            ],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
        DerivedModelMessage {
            seq: 2,
            role: DerivedRole::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    text: "t1".into(),
                    signature: Some("sig_1".into()),
                    redacted: false,
                },
                ContentBlock::Thinking {
                    text: "from_deepseek".into(),
                    signature: None,
                    redacted: false,
                },
                ContentBlock::Thinking {
                    text: "enc_blob_1".into(),
                    signature: None,
                    redacted: true,
                },
                ContentBlock::Text {
                    text: "answer".into(),
                },
            ],
            tool_calls: vec![ToolCallSpec {
                call_id: "toolu_1".into(),
                name: "read".into(),
                raw_arguments: r#"{"path":"a.rs"}"#.into(),
            }],
            call_id: None,
            is_error: false,
        },
    ];
    let req = ModelStepRequest {
        header: &header,
        messages: &messages,
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 2,
    };
    let body = client.build_messages_request_body(&req);
    assert_eq!(body["system"].as_array().unwrap().len(), 1);
    assert_eq!(body["system"][0]["text"], "system prompt");

    let user_blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(user_blocks.len(), 1);
    assert_eq!(user_blocks[0]["type"], "text");
    assert_eq!(user_blocks[0]["text"], "inspect file");

    let assistant_blocks = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(assistant_blocks.len(), 4);
    assert_eq!(
        assistant_blocks[0],
        json!({"type": "thinking", "thinking": "t1", "signature": "sig_1"})
    );
    assert_eq!(
        assistant_blocks[1],
        json!({"type": "redacted_thinking", "data": "enc_blob_1"})
    );
    assert_eq!(
        assistant_blocks[2],
        json!({"type": "text", "text": "answer"})
    );
    assert_eq!(assistant_blocks[3]["type"], "tool_use");
}

#[test]
fn anthropic_thinking_only_max_tokens_does_not_fail_empty_response() {
    let mut acc = AnthropicStreamAccumulator::default();
    let cb = |_: CompactStreamFrame| {};
    acc.apply_event(
        Some("content_block_start"),
        &json!({"index":0,"content_block":{"type":"thinking","thinking":""}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"thinking_delta","thinking":"deep reasoning"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("content_block_delta"),
        &json!({"index":0,"delta":{"type":"signature_delta","signature":"sig_max"}}),
        &cb,
    )
    .unwrap();
    acc.apply_event(
        Some("message_delta"),
        &json!({"delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":4096}}),
        &cb,
    )
    .unwrap();

    acc.apply_event(Some("message_stop"), &json!({"type":"message_stop"}), &cb)
        .unwrap();
    let out = acc.finalize("anthropic", "claude").unwrap();
    assert_eq!(out.stop_reason, Some(StopReason::MaxTokens));
    assert_eq!(
        out.content,
        vec![ContentBlock::Thinking {
            text: "deep reasoning".into(),
            signature: Some("sig_max".into()),
            redacted: false,
        }]
    );
}

#[test]
fn anthropic_accumulator_fails_on_mid_stream_sse_error_events() {
    let cb = |_: CompactStreamFrame| {};

    // Case 1: overloaded_error after partial text_delta -> Err PROVIDER_FAILURE (not silent success).
    let mut acc_overloaded = AnthropicStreamAccumulator::default();
    acc_overloaded
        .apply_event(
            Some("message_start"),
            &json!({"message":{"usage":{"input_tokens":10}}}),
            &cb,
        )
        .unwrap();
    acc_overloaded
        .apply_event(
            Some("content_block_delta"),
            &json!({"index":0,"delta":{"type":"text_delta","text":"Truncated partial"}}),
            &cb,
        )
        .unwrap();
    let err = acc_overloaded
        .apply_event(
            Some("error"),
            &json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded mid-stream"}}),
            &cb,
        )
        .unwrap_err();
    assert!(err.to_string().contains("PROVIDER_FAILURE"));
    assert!(!err.to_string().contains("Overloaded mid-stream"));
    let fin_err = acc_overloaded.finalize("anthropic", "claude").unwrap_err();
    assert!(fin_err.to_string().contains("PROVIDER_FAILURE"));

    // Case 2: rate_limit_error after message_start before content -> RATE_LIMITED (not EMPTY_RESPONSE).
    let mut acc_rate = AnthropicStreamAccumulator::default();
    acc_rate
        .apply_event(
            Some("message_start"),
            &json!({"message":{"usage":{"input_tokens":10}}}),
            &cb,
        )
        .unwrap();
    let rate_err = acc_rate
        .apply_event(
            Some("message"),
            &json!({"type":"error","error":{"type":"rate_limit_error","message":"Rate limit hit mid-stream"}}),
            &cb,
        )
        .unwrap_err();
    assert!(rate_err.to_string().contains("RATE_LIMITED"));
    assert!(!rate_err.to_string().contains("EMPTY_RESPONSE"));
}

#[tokio::test]
async fn anthropic_client_classifies_plain_text_sse_error_event() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\n",
            "event: error\n",
            "data: upstream overloaded plain text\n\n"
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse.len(),
            sse
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        let _ = sock.shutdown().await;
    });

    let cfg = LlmProviderConfig::anthropic("k", "claude-sonnet-4")
        .with_base_url(Some(&format!("http://{addr}")))
        .with_allow_loopback(true);
    let client = AnthropicClient::new(cfg).unwrap();
    let header = EpochHeader {
        provider: "anthropic".into(),
        model: "claude-sonnet-4".into(),
        reasoning_effort: None,
        max_tokens: Some(128),
        tool_names: vec![],
    };
    let msgs = vec![DerivedModelMessage {
        seq: 1,
        role: DerivedRole::User,
        content: vec![ContentBlock::Text { text: "hi".into() }],
        tool_calls: vec![],
        call_id: None,
        is_error: false,
    }];
    let req = ModelStepRequest {
        header: &header,
        messages: &msgs,
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };
    let err = client.stream_step(&req, &|_| {}, None).await.unwrap_err();
    assert!(err.to_string().contains("PROVIDER_FAILURE"));
    assert!(!err.to_string().contains("upstream overloaded plain text"));
    server.await.unwrap();
}
