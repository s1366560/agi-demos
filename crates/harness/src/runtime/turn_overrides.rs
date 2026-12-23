//! Generic per-turn narrowing overrides (`allowed_tools_override`,
//! `system_prompt_override`, `max_steps_override`) and bounded inline
//! attachment ingestion via [`AttachmentStorePort`].

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, StepRoute, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::attachments::AttachmentStorePort;
use crate::preset::AgentPreset;
use crate::subagent_tools::SPAWN_SUBAGENT_TOOL;

pub const MAX_INLINE_ATTACHMENTS: usize = 4;
pub const MAX_INLINE_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnExecutionOverrides {
    #[serde(default)]
    pub allowed_tools_override: Option<Vec<String>>,
    #[serde(default)]
    pub system_prompt_override: Option<String>,
    #[serde(default)]
    pub max_steps_override: Option<u32>,
}

impl TurnExecutionOverrides {
    /// Returns `true` when no narrowing or prompt/step override is configured.
    pub fn is_empty(&self) -> bool {
        self.allowed_tools_override.is_none()
            && self.system_prompt_override.is_none()
            && self.max_steps_override.is_none()
    }
}

/// Optional execution parameters for [`crate::HarnessRuntime::send_operation_for_tenant_with_overrides`].
#[derive(Default)]
pub struct SendOperationOptions<'a> {
    pub preset_id: Option<&'a str>,
    pub attachment_ids: &'a [String],
    pub operation: Option<super::InputFence<'a>>,
    pub overrides: TurnExecutionOverrides,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineAttachmentInput {
    pub media_type: String,
    pub data_base64: String,
    #[serde(default)]
    pub filename: Option<String>,
}

/// Strictly intersect `preset_allowed` with an optional per-turn `override_tools` list.
///
/// - When `override_tools` is `None`, preserves `preset_allowed` and returns `allow_spawn = true`.
/// - When `override_tools` is `Some`, returns the strict intersection (never widening beyond
///   `preset_allowed`, excluding `spawn_subagent`) and forces `allow_spawn = false`.
pub fn narrow_allowed_tools(
    preset_allowed: &[String],
    override_tools: Option<&[String]>,
) -> (Vec<String>, bool) {
    let Some(requested) = override_tools else {
        return (preset_allowed.to_vec(), true);
    };
    let preset_wildcard = preset_allowed.iter().any(|p| p.trim() == "*");
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    if preset_wildcard {
        for raw in requested {
            let tool = raw.trim();
            if tool.is_empty() || tool == SPAWN_SUBAGENT_TOOL {
                continue;
            }
            if seen.insert(tool.to_string()) {
                out.push(tool.to_string());
            }
        }
        return (out, false);
    }
    let preset_set: BTreeSet<&str> = preset_allowed
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != SPAWN_SUBAGENT_TOOL)
        .collect();
    if requested.iter().any(|r| r.trim() == "*") {
        for raw in preset_allowed {
            let tool = raw.trim();
            if tool.is_empty() || tool == SPAWN_SUBAGENT_TOOL {
                continue;
            }
            if seen.insert(tool.to_string()) {
                out.push(tool.to_string());
            }
        }
        return (out, false);
    }
    for raw in requested {
        let tool = raw.trim();
        if tool.is_empty() || tool == SPAWN_SUBAGENT_TOOL {
            continue;
        }
        if preset_set.contains(tool) && seen.insert(tool.to_string()) {
            out.push(tool.to_string());
        }
    }
    (out, false)
}

/// Apply narrowing tool overrides onto a turn's cloned [`AgentPreset`] and normalize
/// an optional ephemeral `system_prompt_override` without mutating `preset.system_prompt`
/// (so persisted `SessionLog` `nodes[0]` always preserves the canonical preset prompt).
pub(crate) fn apply_turn_overrides(
    preset: &mut AgentPreset,
    allowed_tools_override: Option<&[String]>,
    system_prompt_override: Option<&str>,
) -> (Vec<String>, Option<String>) {
    let (allowed, allow_spawn) =
        narrow_allowed_tools(&preset.allowed_tools, allowed_tools_override);
    preset.allowed_tools = allowed.clone();
    preset.can_spawn &= allow_spawn;
    let prompt_override = system_prompt_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (allowed, prompt_override)
}

/// Scope a `system_prompt_override` to one turn (both Turn 1 and follow-up turns)
/// without mutating persisted `SystemMessage` events or Stage-2 compaction anchors.
pub(crate) fn wrap_system_prompt_override(
    inner: Arc<dyn SurfaceModelPort>,
    prompt_override: Option<String>,
) -> Arc<dyn SurfaceModelPort> {
    match prompt_override {
        Some(system_prompt) => Arc::new(SystemPromptOverrideModel {
            inner,
            system_prompt,
        }),
        None => inner,
    }
}

struct SystemPromptOverrideModel {
    inner: Arc<dyn SurfaceModelPort>,
    system_prompt: String,
}

impl SystemPromptOverrideModel {
    fn scoped_messages(&self, history: &[DerivedModelMessage]) -> Vec<DerivedModelMessage> {
        let mut messages = history.to_vec();
        let replacement = vec![ContentBlock::Text {
            text: self.system_prompt.clone(),
        }];
        if let Some(first) = messages
            .first_mut()
            .filter(|m| m.role == DerivedRole::System)
        {
            first.content = replacement;
        } else {
            messages.insert(
                0,
                DerivedModelMessage {
                    seq: 0,
                    role: DerivedRole::System,
                    content: replacement,
                    tool_calls: vec![],
                    call_id: None,
                    is_error: false,
                },
            );
        }
        messages
    }
}

#[async_trait]
impl SurfaceModelPort for SystemPromptOverrideModel {
    fn supervision_binding(&self) -> Option<String> {
        self.inner.supervision_binding()
    }

    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let view = self.scoped_messages(messages);
        self.inner.generate_step(header, &view).await
    }

    async fn stream_step(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        self.stream_attempt(request, on_frame, cancel, &StepRoute::default())
            .await
    }

    async fn stream_attempt(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
        route: &StepRoute,
    ) -> CoreResult<ModelStepOutput> {
        if route.supervisor_target.is_some() {
            return self
                .inner
                .stream_attempt(request, on_frame, cancel, route)
                .await;
        }
        let view = self.scoped_messages(request.messages);
        self.inner
            .stream_attempt(
                &ModelStepRequest {
                    messages: &view,
                    ..request.clone()
                },
                on_frame,
                cancel,
                route,
            )
            .await
    }
}

fn allowed_inline_extension(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// Validate and persist up to [`MAX_INLINE_ATTACHMENTS`] allowlisted inline image
/// attachments (`image/png`, `image/jpeg`, `image/webp`, `<= 4 MiB` decoded each)
/// into [`AttachmentStorePort`]. Fails closed atomically before persisting any blob
/// if any item in the batch is invalid.
pub fn persist_inline_attachments(
    store: &dyn AttachmentStorePort,
    session_id: &str,
    inputs: &[InlineAttachmentInput],
) -> CoreResult<Vec<String>> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    if inputs.len() > MAX_INLINE_ATTACHMENTS {
        return Err(CoreError::Harness(format!(
            "inline_attachments exceeds limit of {MAX_INLINE_ATTACHMENTS} items"
        )));
    }
    let max_encoded_len = MAX_INLINE_ATTACHMENT_BYTES.div_ceil(3) * 4;
    let mut validated: Vec<(String, String, Vec<u8>)> = Vec::with_capacity(inputs.len());
    for (idx, item) in inputs.iter().enumerate() {
        let media_type = item.media_type.trim().to_ascii_lowercase();
        let Some(ext) = allowed_inline_extension(&media_type) else {
            return Err(CoreError::Harness(format!(
                "disallowed inline attachment media_type '{}'",
                item.media_type
            )));
        };
        let encoded = item.data_base64.trim();
        if encoded.is_empty() {
            return Err(CoreError::Harness(
                "inline attachment data_base64 must not be empty".into(),
            ));
        }
        if encoded.len() > max_encoded_len {
            return Err(CoreError::Harness(format!(
                "inline attachment exceeds maximum size of {MAX_INLINE_ATTACHMENT_BYTES} bytes"
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| CoreError::Harness(format!("invalid inline attachment base64: {e}")))?;
        if bytes.is_empty() {
            return Err(CoreError::Harness(
                "inline attachment payload must not be empty".into(),
            ));
        }
        if bytes.len() > MAX_INLINE_ATTACHMENT_BYTES {
            return Err(CoreError::Harness(format!(
                "inline attachment exceeds maximum size of {MAX_INLINE_ATTACHMENT_BYTES} bytes"
            )));
        }
        let filename = item
            .filename
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.replace(['/', '\\', '\0'], "_"))
            .unwrap_or_else(|| format!("inline-{}.{ext}", idx + 1));
        validated.push((filename, media_type, bytes));
    }

    let mut ids = Vec::with_capacity(validated.len());
    for (filename, media_type, bytes) in validated {
        let meta = store.save_bytes(session_id, &filename, &media_type, &bytes)?;
        ids.push(meta.id);
    }
    Ok(ids)
}

#[cfg(test)]
#[path = "turn_overrides_tests.rs"]
mod tests;
