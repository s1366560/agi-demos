//! The adapter owns credentials, endpoint, transport and local image resolution.
//! Guest output is a provider body or one decoded SSE event, never a URL or
//! a set of HTTP options. No native fallback after a policy was selected.
use std::{collections::HashMap, sync::Arc};

use agistack_core::agent::{
    loop_driver::ModelStepRequest,
    session::{ContentBlock, DerivedModelMessage},
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    error::{stream_error, LlmErrorCode},
    http_guard::race_cancel,
    wire::{resolve_openai_image_url, ModelInput, Protocol},
    ImageBlobResolver, LlmProviderConfig, ProviderKind,
};

#[async_trait]
pub trait ModelPolicy: Send + Sync + std::fmt::Debug {
    async fn apply(&self, operation: &str, input: Value) -> CoreResult<Value>;
}

impl LlmProviderConfig {
    pub fn with_policy(mut self, policy: Arc<dyn ModelPolicy>) -> Self {
        self.policy = Some(policy);
        self
    }
    fn protocol(&self) -> Protocol {
        match self.kind {
            ProviderKind::Anthropic => Protocol::Anthropic,
            ProviderKind::OpenAiResponses => Protocol::Responses,
            _ => Protocol::Chat,
        }
    }
}

fn invalid() -> CoreError {
    stream_error(LlmErrorCode::InvalidStream)
}

#[derive(Default)]
struct Media {
    // The table lives only for this request. The guest cannot ask the host
    // to read a path or resolve a media ID from another turn.
    entries: HashMap<String, (String, String)>,
}

impl Media {
    fn protect(&mut self, messages: &mut [DerivedModelMessage]) {
        for msg in messages {
            for block in &mut msg.content {
                if let ContentBlock::ImageRef {
                    media_id,
                    mime_type,
                    offloaded,
                } = block
                {
                    let token = format!("data:agistack-media,{}", uuid::Uuid::new_v4());
                    let original = std::mem::replace(media_id, token.clone());
                    if !*offloaded {
                        self.entries.insert(token, (original, mime_type.clone()));
                    }
                }
            }
        }
    }

    fn restore(
        &mut self,
        body: &mut Value,
        protocol: Protocol,
        resolver: Option<&dyn ImageBlobResolver>,
    ) -> CoreResult<()> {
        let key = if matches!(protocol, Protocol::Responses) {
            "input"
        } else {
            "messages"
        };
        for item in body[key].as_array_mut().ok_or_else(invalid)? {
            for key in ["content", "output"] {
                if let Some(parts) = item.get_mut(key).and_then(Value::as_array_mut) {
                    self.restore_parts(parts, protocol, resolver)?;
                }
            }
        }
        Ok(())
    }

    fn restore_parts(
        &mut self,
        parts: &mut [Value],
        protocol: Protocol,
        resolver: Option<&dyn ImageBlobResolver>,
    ) -> CoreResult<()> {
        for part in parts {
            let kind = part["type"].as_str().unwrap_or("");
            if kind == "tool_result" && matches!(protocol, Protocol::Anthropic) {
                if let Some(blocks) = part["content"].as_array_mut() {
                    self.restore_parts(blocks, protocol, resolver)?;
                }
                continue;
            }
            let path = match (protocol, kind) {
                (Protocol::Chat, "image_url") => "/image_url/url",
                (Protocol::Responses, "input_image") => "/image_url",
                (Protocol::Anthropic, "image") => "/source/data",
                (_, "image" | "input_image" | "image_url") => return Err(invalid()),
                _ => continue,
            };
            let token = part
                .pointer(path)
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            let (id, mime) = self.entries.remove(token).ok_or_else(invalid)?;
            if matches!(protocol, Protocol::Anthropic) {
                let (mime, data) = resolver
                    .and_then(|r| r.resolve_image_base64(&id).ok().flatten())
                    .unwrap_or((mime, id));
                part["source"] = json!({"type":"base64","media_type":mime,"data":data});
            } else {
                *part.pointer_mut(path).ok_or_else(invalid)? =
                    Value::String(resolve_openai_image_url(&id, &mime, resolver));
            }
        }
        Ok(())
    }
}

pub(crate) async fn body(
    cfg: &LlmProviderConfig,
    resolver: Option<&dyn ImageBlobResolver>,
    req: &ModelStepRequest<'_>,
    token: &CancellationToken,
    native: impl FnOnce() -> Value,
) -> CoreResult<Value> {
    // The resolved endpoint (which may be an AutoBroker target) owns the
    // output budget. Never expand a truncated review above its advertised
    // limit, including when a guest produced the request body.
    let limit_review = |mut output: Value| {
        if matches!(req.tools, [tool] if tool.exclusive && tool.name == "submit_supervisor_verdict")
        {
            let field = match cfg.protocol() {
                Protocol::Responses => "max_output_tokens",
                Protocol::Anthropic | Protocol::Chat => "max_tokens",
            };
            let cap = req
                .header
                .max_tokens
                .unwrap_or(512)
                .min(cfg.default_max_tokens.unwrap_or(4096));
            let max = u64::from(cap);
            output[field] = json!(output[field].as_u64().unwrap_or(max).min(max));
        }
        output
    };
    let Some(policy) = &cfg.policy else {
        return Ok(limit_review(native()));
    };
    let mut header = req.header.clone();
    if header.model.trim().is_empty() {
        header.model.clone_from(&cfg.default_model);
    }
    header.max_tokens = header.max_tokens.or(cfg.default_max_tokens);
    let model = header.model.clone();
    let mut media = Media::default();
    let mut messages = req.messages.to_vec();
    media.protect(&mut messages);
    let input = ModelInput {
        kind: cfg.protocol(),
        header,
        temperature: cfg.default_temperature,
        messages,
        tools: req.tools.to_vec(),
        exclusive: req.tools.iter().any(|t| t.exclusive),
        cache_hints: req.cache_hints.clone(),
    };
    let input = serde_json::to_value(input).map_err(|_| invalid())?;
    let mut output = race_cancel(token, policy.apply("model.request", input)).await??;
    let fields = output.as_object().ok_or_else(invalid)?;
    if output["model"] != model
        || output["stream"] != true
        || fields.keys().any(|k| {
            matches!(
                k.as_str(),
                "api_key"
                    | "url"
                    | "base_url"
                    | "endpoint"
                    | "headers"
                    | "authorization"
                    | "extra_headers"
            )
        })
    {
        return Err(invalid());
    }
    media.restore(&mut output, cfg.protocol(), resolver)?;
    Ok(limit_review(output))
}

pub(crate) enum Event {
    Skip,
    Done,
    Dispatch(Option<String>, Value),
}

pub(crate) async fn decode(
    config: &LlmProviderConfig,
    token: &CancellationToken,
    kind: Option<&str>,
    data: &str,
) -> CoreResult<Event> {
    let ping = kind == Some("ping") && data.is_empty();
    let done = data == "[DONE]" && kind != Some("error");
    let Some(policy) = &config.policy else {
        if ping {
            return Ok(Event::Skip);
        }
        if done {
            return Ok(Event::Done);
        }
        let payload: Value = serde_json::from_str(data).map_err(|_| {
            if kind == Some("error") {
                crate::error::classify_stream_error(None, data)
            } else {
                invalid()
            }
        })?;
        if !payload.is_object() {
            return Err(invalid());
        }
        return Ok(Event::Dispatch(kind.map(str::to_owned), payload));
    };
    let input = json!({"kind":config.protocol(),"event":kind,"data":data});
    let mut output = race_cancel(token, policy.apply("model.event", input)).await??;
    if output["skip"] == true && ping {
        return Ok(Event::Skip);
    }
    if output["done"] == true && done {
        return Ok(Event::Done);
    }
    if ping || done || !output["payload"].is_object() {
        return Err(invalid());
    }
    let name = output["event"].as_str().map(str::to_owned);
    if kind == Some("error") && name.as_deref() != kind {
        return Err(invalid());
    }
    Ok(Event::Dispatch(name, output["payload"].take()))
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
