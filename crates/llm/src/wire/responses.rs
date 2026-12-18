use super::*;
impl Codec<'_> {
    pub(crate) fn responses(&self, req: &ModelStepRequest<'_>) -> Value {
        let image_resolver = self.image_resolver;
        let model = if req.header.model.trim().is_empty() {
            self.default_model.to_owned()
        } else {
            req.header.model.clone()
        };

        let mut seen_non_system = false;
        let mut leading_instructions = Vec::new();
        let mut input = Vec::new();

        for msg in req.messages {
            match msg.role {
                DerivedRole::System => {
                    let text = join_non_thinking_text(&msg.content);
                    if text.is_empty() {
                        continue;
                    }
                    if !seen_non_system {
                        leading_instructions.push(text);
                    } else {
                        input.push(json!({
                            "type": "message",
                            "role": "developer",
                            "content": [{ "type": "input_text", "text": text }],
                        }));
                    }
                }
                DerivedRole::User => {
                    seen_non_system = true;
                    let mut parts = encode_input_parts(&msg.content, image_resolver);
                    if parts.is_empty() {
                        parts.push(json!({ "type": "input_text", "text": "" }));
                    }
                    input.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": parts,
                    }));
                }
                DerivedRole::Assistant => {
                    seen_non_system = true;
                    let assistant_parts: Vec<Value> = msg
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Text { text } if !text.is_empty() => {
                                Some(json!({ "type": "output_text", "text": text }))
                            }
                            ContentBlock::Text { .. } => None,
                            ContentBlock::SpillPreview {
                                spill_id, preview, ..
                            } => Some(json!({
                                "type": "output_text",
                                "text": format!("[spill:{spill_id}]\n{preview}"),
                            })),
                            ContentBlock::ImageRef { .. } => Some(json!({
                                "type": "output_text",
                                "text": "[Earlier image omitted]",
                            })),
                            ContentBlock::Thinking { .. } => None,
                        })
                        .collect();
                    if !assistant_parts.is_empty() {
                        input.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": assistant_parts,
                        }));
                    }
                    for tc in &msg.tool_calls {
                        let args = if tc.raw_arguments.trim().is_empty() {
                            "{}".to_string()
                        } else {
                            tc.raw_arguments.clone()
                        };
                        input.push(json!({
                            "type": "function_call",
                            "call_id": tc.call_id,
                            "name": tc.name,
                            "arguments": args,
                        }));
                    }
                }
                DerivedRole::Tool => {
                    seen_non_system = true;
                    let has_live_images = msg.content.iter().any(|b| {
                        matches!(
                            b,
                            ContentBlock::ImageRef {
                                offloaded: false,
                                ..
                            }
                        )
                    });
                    let output = if has_live_images {
                        Value::Array(encode_input_parts(&msg.content, image_resolver))
                    } else {
                        Value::String(join_non_thinking_text(&msg.content))
                    };
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": msg.call_id.clone().unwrap_or_default(),
                        "output": output,
                    }));
                }
            }
        }

        let mut body = json!({
            "model": model,
            "input": input,
            "stream": true,
        });

        if !leading_instructions.is_empty() {
            body["instructions"] = json!(leading_instructions.join("\n\n"));
        }
        if let Some(max_tokens) = req.header.max_tokens.or(self.default_max_tokens) {
            body["max_output_tokens"] = json!(max_tokens);
        }
        if let Some(temp) = self.default_temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(effort) = req
            .header
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            body["reasoning"] = json!({ "effort": effort });
        }
        if !req.tools.is_empty() {
            body["tools"] = json!(req
                .tools
                .iter()
                .map(encode_responses_tool)
                .collect::<Vec<_>>());
            body["parallel_tool_calls"] = json!(!req.tools.iter().any(|t| t.exclusive));
        }
        body
    }
}

fn encode_responses_tool(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.input_schema,
    })
}

fn join_non_thinking_text(blocks: &[ContentBlock]) -> String {
    blocks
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
        .join("\n")
}

fn encode_input_parts(
    blocks: &[ContentBlock],
    image_resolver: Option<&dyn ImageBlobResolver>,
) -> Vec<Value> {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(json!({ "type": "input_text", "text": text })),
            ContentBlock::SpillPreview {
                spill_id, preview, ..
            } => Some(json!({
                "type": "input_text",
                "text": format!("[spill:{spill_id}]\n{preview}"),
            })),
            ContentBlock::ImageRef {
                media_id,
                mime_type,
                offloaded,
            } => {
                if *offloaded {
                    Some(json!({ "type": "input_text", "text": "[Earlier image omitted]" }))
                } else {
                    let url = resolve_openai_image_url(media_id, mime_type, image_resolver);
                    Some(json!({ "type": "input_image", "image_url": url }))
                }
            }
            ContentBlock::Thinking { .. } => None,
        })
        .collect()
}
