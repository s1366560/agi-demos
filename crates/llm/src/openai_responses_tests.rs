use std::sync::{Arc, Mutex};

use agistack_core::agent::compaction_seam::is_context_overflow_error;
use agistack_core::agent::session::{SessionSeq, StopReason, ToolCallSpec};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::{build_surface_model_with_media, OpenAiCompatibleClient};

struct ResponsesBlobResolver;
impl ImageBlobResolver for ResponsesBlobResolver {
    fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
        if media_id == "att-img-1" {
            Ok(Some(("image/png".into(), "iVBORw0KGgo=".into())))
        } else {
            Ok(None)
        }
    }
}

fn text_block(text: &str) -> ContentBlock {
    ContentBlock::Text { text: text.into() }
}

fn mk_msg(seq: SessionSeq, role: DerivedRole, content: Vec<ContentBlock>) -> DerivedModelMessage {
    DerivedModelMessage {
        seq,
        role,
        content,
        tool_calls: vec![],
        call_id: None,
        is_error: false,
    }
}

fn sse_http_response(sse: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        sse.len(),
        sse
    )
}

#[test]
fn responses_request_encodes_instructions_developer_multimodal_tools_and_omits_chat_only_fields() {
    let client = OpenAiResponsesClient::new(LlmProviderConfig::openai_responses("sk-test", "o3"))
        .unwrap()
        .with_image_resolver(Arc::new(ResponsesBlobResolver));
    let header = EpochHeader {
        provider: "openai_responses".into(),
        model: "gpt-4.1".into(),
        reasoning_effort: Some("high".into()),
        max_tokens: Some(4096),
        tool_names: vec!["read".into()],
    };
    let messages = vec![
        mk_msg(0, DerivedRole::System, vec![text_block("Leading system A")]),
        mk_msg(1, DerivedRole::System, vec![text_block("Leading system B")]),
        mk_msg(
            2,
            DerivedRole::User,
            vec![
                text_block("Inspect screenshot"),
                ContentBlock::SpillPreview {
                    spill_id: "sp_1".into(),
                    preview: "snippet".into(),
                    total_lines: 10,
                    total_bytes: 100,
                },
                ContentBlock::ImageRef {
                    media_id: "att-img-1".into(),
                    mime_type: "image/png".into(),
                    offloaded: false,
                },
                ContentBlock::ImageRef {
                    media_id: "att-old".into(),
                    mime_type: "image/png".into(),
                    offloaded: true,
                },
            ],
        ),
        mk_msg(
            3,
            DerivedRole::System,
            vec![text_block("Mid-turn reminder")],
        ),
        DerivedModelMessage {
            tool_calls: vec![ToolCallSpec {
                call_id: "call_1".into(),
                name: "read".into(),
                raw_arguments: r#"{"path":"README.md"}"#.into(),
            }],
            ..mk_msg(
                4,
                DerivedRole::Assistant,
                vec![
                    ContentBlock::Thinking {
                        text: "private thoughts".into(),
                        signature: None,
                        redacted: false,
                    },
                    text_block("Reading file now."),
                ],
            )
        },
        DerivedModelMessage {
            call_id: Some("call_1".into()),
            is_error: true,
            ..mk_msg(5, DerivedRole::Tool, vec![text_block("file body")])
        },
        DerivedModelMessage {
            call_id: Some("call_2".into()),
            ..mk_msg(
                6,
                DerivedRole::Tool,
                vec![
                    text_block("screenshot result"),
                    ContentBlock::ImageRef {
                        media_id: "att-img-1".into(),
                        mime_type: "image/png".into(),
                        offloaded: false,
                    },
                ],
            )
        },
    ];
    let tools = vec![ToolDefinition::new(
        "read",
        "Read a file",
        json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    )];
    let req = ModelStepRequest {
        header: &header,
        messages: &messages,
        tools: &tools,
        cache_hints: vec![],
        turn: 1,
        step: 2,
    };

    let body = client.build_request_body(&req);
    assert_eq!(body["model"], "gpt-4.1");
    assert_eq!(body["stream"], true);
    assert_eq!(body["instructions"], "Leading system A\n\nLeading system B");
    assert_eq!(body["max_output_tokens"], 4096);
    assert_eq!(body["reasoning"], json!({"effort": "high"}));
    assert_eq!(body["parallel_tool_calls"], true);

    // Negative assertions: zero Chat-Completions-only keys.
    assert!(body.get("messages").is_none());
    assert!(body.get("stream_options").is_none());
    assert!(body.get("max_tokens").is_none());
    assert!(body.get("max_completion_tokens").is_none());
    assert!(body.get("reasoning_effort").is_none());

    // Flat Responses tools.
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["name"], "read");
    assert!(body["tools"][0].get("function").is_none());

    let input = body["input"].as_array().unwrap();
    // 0: user message
    assert_eq!(input[0]["role"], "user");
    assert_eq!(input[0]["content"][0]["type"], "input_text");
    assert_eq!(input[0]["content"][2]["type"], "input_image");
    assert_eq!(
        input[0]["content"][2]["image_url"],
        "data:image/png;base64,iVBORw0KGgo="
    );
    assert_eq!(input[0]["content"][3]["text"], "[Earlier image omitted]");

    // 1: mid-conversation system -> developer message
    assert_eq!(input[1]["type"], "message");
    assert_eq!(input[1]["role"], "developer");
    assert_eq!(input[1]["content"][0]["text"], "Mid-turn reminder");

    // 2: assistant message with output_text only (Thinking skipped)
    assert_eq!(input[2]["role"], "assistant");
    assert_eq!(input[2]["content"].as_array().unwrap().len(), 1);
    assert_eq!(input[2]["content"][0]["type"], "output_text");
    assert_eq!(input[2]["content"][0]["text"], "Reading file now.");

    // 3: top-level function_call
    assert_eq!(input[3]["type"], "function_call");
    assert_eq!(input[3]["call_id"], "call_1");
    assert_eq!(input[3]["name"], "read");
    assert_eq!(input[3]["arguments"], r#"{"path":"README.md"}"#);

    // 4: text-only function_call_output (no is_error field)
    assert_eq!(input[4]["type"], "function_call_output");
    assert_eq!(input[4]["call_id"], "call_1");
    assert_eq!(input[4]["output"], "file body");
    assert!(input[4].get("is_error").is_none());

    // 5: multimodal function_call_output
    assert_eq!(input[5]["type"], "function_call_output");
    assert_eq!(input[5]["call_id"], "call_2");
    let multi_out = input[5]["output"].as_array().unwrap();
    assert_eq!(multi_out[0]["type"], "input_text");
    assert_eq!(multi_out[1]["type"], "input_image");
    assert_eq!(
        multi_out[1]["image_url"],
        "data:image/png;base64,iVBORw0KGgo="
    );
}

#[test]
fn responses_accumulator_handles_real_openai_sse_text_reasoning_parallel_tools_and_usage() {
    let mut acc = OpenAiResponsesAccumulator::default();
    let seen = Mutex::new(Vec::new());
    let cb = |f: CompactStreamFrame| seen.lock().unwrap().push(f);

    for (ev, body) in [
        (
            "response.reasoning_summary_text.delta",
            json!({"type":"response.reasoning_summary_text.delta","delta":"Checking repo..."}),
        ),
        (
            "response.reasoning_summary_text.done",
            json!({"type":"response.reasoning_summary_text.done","text":"Checking repo..."}),
        ),
        (
            "response.output_text.delta",
            json!({"type":"response.output_text.delta","delta":"Working on it."}),
        ),
        (
            "response.output_text.done",
            json!({"type":"response.output_text.done","text":"Working on it."}),
        ),
        (
            "response.output_item.added",
            json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_a","name":"read","arguments":""}}),
        ),
        (
            "response.output_item.added",
            json!({"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","id":"fc_2","call_id":"call_b","name":"grep","arguments":""}}),
        ),
        // Real OpenAI sends item_id + output_index (omitting call_id) on argument deltas.
        (
            "response.function_call_arguments.delta",
            json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":1,"delta":"{\"path\":"}),
        ),
        (
            "response.function_call_arguments.delta",
            json!({"type":"response.function_call_arguments.delta","item_id":"fc_2","output_index":2,"delta":"{\"pattern\":\"foo\"}"}),
        ),
        (
            "response.function_call_arguments.delta",
            json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":1,"delta":"\"a.rs\"}"}),
        ),
        (
            "response.function_call_arguments.done",
            json!({"type":"response.function_call_arguments.done","item_id":"fc_1","output_index":1,"arguments":"{\"path\":\"a.rs\"}"}),
        ),
        (
            "response.output_item.done",
            json!({"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_a","name":"read","arguments":"{\"path\":\"a.rs\"}"}}),
        ),
        (
            "response.completed",
            json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":500,"output_tokens":80,"input_tokens_details":{"cached_tokens":320}}}}),
        ),
    ] {
        acc.apply_event(Some(ev), &body, &cb).unwrap();
    }

    let out = acc.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(
        out.content,
        vec![
            ContentBlock::Thinking {
                text: "Checking repo...".into(),
                signature: None,
                redacted: false,
            },
            ContentBlock::Text {
                text: "Working on it.".into(),
            },
        ]
    );
    assert_eq!(out.tool_calls.len(), 2);
    assert_eq!(out.tool_calls[0].call_id, "call_a");
    assert_eq!(out.tool_calls[0].name, "read");
    assert_eq!(out.tool_calls[0].raw_arguments, "{\"path\":\"a.rs\"}");
    assert_eq!(out.tool_calls[1].call_id, "call_b");
    assert_eq!(out.tool_calls[1].name, "grep");
    assert_eq!(out.tool_calls[1].raw_arguments, "{\"pattern\":\"foo\"}");
    assert_eq!(out.stop_reason, Some(StopReason::ToolUse));
    let u = out.usage.unwrap();
    assert_eq!(u.prompt_tokens, 500);
    assert_eq!(u.completion_tokens, 80);
    assert_eq!(u.cached_tokens, 320);

    // Ensure .done events did NOT emit duplicate frames.
    let frames = seen.lock().unwrap().clone();
    assert_eq!(frames.len(), 7);
}

#[test]
fn responses_accumulator_handles_mock_llm_call_id_only_deltas_and_done_fallbacks() {
    let cb = |_: CompactStreamFrame| {};

    // Case A: mock_llm.mjs format (output_index + call_id, no item_id).
    let mut acc_a = OpenAiResponsesAccumulator::default();
    acc_a
        .apply_event(
            Some("response.output_item.added"),
            &json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_mock","call_id":"call_mock_1","name":"write","arguments":""}}),
            &cb,
        )
        .unwrap();
    acc_a
        .apply_event(
            Some("response.function_call_arguments.delta"),
            &json!({"type":"response.function_call_arguments.delta","output_index":0,"call_id":"call_mock_1","delta":"{\"path\":\"x.txt\"}"}),
            &cb,
        )
        .unwrap();
    acc_a
        .apply_event(
            Some("response.completed"),
            &json!({"type":"response.completed","response":{"status":"completed"}}),
            &cb,
        )
        .unwrap();
    let out_a = acc_a.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(out_a.tool_calls.len(), 1);
    assert_eq!(out_a.tool_calls[0].call_id, "call_mock_1");
    assert_eq!(out_a.tool_calls[0].name, "write");
    assert_eq!(out_a.tool_calls[0].raw_arguments, "{\"path\":\"x.txt\"}");

    // Case B: output_item.done without prior deltas.
    let mut acc_b = OpenAiResponsesAccumulator::default();
    acc_b
        .apply_event(
            None,
            &json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","summary":[{"type":"summary_text","text":"quiet thought"}]}}),
            &cb,
        )
        .unwrap();
    acc_b
        .apply_event(
            Some("message"),
            &json!({"type":"response.output_item.done","output_index":1,"item":{"type":"message","content":[{"type":"output_text","text":"done text"}]}}),
            &cb,
        )
        .unwrap();
    acc_b
        .apply_event(
            None,
            &json!({"type":"response.output_item.done","output_index":2,"item":{"type":"function_call","id":"fc_3","call_id":"call_3","name":"list","arguments":"{\"path\":\".\"}"}}),
            &cb,
        )
        .unwrap();
    acc_b
        .apply_event(
            Some("response.completed"),
            &json!({"response":{"status":"completed"}}),
            &cb,
        )
        .unwrap();
    let out_b = acc_b.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(
        out_b.content,
        vec![
            ContentBlock::Thinking {
                text: "quiet thought".into(),
                signature: None,
                redacted: false,
            },
            ContentBlock::Text {
                text: "done text".into(),
            },
        ]
    );
    assert_eq!(out_b.tool_calls.len(), 1);
    assert_eq!(out_b.tool_calls[0].raw_arguments, "{\"path\":\".\"}");

    // Case C: output_text.done after delta does not duplicate text.
    let mut acc_c = OpenAiResponsesAccumulator::default();
    acc_c
        .apply_event(
            None,
            &json!({"type":"response.output_text.delta","delta":"hello"}),
            &cb,
        )
        .unwrap();
    acc_c
        .apply_event(
            Some("message"),
            &json!({"type":"response.output_text.done","text":"hello"}),
            &cb,
        )
        .unwrap();
    acc_c
        .apply_event(
            Some("response.completed"),
            &json!({"response":{"status":"completed"}}),
            &cb,
        )
        .unwrap();
    let out_c = acc_c.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(
        out_c.content,
        vec![ContentBlock::Text {
            text: "hello".into()
        }]
    );
}

#[test]
fn responses_accumulator_maps_incomplete_refusal_and_failed_errors() {
    let cb = |_: CompactStreamFrame| {};

    // max_output_tokens
    let mut acc_max = OpenAiResponsesAccumulator::default();
    acc_max
        .apply_event(
            Some("response.output_text.delta"),
            &json!({"type":"response.output_text.delta","delta":"partial"}),
            &cb,
        )
        .unwrap();
    acc_max
        .apply_event(
            Some("response.incomplete"),
            &json!({"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}}),
            &cb,
        )
        .unwrap();
    let out_max = acc_max.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(out_max.stop_reason, Some(StopReason::MaxTokens));

    // content_filter
    let mut acc_refusal = OpenAiResponsesAccumulator::default();
    acc_refusal
        .apply_event(
            Some("response.refusal.delta"),
            &json!({"type":"response.refusal.delta","delta":"cannot comply"}),
            &cb,
        )
        .unwrap();
    acc_refusal
        .apply_event(
            Some("response.incomplete"),
            &json!({"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"content_filter"}}}),
            &cb,
        )
        .unwrap();
    let out_refusal = acc_refusal.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(out_refusal.stop_reason, Some(StopReason::Refusal));

    // response.failed -> context_length_exceeded
    let mut acc_fail = OpenAiResponsesAccumulator::default();
    let err = acc_fail
        .apply_event(
            Some("response.failed"),
            &json!({"type":"response.failed","response":{"status":"failed","error":{"code":"context_length_exceeded","message":"too many tokens"}}}),
            &cb,
        )
        .unwrap_err();
    assert!(err.to_string().contains("CONTEXT_WINDOW_EXCEEDED"));
    assert!(is_context_overflow_error(&err));
    assert!(acc_fail.finalize("openai_responses", "gpt-4.1").is_err());

    // event: error -> rate_limit_exceeded
    let mut acc_err = OpenAiResponsesAccumulator::default();
    let rate_err = acc_err
        .apply_event(
            Some("error"),
            &json!({"type":"error","code":"rate_limit_exceeded","message":"slow down"}),
            &cb,
        )
        .unwrap_err();
    assert!(rate_err.to_string().contains("RATE_LIMITED"));

    // empty response.completed -> EMPTY_RESPONSE
    let mut acc_empty = OpenAiResponsesAccumulator::default();
    acc_empty
        .apply_event(
            Some("response.completed"),
            &json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
            &cb,
        )
        .unwrap();
    let empty_err = acc_empty
        .finalize("openai_responses", "gpt-4.1")
        .unwrap_err();
    assert!(empty_err.to_string().contains("EMPTY_RESPONSE"));
}

#[tokio::test]
async fn responses_client_live_loopback_http_sse_roundtrip_and_done_marker() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured_requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap_clone = Arc::clone(&captured_requests);

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 16384];
            let n = sock.read(&mut buf).await.unwrap();
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            cap_clone.lock().unwrap().push(raw);

            let sse = concat!(
                "event: response.reasoning_summary_text.delta\n",
                "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"think \"}\n\n",
                "event: response.output_text.delta\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello world\"}\n\n",
                "event: response.completed\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":42,\"output_tokens\":9,\"input_tokens_details\":{\"cached_tokens\":10}}}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = sse_http_response(sse);
            sock.write_all(resp.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
        }
    });

    let cfg = LlmProviderConfig::openai_responses("sk-live-test", "gpt-4.1")
        .with_base_url(Some(&format!("http://{addr}/v1")))
        .with_allow_loopback(true);

    let direct_client = OpenAiResponsesClient::new(cfg.clone()).unwrap();
    assert_eq!(
        direct_client.endpoint_url(),
        format!("http://{addr}/v1/responses")
    );
    assert_eq!(
        direct_client.models_url(),
        format!("http://{addr}/v1/models")
    );

    let full_url_client = OpenAiResponsesClient::new(
        cfg.clone()
            .with_base_url(Some(&format!("http://{addr}/v1/responses"))),
    )
    .unwrap();
    assert_eq!(
        full_url_client.endpoint_url(),
        format!("http://{addr}/v1/responses")
    );
    assert_eq!(
        full_url_client.models_url(),
        format!("http://{addr}/v1/models")
    );

    let header = EpochHeader {
        provider: "openai_responses".into(),
        model: "gpt-4.1".into(),
        reasoning_effort: Some("medium".into()),
        max_tokens: Some(512),
        tool_names: vec![],
    };
    let messages = vec![mk_msg(1, DerivedRole::User, vec![text_block("hi")])];
    let req = ModelStepRequest {
        header: &header,
        messages: &messages,
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };

    // Path 1: via build_surface_model_with_media (OpenAiResponsesClient).
    let model_port = build_surface_model_with_media(cfg.clone(), None).unwrap();
    let out1 = model_port.stream_step(&req, &|_| {}, None).await.unwrap();
    assert_eq!(
        out1.content,
        vec![
            ContentBlock::Thinking {
                text: "think ".into(),
                signature: None,
                redacted: false,
            },
            ContentBlock::Text {
                text: "hello world".into(),
            },
        ]
    );
    assert_eq!(out1.usage.unwrap().prompt_tokens, 42);

    // Path 2: via OpenAiCompatibleClient delegation for ProviderKind::OpenAiResponses.
    let compat_client = OpenAiCompatibleClient::new(cfg).unwrap();
    let out2 = compat_client
        .stream_step(&req, &|_| {}, None)
        .await
        .unwrap();
    assert_eq!(out2.content, out1.content);

    server.await.unwrap();
    let raw_reqs = captured_requests.lock().unwrap();
    assert_eq!(raw_reqs.len(), 2);
    for raw in raw_reqs.iter() {
        assert!(raw.starts_with("POST /v1/responses HTTP/1.1"));
        assert!(raw
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-live-test"));
        assert!(!raw.contains("stream_options"));
        assert!(raw.contains("\"input\""));
    }
}

#[tokio::test]
async fn responses_client_enforces_ssrf_policy_and_loopback_toggle() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            for blocked in [
                "http://127.0.0.1:8080/v1",
                "http://localhost:8080/v1",
                "http://169.254.169.254/v1",
                "http://10.0.0.1/v1",
                "http://100.64.0.1/v1",
                "http://[::ffff:169.254.169.254]/v1",
            ] {
                let cfg = LlmProviderConfig::openai_responses("k", "gpt-4.1")
                    .with_base_url(Some(blocked));
                let err = OpenAiResponsesClient::new(cfg).err().unwrap().to_string();
                assert!(
                    err.contains("SSRF_DENIED"),
                    "expected SSRF_DENIED for {blocked}, got {err}"
                );
            }

            let loopback_ok = LlmProviderConfig::openai_responses("k", "gpt-4.1")
                .with_base_url(Some("http://127.0.0.1:8080/v1"))
                .with_allow_loopback(true);
            assert!(OpenAiResponsesClient::new(loopback_ok).is_ok());

            for still_blocked in [
                "http://169.254.169.254/v1",
                "http://[::ffff:169.254.169.254]/v1",
            ] {
                let cfg = LlmProviderConfig::openai_responses("k", "gpt-4.1")
                    .with_base_url(Some(still_blocked))
                    .with_allow_loopback(true);
                let err = OpenAiResponsesClient::new(cfg).err().unwrap().to_string();
                assert!(err.contains("SSRF_DENIED"));
            }
        },
    )
    .await;
}

#[test]
fn responses_accumulator_deduplicates_non_delta_done_to_item_done_and_preserves_mixed_completed() {
    // 1. Non-delta reasoning + text .done followed by output_item.done + response.completed.
    let mut acc = OpenAiResponsesAccumulator::default();
    let seen = Mutex::new(Vec::new());
    let cb = |f: CompactStreamFrame| seen.lock().unwrap().push(f);
    for (ev, body) in [
        (
            "response.reasoning_summary_text.done",
            json!({"type":"response.reasoning_summary_text.done","text":"SingleThought"}),
        ),
        (
            "response.output_item.done",
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","summary":[{"type":"summary_text","text":"SingleThought"}]}}),
        ),
        (
            "response.output_text.done",
            json!({"type":"response.output_text.done","text":"SingleAnswer"}),
        ),
        (
            "response.output_item.done",
            json!({"type":"response.output_item.done","output_index":1,"item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"SingleAnswer"}]}}),
        ),
        (
            "response.completed",
            json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"reasoning","summary":[{"type":"summary_text","text":"SingleThought"}]},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"SingleAnswer"}]}]}}),
        ),
    ] {
        acc.apply_event(Some(ev), &body, &cb).unwrap();
    }
    let out = acc.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(
        out.content,
        vec![
            ContentBlock::Thinking {
                text: "SingleThought".into(),
                signature: None,
                redacted: false,
            },
            ContentBlock::Text {
                text: "SingleAnswer".into(),
            },
        ]
    );
    assert_eq!(seen.lock().unwrap().len(), 2);

    // 2. Non-delta refusal.done followed by output_item.done + response.completed.
    let mut ref_acc = OpenAiResponsesAccumulator::default();
    let ref_frames = Mutex::new(Vec::new());
    let ref_cb = |f: CompactStreamFrame| ref_frames.lock().unwrap().push(f);
    for (ev, body) in [
        (
            "response.refusal.done",
            json!({"type":"response.refusal.done","refusal":"Cannot comply."}),
        ),
        (
            "response.output_item.done",
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"Cannot comply."}]}}),
        ),
        (
            "response.completed",
            json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"Cannot comply."}]}]}}),
        ),
    ] {
        ref_acc.apply_event(Some(ev), &body, &ref_cb).unwrap();
    }
    let ref_out = ref_acc.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(
        ref_out.content,
        vec![ContentBlock::Text {
            text: "Cannot comply.".into()
        }]
    );
    assert_eq!(ref_out.stop_reason, Some(StopReason::Refusal));
    assert_eq!(ref_frames.lock().unwrap().len(), 1);

    // 3. Mixed stream: streamed reasoning delta + unstreamed message & function_call in response.completed.
    let mut mix_acc = OpenAiResponsesAccumulator::default();
    let mix_frames = Mutex::new(Vec::new());
    let mix_cb = |f: CompactStreamFrame| mix_frames.lock().unwrap().push(f);
    mix_acc
        .apply_event(
            Some("response.reasoning_summary_text.delta"),
            &json!({"type":"response.reasoning_summary_text.delta","delta":"Step A"}),
            &mix_cb,
        )
        .unwrap();
    mix_acc
        .apply_event(
            Some("response.completed"),
            &json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"reasoning","summary":[{"type":"summary_text","text":"Step A"}]},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Calling read"}]},{"type":"function_call","id":"fc_mix","call_id":"call_mix","name":"read","arguments":"{\"path\":\"a.rs\"}"}]}}),
            &mix_cb,
        )
        .unwrap();
    let mix_out = mix_acc.finalize("openai_responses", "gpt-4.1").unwrap();
    assert_eq!(
        mix_out.content,
        vec![
            ContentBlock::Thinking {
                text: "Step A".into(),
                signature: None,
                redacted: false,
            },
            ContentBlock::Text {
                text: "Calling read".into(),
            },
        ]
    );
    assert_eq!(mix_out.tool_calls.len(), 1);
    assert_eq!(mix_out.tool_calls[0].call_id, "call_mix");
    assert_eq!(mix_out.tool_calls[0].raw_arguments, "{\"path\":\"a.rs\"}");
    assert_eq!(mix_frames.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn responses_client_classifies_plain_text_sse_error_event() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let sse = "event: error\ndata: upstream gateway overloaded\n\n";
        sock.write_all(sse_http_response(sse).as_bytes())
            .await
            .unwrap();
        let _ = sock.shutdown().await;
    });
    let cfg = LlmProviderConfig::openai_responses("sk-live-test", "gpt-4.1")
        .with_base_url(Some(&format!("http://{addr}/v1")))
        .with_allow_loopback(true);
    let client = OpenAiResponsesClient::new(cfg).unwrap();
    let header = EpochHeader {
        provider: "openai_responses".into(),
        model: "gpt-4.1".into(),
        reasoning_effort: None,
        max_tokens: Some(128),
        tool_names: vec![],
    };
    let msgs = vec![mk_msg(1, DerivedRole::User, vec![text_block("hi")])];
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
    assert!(!err.to_string().contains("upstream gateway overloaded"));
    server.await.unwrap();
}
