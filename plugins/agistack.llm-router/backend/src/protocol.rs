//! Pure protocol operations. A single guest can serve interleaved streams
//! without retaining prompts, frames, authority or parser state between calls.
use agistack_llm::wire::{ModelInput, Protocol};
use serde::Deserialize;
use serde_json::{json, Value};

type Result<T> = std::result::Result<T, &'static str>;

pub fn process(operation: &str, input: Value) -> Result<Value> {
    match operation {
        "model.request" => request(serde_json::from_value(input).map_err(|_| "invalid request")?),
        "model.event" => event(serde_json::from_value(input).map_err(|_| "invalid event")?),
        _ => Err("unsupported model operation"),
    }
}

fn request(input: ModelInput) -> Result<Value> {
    if input.header.model.trim().is_empty() {
        return Err("model required");
    }
    let protocol = input.kind;
    let mut body = input.encode();
    if matches!(protocol, Protocol::Chat) {
        body["stream_options"] = json!({"include_usage": true});
    }
    Ok(body)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    kind: Protocol,
    event: Option<String>,
    data: String,
}

fn event(input: Event) -> Result<Value> {
    let name = input
        .event
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw = input.data.trim();
    if name == Some("ping") && raw.is_empty() {
        return Ok(json!({"skip":true}));
    }
    if raw == "[DONE]" && name != Some("error") {
        return Ok(json!({"done":true}));
    }
    let mut payload: Value = match serde_json::from_str(raw) {
        Ok(Value::Object(fields)) => Value::Object(fields),
        Err(_) if name == Some("error") => json!({"type":"error","message":raw}),
        _ => return Err("invalid stream data"),
    };
    let mut event = name.map(ToOwned::to_owned);
    if name != Some("error") && payload["error"].is_null() && payload["type"] != "error" {
        match input.kind {
            Protocol::Chat => normalize_chat(&mut payload)?,
            Protocol::Anthropic | Protocol::Responses => {
                let explicit = name.filter(|s| *s != "message");
                let kind = payload["type"].as_str().filter(|s| !s.is_empty());
                if matches!((explicit,kind),(Some(a),Some(b)) if a!=b) {
                    return Err("event type mismatch");
                }
                if let Some(tag) = kind.or(explicit).map(str::to_owned) {
                    payload["type"] = json!(tag);
                    event = Some(tag);
                }
            }
        }
    }
    Ok(json!({"event":event,"payload":payload}))
}

fn normalize_chat(payload: &mut Value) -> Result<()> {
    // DeepSeek reports cache hits as a sibling counter. Keep the standard
    // detailed value authoritative if the provider emitted both forms.
    if let Some(hits) = payload["usage"]["prompt_cache_hit_tokens"].as_u64() {
        let details = &mut payload["usage"]["prompt_tokens_details"];
        if details.is_null() {
            *details = json!({});
        }
        if let Some(fields) = details.as_object_mut() {
            fields.entry("cached_tokens").or_insert_with(|| json!(hits));
        }
    }
    let choices = payload["choices"].as_array_mut().ok_or("missing choices")?;
    let Some(first) = choices.first_mut() else {
        return Ok(());
    };
    if !first.is_object() {
        return Err("malformed choice");
    }
    match first.get("finish_reason").filter(|v| !v.is_null()) {
        Some(value) if value == "function_call" => first["finish_reason"] = json!("tool_calls"),
        Some(value)
            if !matches!(
                value.as_str(),
                Some("tool_calls" | "stop" | "length" | "content_filter")
            ) =>
        {
            return Err("invalid finish reason")
        }
        _ => {}
    }
    if let Some(delta) = first["delta"].as_object_mut() {
        // Some Chat gateways stream a list of text parts instead of a string.
        // Reject mixed fragments before emitting any partial text.
        if let Some(parts) = delta.get("content").and_then(Value::as_array) {
            let mut text = String::new();
            for part in parts {
                if part.get("type").and_then(Value::as_str) != Some("text") {
                    return Err("unsupported chat content part");
                }
                text.push_str(
                    part.get("text")
                        .and_then(Value::as_str)
                        .ok_or("invalid chat text part")?,
                );
            }
            delta.insert("content".into(), Value::String(text));
        }
        if !delta.contains_key("reasoning_content") {
            if let Some(reasoning) = delta.remove("reasoning") {
                delta.insert("reasoning_content".into(), reasoning);
            }
        }
        if let Some(calls) = delta.get("tool_calls").filter(|v| !v.is_null()) {
            for fragment in calls.as_array().ok_or("invalid tool calls")? {
                if !fragment.is_object()
                    || fragment.get("index").is_some_and(|n| n.as_u64().is_none())
                {
                    return Err("invalid tool index");
                }
                if let Some(func) = fragment.get("function").filter(|v| !v.is_null()) {
                    if !func.is_object()
                        || ["name", "arguments"].iter().any(|key| {
                            func.get(*key)
                                .is_some_and(|v| !v.is_null() && !v.is_string())
                        })
                    {
                        return Err("invalid tool fragment");
                    }
                }
            }
        }
    }
    Ok(())
}
