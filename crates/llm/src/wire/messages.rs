use super::*;
impl Codec<'_> {
    pub(crate) fn messages(&self, req: &ModelStepRequest<'_>) -> Value {
        let model = if req.header.model.trim().is_empty() {
            self.default_model.to_owned()
        } else {
            req.header.model.clone()
        };
        let max_tokens = req
            .header
            .max_tokens
            .or(self.default_max_tokens)
            .unwrap_or(8192);

        let cache_system = req.cache_hints.contains(&CacheControlHint::SystemPrefix);
        let cache_tools = req.cache_hints.contains(&CacheControlHint::ToolDefinitions);
        let cache_last_user = req.cache_hints.contains(&CacheControlHint::LastUserTurn);

        let resolver = self.image_resolver;
        let mut system_blocks: Vec<Value> = Vec::new();
        let mut messages: Vec<Value> = Vec::new();

        for msg in req.messages {
            match msg.role {
                DerivedRole::System => {
                    for block in &msg.content {
                        let text = content_block_text(block);
                        if !text.is_empty() {
                            system_blocks.push(json!({ "type": "text", "text": text }));
                        }
                    }
                }
                DerivedRole::User => {
                    let blocks = encode_anthropic_blocks(&msg.content, resolver, false);
                    append_merged_message(&mut messages, "user", blocks);
                }
                DerivedRole::Assistant => {
                    let mut blocks = encode_anthropic_blocks(&msg.content, resolver, true);
                    for tc in &msg.tool_calls {
                        let input: Value =
                            serde_json::from_str(&tc.raw_arguments).unwrap_or_else(|_| json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.call_id,
                            "name": tc.name,
                            "input": input,
                        }));
                    }
                    append_merged_message(&mut messages, "assistant", blocks);
                }
                DerivedRole::Tool => {
                    let content = encode_anthropic_blocks(&msg.content, resolver, false);
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": msg.call_id.clone().unwrap_or_default(),
                        "is_error": msg.is_error,
                        "content": content,
                    });
                    append_merged_message(&mut messages, "user", vec![block]);
                }
            }
        }

        if cache_system {
            if let Some(last) = system_blocks.last_mut() {
                last["cache_control"] = json!({ "type": "ephemeral" });
            }
        }

        if cache_last_user {
            if let Some(last_user) = messages
                .iter_mut()
                .rev()
                .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
            {
                if let Some(arr) = last_user.get_mut("content").and_then(Value::as_array_mut) {
                    if let Some(last_block) = arr.last_mut() {
                        last_block["cache_control"] = json!({ "type": "ephemeral" });
                    }
                }
            }
        }

        let mut body = json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": messages,
            "stream": true,
        });

        if !system_blocks.is_empty() {
            body["system"] = Value::Array(system_blocks);
        }

        if let Some(temp) = self.default_temperature {
            body["temperature"] = json!(temp);
        }

        if !req.tools.is_empty() {
            let mut tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.input_schema,
                    })
                })
                .collect();
            if cache_tools {
                if let Some(last) = tools.last_mut() {
                    last["cache_control"] = json!({ "type": "ephemeral" });
                }
            }
            body["tools"] = Value::Array(tools);
            if req.tools.iter().any(|t| t.exclusive) {
                body["tool_choice"] = json!({"type":"auto","disable_parallel_tool_use":true});
            }
        }

        body
    }
}

fn content_block_text(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text { text } => text.clone(),
        ContentBlock::SpillPreview {
            spill_id, preview, ..
        } => format!("[spill:{spill_id}]\n{preview}"),
        ContentBlock::ImageRef { .. } => "[Earlier image omitted]".to_string(),
        ContentBlock::Thinking { .. } => String::new(),
    }
}

fn encode_anthropic_blocks(
    blocks: &[ContentBlock],
    image_resolver: Option<&dyn ImageBlobResolver>,
    allow_thinking: bool,
) -> Vec<Value> {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(json!({ "type": "text", "text": text })),
            ContentBlock::SpillPreview {
                spill_id, preview, ..
            } => Some(json!({
                "type": "text",
                "text": format!("[spill:{spill_id}]\n{preview}")
            })),
            ContentBlock::ImageRef {
                media_id,
                mime_type,
                offloaded,
            } => {
                if *offloaded {
                    Some(json!({ "type": "text", "text": "[Earlier image omitted]" }))
                } else if let Some((resolved_mime, b64)) =
                    image_resolver.and_then(|r| r.resolve_image_base64(media_id).ok().flatten())
                {
                    Some(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": resolved_mime,
                            "data": b64,
                        }
                    }))
                } else {
                    Some(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": media_id,
                        }
                    }))
                }
            }
            ContentBlock::Thinking {
                text,
                signature,
                redacted,
            } => {
                if !allow_thinking {
                    return None;
                }
                if *redacted {
                    let data = if !text.is_empty() {
                        Some(text.as_str())
                    } else {
                        signature.as_deref().filter(|s| !s.is_empty())
                    };
                    data.map(|d| json!({ "type": "redacted_thinking", "data": d }))
                } else {
                    // Anthropic Messages API rejects unsigned thinking blocks with HTTP 400
                    // ("thinking.signature: Field required"). Omit unsigned thinking blocks
                    // (e.g., from cross-provider turns like DeepSeek/OpenAI) safely.
                    signature.as_deref().filter(|s| !s.is_empty()).map(|sig| {
                        json!({
                            "type": "thinking",
                            "thinking": text,
                            "signature": sig,
                        })
                    })
                }
            }
        })
        .collect()
}

fn append_merged_message(messages: &mut Vec<Value>, role: &str, mut blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(Value::as_str) == Some(role) {
            if let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut) {
                arr.append(&mut blocks);
                return;
            }
        }
    }
    messages.push(json!({ "role": role, "content": blocks }));
}
