use super::*;
impl Codec<'_> {
    pub(crate) fn chat(&self, req: &ModelStepRequest<'_>) -> Value {
        let model = if req.header.model.trim().is_empty() {
            self.default_model.to_owned()
        } else {
            req.header.model.clone()
        };

        let resolver = self.image_resolver;
        let messages: Vec<Value> = req
            .messages
            .iter()
            .map(|m| encode_openai_message(m, resolver))
            .collect();

        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": true,
        });

        if let Some(max_tokens) = req.header.max_tokens.or(self.default_max_tokens) {
            body["max_tokens"] = json!(max_tokens);
        }
        if let Some(temp) = self.default_temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(effort) = &req.header.reasoning_effort {
            if req.header.provider == "deepseek" && effort == "none" {
                body["thinking"] = json!({"type":"disabled"});
            } else if !effort.trim().is_empty() {
                body["reasoning_effort"] = json!(effort);
            }
        }
        if !req.tools.is_empty() {
            body["tools"] = json!(req.tools.iter().map(encode_openai_tool).collect::<Vec<_>>());
            body["parallel_tool_calls"] = json!(!req.tools.iter().any(|t| t.exclusive));
        }
        body
    }
}

pub(crate) fn resolve_openai_image_url(
    media_id: &str,
    mime_type: &str,
    image_resolver: Option<&dyn ImageBlobResolver>,
) -> String {
    if media_id.starts_with("http://")
        || media_id.starts_with("https://")
        || media_id.starts_with("data:")
    {
        media_id.to_string()
    } else if let Some((resolved_mime, b64)) =
        image_resolver.and_then(|r| r.resolve_image_base64(media_id).ok().flatten())
    {
        format!("data:{resolved_mime};base64,{b64}")
    } else {
        format!("data:{mime_type};base64,{media_id}")
    }
}

fn encode_openai_tool(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.input_schema,
        }
    })
}

fn encode_openai_message(
    msg: &DerivedModelMessage,
    image_resolver: Option<&dyn ImageBlobResolver>,
) -> Value {
    let role = match msg.role {
        DerivedRole::System => "system",
        DerivedRole::User => "user",
        DerivedRole::Assistant => "assistant",
        DerivedRole::Tool => "tool",
    };

    let has_images = msg.content.iter().any(|b| {
        matches!(
            b,
            ContentBlock::ImageRef {
                offloaded: false,
                ..
            }
        )
    });

    let content_val = if has_images {
        let parts: Vec<Value> = msg
            .content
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
                    } else {
                        let url = resolve_openai_image_url(media_id, mime_type, image_resolver);
                        Some(json!({ "type": "image_url", "image_url": { "url": url } }))
                    }
                }
                ContentBlock::Thinking { .. } => None,
            })
            .collect();
        Value::Array(parts)
    } else {
        let joined = msg
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                ContentBlock::SpillPreview {
                    spill_id, preview, ..
                } => Some(format!("[spill:{spill_id}]\n{preview}")),
                ContentBlock::ImageRef { .. } => Some("[Earlier image omitted]".to_string()),
                ContentBlock::Thinking { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        Value::String(joined)
    };

    let mut obj = json!({
        "role": role,
        "content": content_val,
    });

    if msg.role == DerivedRole::Assistant {
        let reasoning = msg
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Thinking {
                    text,
                    redacted: false,
                    ..
                } if !text.is_empty() => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !reasoning.is_empty() {
            obj["reasoning_content"] = json!(reasoning);
        }
    }

    if let Some(call_id) = &msg.call_id {
        obj["tool_call_id"] = json!(call_id);
    }

    if !msg.tool_calls.is_empty() {
        obj["tool_calls"] = json!(msg
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "id": tc.call_id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.raw_arguments,
                    }
                })
            })
            .collect::<Vec<_>>());
    }

    obj
}
