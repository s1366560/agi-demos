//! Opt-in `From<&agistack_core::agent::session::...>` conversions for
//! discriminated `SessionEventDto` and `SessionEventPayloadDto`.

use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, EpochHeader, HeaderReason, InboxTarget, MessageSource,
    QueuedInput, SessionEventEnvelope, SessionEventPayload, SubagentCatalogEntry, ToolCallSpec,
    ToolErrorInfo,
};

use crate::core_conversions::format_turn_end_reason;
use crate::session::{TeamTaskDto, TokenUsageDto};
use crate::session_events::{
    CompactStreamFrameDto, ContentBlockDto, EpochHeaderDto, MessageSourceDto, QueuedInputDto,
    SessionEventDto, SessionEventPayloadDto, SubagentCatalogEntryDto, ToolCallSpecDto,
    ToolErrorInfoDto,
};

fn format_header_reason(r: HeaderReason) -> String {
    match r {
        HeaderReason::Initial => "initial",
        HeaderReason::Resume => "resume",
        HeaderReason::Change => "change",
        HeaderReason::Series => "series",
    }
    .to_string()
}

fn format_inbox_target(t: InboxTarget) -> String {
    match t {
        InboxTarget::NextTurn => "next_turn",
        InboxTarget::NextStep => "next_step",
    }
    .to_string()
}

impl From<&ContentBlock> for ContentBlockDto {
    fn from(b: &ContentBlock) -> Self {
        match b {
            ContentBlock::Text { text } => Self::Text { text: text.clone() },
            ContentBlock::ImageRef {
                media_id,
                mime_type,
                offloaded,
            } => Self::ImageRef {
                media_id: media_id.clone(),
                mime_type: mime_type.clone(),
                offloaded: *offloaded,
            },
            ContentBlock::SpillPreview {
                spill_id,
                preview,
                total_lines,
                total_bytes,
            } => Self::SpillPreview {
                spill_id: spill_id.clone(),
                preview: preview.clone(),
                total_lines: *total_lines,
                total_bytes: *total_bytes,
            },
            ContentBlock::Thinking {
                text,
                signature,
                redacted,
            } => Self::Thinking {
                text: text.clone(),
                signature: signature.clone(),
                redacted: *redacted,
            },
        }
    }
}

impl From<&MessageSource> for MessageSourceDto {
    fn from(s: &MessageSource) -> Self {
        match s {
            MessageSource::User => Self::User,
            MessageSource::Injected {
                producer,
                form,
                metadata,
            } => Self::Injected {
                producer: producer.clone(),
                form: form.clone(),
                metadata: metadata.clone(),
            },
            MessageSource::CompactionCheckpoint { compaction_id } => Self::CompactionCheckpoint {
                compaction_id: compaction_id.clone(),
            },
            MessageSource::AgentMessage { sender_session_id } => Self::AgentMessage {
                sender_session_id: sender_session_id.clone(),
            },
            MessageSource::SubagentSettled {
                sender_session_id,
                summary,
                stop_reason,
            } => Self::SubagentSettled {
                sender_session_id: sender_session_id.clone(),
                summary: summary.clone(),
                stop_reason: stop_reason.clone(),
            },
        }
    }
}

impl From<&CompactStreamFrame> for CompactStreamFrameDto {
    fn from(f: &CompactStreamFrame) -> Self {
        match f {
            CompactStreamFrame::TextDelta { text } => Self::TextDelta { text: text.clone() },
            CompactStreamFrame::ThinkingDelta { text } => {
                Self::ThinkingDelta { text: text.clone() }
            }
            CompactStreamFrame::ToolCallDelta {
                call_id,
                name,
                delta,
            } => Self::ToolCallDelta {
                call_id: call_id.clone(),
                name: name.clone(),
                delta: delta.clone(),
            },
        }
    }
}

impl From<&ToolCallSpec> for ToolCallSpecDto {
    fn from(t: &ToolCallSpec) -> Self {
        Self {
            call_id: t.call_id.clone(),
            name: t.name.clone(),
            raw_arguments: t.raw_arguments.clone(),
        }
    }
}

impl From<&ToolErrorInfo> for ToolErrorInfoDto {
    fn from(e: &ToolErrorInfo) -> Self {
        Self {
            effect: if e.outcome_unknown() {
                Some(crate::recovery::EffectStatus::Unknown)
            } else {
                e.effect
                    .as_ref()
                    .map(|_| crate::recovery::EffectStatus::None)
            },
            name: e.name.clone(),
            code: e.code.clone(),
            reason: e.reason.clone(),
        }
    }
}

impl From<&EpochHeader> for EpochHeaderDto {
    fn from(h: &EpochHeader) -> Self {
        Self {
            provider: h.provider.clone(),
            model: h.model.clone(),
            reasoning_effort: h.reasoning_effort.clone(),
            max_tokens: h.max_tokens,
            tool_names: h.tool_names.clone(),
        }
    }
}

impl From<&QueuedInput> for QueuedInputDto {
    fn from(q: &QueuedInput) -> Self {
        Self {
            message_id: q.message_id.clone(),
            content: q.content.iter().map(ContentBlockDto::from).collect(),
            source: MessageSourceDto::from(&q.source),
        }
    }
}

impl From<&SubagentCatalogEntry> for SubagentCatalogEntryDto {
    fn from(e: &SubagentCatalogEntry) -> Self {
        Self {
            child_session_id: e.child_session_id.clone(),
            parent_session_id: e.parent_session_id.clone(),
            name: e.name.clone(),
            mode: e.mode.clone(),
            label: e.label.clone(),
        }
    }
}

impl From<&SessionEventPayload> for SessionEventPayloadDto {
    fn from(p: &SessionEventPayload) -> Self {
        match p {
            SessionEventPayload::TurnStart { turn } => Self::TurnStart { turn: *turn },
            SessionEventPayload::TurnEnd { turn, reason } => Self::TurnEnd {
                turn: *turn,
                reason: format_turn_end_reason(*reason),
            },
            SessionEventPayload::StepStart { turn, step } => Self::StepStart {
                turn: *turn,
                step: *step,
            },
            SessionEventPayload::StepEnd { turn, step } => Self::StepEnd {
                turn: *turn,
                step: *step,
            },
            SessionEventPayload::RequestHeader {
                header,
                reason,
                starts_series,
            } => Self::RequestHeader {
                header: EpochHeaderDto::from(header),
                reason: format_header_reason(*reason),
                starts_series: *starts_series,
            },
            SessionEventPayload::RequestContext {
                provider,
                model,
                context_window,
            } => Self::RequestContext {
                provider: provider.clone(),
                model: model.clone(),
                context_window: *context_window,
            },
            SessionEventPayload::SystemMessage {
                turn,
                step,
                content,
                source_id,
                reset,
            } => Self::SystemMessage {
                turn: *turn,
                step: *step,
                content: content.iter().map(ContentBlockDto::from).collect(),
                source_id: source_id.clone(),
                reset: *reset,
            },
            SessionEventPayload::UserMessage {
                message_id,
                content,
                source,
            } => Self::UserMessage {
                message_id: message_id.clone(),
                content: content.iter().map(ContentBlockDto::from).collect(),
                source: MessageSourceDto::from(source),
            },
            SessionEventPayload::AssistantMessage {
                turn,
                step,
                content,
                tool_calls,
                stream,
                usage,
                interrupted,
            } => Self::AssistantMessage {
                turn: *turn,
                step: *step,
                content: content.iter().map(ContentBlockDto::from).collect(),
                tool_calls: tool_calls.iter().map(ToolCallSpecDto::from).collect(),
                stream: stream.iter().map(CompactStreamFrameDto::from).collect(),
                usage: usage.as_ref().map(TokenUsageDto::from),
                interrupted: *interrupted,
            },
            SessionEventPayload::AssistantAttempt {
                turn,
                step,
                stream,
                usage,
                network_error,
                failure_code,
                diagnostic_id,
            } => Self::AssistantAttempt {
                failure: failure_code.as_deref().map(|code| {
                    use crate::recovery::{EffectStatus, FailureDomain, FailureInfo};
                    let mut failure = FailureInfo::new(FailureDomain::Model, code);
                    if let Some(network) = network_error {
                        failure.diagnostic_id.clone_from(&network.diagnostic_id);
                        failure.effect = EffectStatus::None;
                    } else if let Some(id) = diagnostic_id {
                        failure.diagnostic_id.clone_from(id);
                    }
                    failure
                }),
                network_error: network_error.as_ref().map(|e| {
                    crate::session_events::LlmNetworkErrorDto {
                        provider: e.provider.clone(),
                        code: e.code.clone(),
                        diagnostic_id: e.diagnostic_id.clone(),
                    }
                }),
                turn: *turn,
                step: *step,
                stream: stream.iter().map(CompactStreamFrameDto::from).collect(),
                usage: usage.as_ref().map(TokenUsageDto::from),
            },
            SessionEventPayload::ToolCall {
                turn,
                step,
                call_id,
                name,
                raw_arguments,
            } => Self::ToolCall {
                turn: *turn,
                step: *step,
                call_id: call_id.clone(),
                name: name.clone(),
                raw_arguments: raw_arguments.clone(),
            },
            SessionEventPayload::ToolResult {
                turn,
                step,
                call_id,
                is_error,
                content,
                error,
                meta,
            } => Self::ToolResult {
                turn: *turn,
                step: *step,
                call_id: call_id.clone(),
                is_error: *is_error,
                content: content.iter().map(ContentBlockDto::from).collect(),
                error: error.as_ref().map(ToolErrorInfoDto::from),
                meta: meta.clone(),
            },
            SessionEventPayload::ToolPtcDispatch {
                parent_call_id,
                sub_call_id,
                name,
                is_error,
                content,
            } => Self::ToolPtcDispatch {
                parent_call_id: parent_call_id.clone(),
                sub_call_id: sub_call_id.clone(),
                name: name.clone(),
                is_error: *is_error,
                content: content.iter().map(ContentBlockDto::from).collect(),
            },
            SessionEventPayload::InboxSpliced {
                target,
                start,
                delete_count,
                inserted,
            } => Self::InboxSpliced {
                target: format_inbox_target(*target),
                start: *start,
                delete_count: *delete_count,
                inserted: inserted.iter().map(QueuedInputDto::from).collect(),
            },
            SessionEventPayload::CompactionStart {
                compaction_id,
                turn,
            } => Self::CompactionStart {
                compaction_id: compaction_id.clone(),
                turn: *turn,
            },
            SessionEventPayload::CompactionSummary {
                compaction_id,
                shadowed_range,
                shadowed_seqs,
                shadowed_tokens,
                provider,
                model,
            } => Self::CompactionSummary {
                compaction_id: compaction_id.clone(),
                shadowed_range: *shadowed_range,
                shadowed_seqs: shadowed_seqs.clone(),
                shadowed_tokens: *shadowed_tokens,
                provider: provider.clone(),
                model: model.clone(),
            },
            SessionEventPayload::CompactionEnd {
                compaction_id,
                turn,
                error,
            } => Self::CompactionEnd {
                compaction_id: compaction_id.clone(),
                turn: *turn,
                error: error.clone(),
            },
            SessionEventPayload::ImageOffload {
                target_seq,
                image_indexes,
            } => Self::ImageOffload {
                target_seq: *target_seq,
                image_indexes: image_indexes.clone(),
            },
            SessionEventPayload::SubagentCatalogAdded { entry } => Self::SubagentCatalogAdded {
                entry: SubagentCatalogEntryDto::from(entry),
            },
            SessionEventPayload::TeamTaskUpdated { snapshot } => Self::TeamTaskUpdated {
                snapshot: TeamTaskDto::from(snapshot),
            },
            SessionEventPayload::SessionEndSeed { inherited } => Self::SessionEndSeed {
                inherited: *inherited,
            },
            SessionEventPayload::WorkspaceRootChanged { workspace_root } => {
                Self::WorkspaceRootChanged {
                    workspace_root: workspace_root.clone(),
                }
            }
            SessionEventPayload::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } => Self::PluginCustom {
                plugin_id: plugin_id.clone(),
                event_type: event_type.clone(),
                payload: payload.clone(),
            },
            SessionEventPayload::Unknown { event_type, raw } => Self::Unknown {
                event_type: event_type.clone(),
                raw: raw.clone(),
            },
            SessionEventPayload::FutureWire(fw) => Self::Unknown {
                event_type: "future_wire".to_string(),
                raw: fw.wire().clone(),
            },
        }
    }
}

impl From<&SessionEventEnvelope> for SessionEventDto {
    fn from(ev: &SessionEventEnvelope) -> Self {
        let payload = SessionEventPayloadDto::from(&ev.payload);
        let event_type = payload.event_type_tag().to_string();
        let text = extract_event_text(ev);
        Self {
            ignorable: ev.ignorable,
            seq: ev.seq,
            timestamp_ms: ev.timestamp_ms,
            event_type,
            text,
            payload,
        }
    }
}

fn extract_event_text(ev: &SessionEventEnvelope) -> Option<String> {
    let blocks = match &ev.payload {
        SessionEventPayload::UserMessage { content, .. }
        | SessionEventPayload::AssistantMessage { content, .. }
        | SessionEventPayload::SystemMessage { content, .. }
        | SessionEventPayload::ToolResult { content, .. } => content,
        _ => return None,
    };
    let joined = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.clone()),
            ContentBlock::SpillPreview {
                spill_id, preview, ..
            } => Some(format!("[spill:{spill_id}] {preview}")),
            ContentBlock::ImageRef { media_id, .. } => Some(format!("[image:{media_id}]")),
            ContentBlock::Thinking { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!joined.is_empty()).then_some(joined)
}
