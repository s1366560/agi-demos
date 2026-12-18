use super::protocol::process;
use serde_json::{json, Value};

fn request(kind: &str) -> Value {
    json!({
        "kind":kind,
        "header":{"provider":"deepseek","model":"chat-1","reasoning_effort":"none","max_tokens":128,"tool_names":["search"]},
        "messages":[
            {"seq":1,"role":"system","content":[{"kind":"text","text":"system"}]},
            {"seq":2,"role":"user","content":[{"kind":"text","text":"question"}]}
        ],
        "tools":[{"name":"search","description":"search","input_schema":{"type":"object"}}],
        "exclusive":true,
        "temperature":0.3,"cache_hints":["system_prefix","tool_definitions","last_user_turn"]
    })
}

#[test]
fn the_package_assembles_all_model_families_without_transport_settings() {
    let chat = process("model.request", request("chat")).unwrap();
    assert_eq!(chat["model"], "chat-1");
    assert_eq!(chat["stream_options"]["include_usage"], true);
    assert_eq!(chat["thinking"]["type"], "disabled");
    assert_eq!(chat["tools"][0]["function"]["name"], "search");
    assert_eq!(chat["parallel_tool_calls"], false);
    let messages = process("model.request", request("anthropic")).unwrap();
    assert_eq!(messages["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(messages["tool_choice"]["disable_parallel_tool_use"], true);
    assert_eq!(messages["messages"][0]["role"], "user");
    let responses = process("model.request", request("responses")).unwrap();
    assert_eq!(responses["input"][0]["content"][0]["text"], "question");
    assert_eq!(responses["instructions"], "system");
    assert_eq!(responses["tools"][0]["name"], "search");
    assert_eq!(responses["max_output_tokens"], 128);
    let mut bad = request("chat");
    bad["base_url"] = json!("forged");
    assert!(process("model.request", bad).is_err());
    assert!(process("model.unsupported", json!({})).is_err());
}

#[test]
fn the_package_decodes_stream_events_and_normalizes_deltas() {
    let frame = |kind: &str, event: &str, data: &str| {
        process(
            "model.event",
            json!({"kind":kind,"event":event,"data":data}),
        )
    };
    let chat = frame(
        "chat",
        "",
        r#"{"choices":[{"delta":{"reasoning":"why"},"finish_reason":null}]}"#,
    )
    .unwrap();
    assert_eq!(
        chat["payload"]["choices"][0]["delta"]["reasoning_content"],
        "why"
    );
    let responses = frame(
        "responses",
        "response.output_text.delta",
        r#"{"delta":"text"}"#,
    )
    .unwrap();
    assert_eq!(responses["payload"]["type"], "response.output_text.delta");
    assert_eq!(
        frame("anthropic", "message_stop", "{}").unwrap()["event"],
        "message_stop"
    );
    assert_eq!(frame("chat", "", "[DONE]").unwrap()["done"], true);
    assert!(frame(
        "anthropic",
        "message_stop",
        r#"{"type":"content_block_delta"}"#
    )
    .is_err());
    assert!(frame("chat", "", "invalid").is_err());
}

#[test]
fn chat_policy_decodes_cache_usage_and_validates_tool_fragments() {
    let step = |data: Value| {
        process(
            "model.event",
            json!({"kind":"chat","data":data.to_string()}),
        )
    };
    let frame = step(json!({"choices":[],"usage":{"prompt_cache_hit_tokens":99}})).unwrap();
    assert_eq!(
        frame["payload"]["usage"]["prompt_tokens_details"]["cached_tokens"],
        99
    );
    let call = step(
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{"}}]}}]}),
    )
    .unwrap();
    assert_eq!(
        call["payload"]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
        "{"
    );
    assert!(step(json!({"choices":[{"delta":{"tool_calls":[{"index":-1}]}}]})).is_err());
    assert!(step(json!({"choices":[{"delta":{},"finish_reason":"made_up"}]})).is_err());
}

#[test]
fn chat_stream_joins_text_parts_and_rejects_mixed_content() {
    let step = |content: Value| {
        let data = json!({"choices":[{"delta":{"content":content,"reasoning":"why"}}]});
        process(
            "model.event",
            json!({"kind":"chat","data":data.to_string()}),
        )
        .map(|event| event["payload"]["choices"][0]["delta"].clone())
    };
    let text = json!({"type":"text", "text":"甲 "});
    let delta = step(json!([text, {"type":"text", "text":"乙"}])).unwrap();
    assert_eq!(delta, json!({"content":"甲 乙", "reasoning_content":"why"}));
    assert_eq!(step(json!([])).unwrap()["content"], "");
    for scalar in [json!("ordinary"), Value::Null] {
        assert_eq!(step(scalar.clone()).unwrap()["content"], scalar);
    }
    for invalid in [
        json!({"type":"text"}),
        json!({"type":"text","text":123}),
        json!({"type":"image_url","text":"discarded"}),
        json!(null),
    ] {
        assert!(step(json!([text, invalid])).is_err());
    }
}
