use std::sync::Mutex;

use super::*;

struct StaticBlobResolver;
impl ImageBlobResolver for StaticBlobResolver {
    fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
        if media_id == "att-local-1" {
            Ok(Some(("image/png".into(), "iVBORw0KGgo=".into())))
        } else if media_id == "att-screen" {
            Ok(Some(("image/jpeg".into(), "/9j/2Q==".into())))
        } else {
            Ok(None)
        }
    }
}

#[test]
fn deepseek_flash_tool_screenshot_is_hydrated_for_direct_and_compatible_chat() {
    let model = "deepseek-flash";
    let messages = [DerivedModelMessage {
        seq: 3,
        role: DerivedRole::Tool,
        content: vec![
            ContentBlock::Text { text: "ok".into() },
            ContentBlock::ImageRef {
                media_id: "att-screen".into(),
                mime_type: "image/jpeg".into(),
                offloaded: false,
            },
        ],
        tool_calls: vec![],
        call_id: Some("screen".into()),
        is_error: false,
    }];
    for (provider, config) in [
        ("deepseek", LlmProviderConfig::deepseek("", model)),
        (
            "openai_compatible",
            LlmProviderConfig::openai_compatible("https://gateway.example.org/v1", "", model),
        ),
    ] {
        let client = OpenAiCompatibleClient::new(config)
            .unwrap()
            .with_image_resolver(Arc::new(StaticBlobResolver));
        let body = client.build_chat_request_body(&ModelStepRequest {
            header: &EpochHeader {
                provider: provider.into(),
                model: model.into(),
                reasoning_effort: None,
                max_tokens: None,
                tool_names: vec![],
            },
            messages: &messages,
            tools: &[],
            cache_hints: vec![],
            turn: 1,
            step: 2,
        });
        assert_eq!(body["model"], model);
        assert_eq!(
            body["messages"][0],
            json!({"role":"tool","tool_call_id":"screen","content":[
                {"type":"text","text":"ok"},
                {"type":"image_url","image_url":{"url":"data:image/jpeg;base64,/9j/2Q=="}}
            ]})
        );
    }
}

#[test]
fn openai_hydrates_local_image_blob_and_supports_ollama_config() {
    let cfg = LlmProviderConfig::ollama(Some("http://127.0.0.1:11434/v1"), "qwen2.5-vl")
        .with_allow_loopback(true);
    assert!(cfg.api_key.is_empty());
    let client = OpenAiCompatibleClient::new(cfg)
        .unwrap()
        .with_image_resolver(Arc::new(StaticBlobResolver));
    let header = EpochHeader {
        provider: "ollama".into(),
        model: "qwen2.5-vl".into(),
        reasoning_effort: None,
        max_tokens: Some(1024),
        tool_names: vec![],
    };
    let messages = vec![DerivedModelMessage {
        seq: 1,
        role: DerivedRole::User,
        content: vec![
            ContentBlock::Text {
                text: "Describe screenshot".into(),
            },
            ContentBlock::ImageRef {
                media_id: "att-local-1".into(),
                mime_type: "image/png".into(),
                offloaded: false,
            },
            ContentBlock::ImageRef {
                media_id: "att-old".into(),
                mime_type: "image/png".into(),
                offloaded: true,
            },
        ],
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
    let body = client.build_chat_request_body(&req);
    assert_eq!(body["model"], "qwen2.5-vl");
    assert_eq!(
        body["messages"][0]["content"][1]["image_url"]["url"],
        "data:image/png;base64,iVBORw0KGgo="
    );
    assert_eq!(
        body["messages"][0]["content"][2]["text"],
        "[Earlier image omitted]"
    );
}

#[test]
fn openai_accumulator_merges_parallel_tool_calls_thinking_and_usage() {
    let mut acc = OpenAiStreamAccumulator::default();
    let seen = Mutex::new(Vec::new());
    let cb = |frame: CompactStreamFrame| seen.lock().unwrap().push(frame);

    acc.apply_chunk(
        &json!({"choices":[{"delta":{"reasoning_content":"plan"}}]}),
        &cb,
    )
    .unwrap();
    acc.apply_chunk(
        &json!({"choices":[{"delta":{"content":"Checking files."}}]}),
        &cb,
    )
    .unwrap();
    acc.apply_chunk(
        &json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"c1","function":{"name":"read","arguments":"{\"path\":"}},
            {"index":1,"id":"c2","function":{"name":"grep","arguments":"{\"pattern\":\"foo\"}"}}
        ]}}]}),
        &cb,
    )
    .unwrap();
    acc.apply_chunk(
        &json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"function":{"arguments":"\"a.rs\"}"}}
        ]},"finish_reason":"tool_calls"}]}),
        &cb,
    )
    .unwrap();
    acc.apply_chunk(
        &json!({"choices":[],"usage":{"prompt_tokens":120,"completion_tokens":45,"prompt_tokens_details":{"cached_tokens":90}}}),
        &cb,
    ).unwrap();

    let out = acc.finalize("openai", "gpt-4o").unwrap();
    assert_eq!(
        out.content,
        vec![
            ContentBlock::Thinking {
                text: "plan".into(),
                signature: None,
                redacted: false,
            },
            ContentBlock::Text {
                text: "Checking files.".into(),
            },
        ]
    );
    assert_eq!(out.tool_calls.len(), 2);
    assert_eq!(out.tool_calls[0].call_id, "c1");
    assert_eq!(out.tool_calls[0].name, "read");
    assert_eq!(out.tool_calls[0].raw_arguments, "{\"path\":\"a.rs\"}");
    assert_eq!(out.tool_calls[1].call_id, "c2");
    assert_eq!(out.stop_reason, Some(StopReason::ToolUse));
    let usage = out.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 120);
    assert_eq!(usage.completion_tokens, 45);
    assert_eq!(usage.cached_tokens, 90);
    assert!(seen.lock().unwrap().len() >= 5);
}

#[test]
fn openai_outbound_serializes_non_redacted_reasoning_content_only_for_assistant() {
    let client = OpenAiCompatibleClient::new(LlmProviderConfig::deepseek("k", "deepseek-reasoner"))
        .unwrap()
        .with_image_resolver(Arc::new(StaticBlobResolver));
    let header = EpochHeader {
        provider: "deepseek".into(),
        model: "deepseek-reasoner".into(),
        reasoning_effort: None,
        max_tokens: Some(1024),
        tool_names: vec!["read".into()],
    };
    let messages = vec![
        DerivedModelMessage {
            seq: 1,
            role: DerivedRole::User,
            content: vec![
                ContentBlock::Thinking {
                    text: "user should never emit reasoning".into(),
                    signature: None,
                    redacted: false,
                },
                ContentBlock::Text {
                    text: "hello".into(),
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
                    text: "step A".into(),
                    signature: None,
                    redacted: false,
                },
                ContentBlock::Text {
                    text: "done".into(),
                },
            ],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
        DerivedModelMessage {
            seq: 3,
            role: DerivedRole::Assistant,
            content: vec![ContentBlock::Thinking {
                text: "step A".into(),
                signature: None,
                redacted: false,
            }],
            tool_calls: vec![ToolCallSpec {
                call_id: "c1".into(),
                name: "read".into(),
                raw_arguments: r#"{"path":"a.rs"}"#.into(),
            }],
            call_id: None,
            is_error: false,
        },
        DerivedModelMessage {
            seq: 4,
            role: DerivedRole::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    text: "enc_blob".into(),
                    signature: None,
                    redacted: true,
                },
                ContentBlock::Text {
                    text: "done".into(),
                },
            ],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
        DerivedModelMessage {
            seq: 5,
            role: DerivedRole::Assistant,
            content: vec![ContentBlock::Text {
                text: "plain".into(),
            }],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
        DerivedModelMessage {
            seq: 6,
            role: DerivedRole::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    text: "t".into(),
                    signature: None,
                    redacted: false,
                },
                ContentBlock::Text { text: "see".into() },
                ContentBlock::ImageRef {
                    media_id: "att-local-1".into(),
                    mime_type: "image/png".into(),
                    offloaded: false,
                },
            ],
            tool_calls: vec![],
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
    let body = client.build_chat_request_body(&req);
    let encoded = body["messages"].as_array().unwrap();

    // User message never emits reasoning_content and strips Thinking from content.
    assert_eq!(encoded[0]["content"], "hello");
    assert!(encoded[0].get("reasoning_content").is_none());

    // Assistant with Thinking + Text.
    assert_eq!(encoded[1]["content"], "done");
    assert_eq!(encoded[1]["reasoning_content"], "step A");

    // Thinking-only assistant with tool_calls.
    assert_eq!(encoded[2]["content"], "");
    assert_eq!(encoded[2]["reasoning_content"], "step A");
    assert_eq!(encoded[2]["tool_calls"].as_array().unwrap().len(), 1);

    // Redacted thinking is never leaked to reasoning_content.
    assert_eq!(encoded[3]["content"], "done");
    assert!(encoded[3].get("reasoning_content").is_none());

    // Plain assistant omits reasoning_content.
    assert_eq!(encoded[4]["content"], "plain");
    assert!(encoded[4].get("reasoning_content").is_none());

    // Multimodal assistant strips Thinking from content parts and emits sibling reasoning_content.
    let parts = encoded[5]["content"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["type"], "text");
    assert_eq!(parts[1]["type"], "image_url");
    assert_eq!(encoded[5]["reasoning_content"], "t");
}

#[test]
fn openai_accumulator_emits_tool_name_before_and_with_argument_deltas() {
    let mut acc = OpenAiStreamAccumulator::default();
    let seen = Mutex::new(Vec::new());
    let cb = |frame: CompactStreamFrame| seen.lock().unwrap().push(frame);

    acc.apply_chunk(
        &json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"call_read_1","function":{"name":"read","arguments":""}}
        ]}}]}),
        &cb,
    )
    .unwrap();
    acc.apply_chunk(
        &json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"function":{"arguments":"{\"path\":\"Cargo.toml\"}"}}
        ]},"finish_reason":"tool_calls"}]}),
        &cb,
    )
    .unwrap();

    let frames = seen.lock().unwrap().clone();
    assert_eq!(frames.len(), 2);
    assert_eq!(
        frames[0],
        CompactStreamFrame::ToolCallDelta {
            call_id: "call_read_1".into(),
            name: Some("read".into()),
            delta: String::new(),
        }
    );
    assert_eq!(
        frames[1],
        CompactStreamFrame::ToolCallDelta {
            call_id: "call_read_1".into(),
            name: Some("read".into()),
            delta: "{\"path\":\"Cargo.toml\"}".into(),
        }
    );
}

#[tokio::test]
async fn openai_client_enforces_ssrf_policy_and_loopback_toggle() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            for blocked in [
                "http://127.0.0.1:11434/v1",
                "http://localhost:11434/v1",
                "http://169.254.169.254/v1",
                "http://10.0.0.1/v1",
                "http://100.64.0.1/v1",
                "http://[::ffff:169.254.169.254]/v1",
            ] {
                let cfg = LlmProviderConfig::openai_compatible(blocked, "k", "m");
                let err = OpenAiCompatibleClient::new(cfg).err().unwrap().to_string();
                assert!(
                    err.contains("SSRF_DENIED"),
                    "expected SSRF_DENIED for {blocked}, got {err}"
                );
            }

            let loopback_ok =
                LlmProviderConfig::ollama(Some("http://127.0.0.1:11434/v1"), "llama3.2")
                    .with_allow_loopback(true);
            assert!(OpenAiCompatibleClient::new(loopback_ok).is_ok());

            let metadata_still_blocked =
                LlmProviderConfig::openai_compatible("http://169.254.169.254/v1", "k", "m")
                    .with_allow_loopback(true);
            let err = OpenAiCompatibleClient::new(metadata_still_blocked)
                .err()
                .unwrap()
                .to_string();
            assert!(err.contains("SSRF_DENIED"));
        },
    )
    .await;
}

#[test]
fn models_url_strips_endpoint_suffixes_cleanly() {
    assert_eq!(
        models_url_for_openai_base("https://api.openai.com/v1"),
        "https://api.openai.com/v1/models"
    );
    assert_eq!(
        models_url_for_openai_base("https://api.openai.com/v1/responses"),
        "https://api.openai.com/v1/models"
    );
    assert_eq!(
        models_url_for_openai_base("https://api.openai.com/v1/chat/completions/"),
        "https://api.openai.com/v1/models"
    );
    assert_eq!(
        models_url_for_openai_base("https://api.openai.com/v1/models"),
        "https://api.openai.com/v1/models"
    );
}

#[test]
fn deepseek_fast_pass_is_per_request() {
    let client =
        OpenAiCompatibleClient::new(LlmProviderConfig::deepseek("", "deepseek-flash")).unwrap();
    let make = |provider: &str, effort: Option<&str>| {
        let header = EpochHeader {
            provider: provider.into(),
            model: "deepseek-flash".into(),
            reasoning_effort: effort.map(String::from),
            max_tokens: Some(8192),
            tool_names: vec![],
        };
        client.build_chat_request_body(&ModelStepRequest {
            header: &header,
            messages: &[],
            tools: &[],
            cache_hints: vec![],
            turn: 1,
            step: 1,
        })
    };
    assert_eq!(
        make("deepseek", Some("none"))["thinking"]["type"],
        "disabled"
    );
    assert!(make("deepseek", None).get("thinking").is_none());
    assert_eq!(make("openai", Some("none"))["reasoning_effort"], "none");
}
