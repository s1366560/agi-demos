//! Opt-in `From<&agistack_core::...>` conversions for session projections,
//! stream frames, memory/graph models, and schedules (enabled exclusively by
//! the `core-conversions` Cargo feature, never enabled by `agistack-api`).

use agistack_core::agent::projections::{
    AssistantStreamFrame, SessionProjectionsSnapshot, ToolCardProjection, ToolCardStatus,
};
use agistack_core::agent::session::{
    CompactStreamFrame, TeamTaskSnapshot, TeamTaskStatus, TokenUsage, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::ToolCardView;
use agistack_core::model::{GraphEntity, Memory, Relationship};
use agistack_core::ports::ScheduledTriggerInfo;

use crate::domain_plugins::{GraphEdgeDto, GraphNodeDto, MemoryItemDto, ScheduleDto};
use crate::session::{
    SessionSnapshotDto, TeamTaskDto, TokenUsageDto, ToolCardDto, ToolCardViewDto,
};
use crate::wire::StreamFrameDto;

pub fn format_turn_end_reason(r: TurnEndReason) -> String {
    match r {
        TurnEndReason::Completed => "completed",
        TurnEndReason::Aborted => "aborted",
        TurnEndReason::Error => "error",
        TurnEndReason::MaxSteps => "max_steps",
        TurnEndReason::Refusal => "refusal",
        TurnEndReason::AwaitingHuman => "awaiting_human",
    }
    .to_string()
}

fn format_team_task_status(s: TeamTaskStatus) -> String {
    match s {
        TeamTaskStatus::Pending => "pending",
        TeamTaskStatus::InProgress => "in_progress",
        TeamTaskStatus::Completed => "completed",
        TeamTaskStatus::Deleted => "deleted",
    }
    .to_string()
}

impl From<&TokenUsage> for TokenUsageDto {
    fn from(u: &TokenUsage) -> Self {
        Self {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens,
            cached_tokens: u.cached_tokens,
            cache_write_tokens: u.cache_write_tokens,
        }
    }
}

impl From<&ToolCardView> for ToolCardViewDto {
    fn from(v: &ToolCardView) -> Self {
        match v {
            ToolCardView::Generic { title, summary } => Self::Generic {
                title: title.clone(),
                summary: summary.clone(),
            },
            ToolCardView::Diff {
                title,
                path,
                added_lines,
                removed_lines,
            } => Self::Diff {
                title: title.clone(),
                path: path.clone(),
                added_lines: *added_lines,
                removed_lines: *removed_lines,
            },
            ToolCardView::Terminal {
                title,
                command,
                exit_code,
            } => Self::Terminal {
                title: title.clone(),
                command: command.clone(),
                exit_code: *exit_code,
            },
            ToolCardView::Search {
                title,
                query,
                hit_count,
            } => Self::Search {
                title: title.clone(),
                query: query.clone(),
                hit_count: *hit_count,
            },
            ToolCardView::McpApp { title, app_id } => Self::McpApp {
                title: title.clone(),
                app_id: app_id.clone(),
            },
        }
    }
}

impl From<&ToolCardProjection> for ToolCardDto {
    fn from(c: &ToolCardProjection) -> Self {
        let status = match c.status {
            ToolCardStatus::Running => "running",
            ToolCardStatus::Succeeded => "succeeded",
            ToolCardStatus::Failed => "failed",
        };
        Self {
            call_id: c.call_id.clone(),
            name: c.name.clone(),
            turn: c.turn,
            step: c.step,
            status: status.to_string(),
            is_error: c.is_error,
            view: c.view.as_ref().map(ToolCardViewDto::from),
        }
    }
}

impl From<&TeamTaskSnapshot> for TeamTaskDto {
    fn from(t: &TeamTaskSnapshot) -> Self {
        Self {
            id: t.id.clone(),
            revision: t.revision,
            subject: t.subject.clone(),
            description: t.description.clone(),
            status: format_team_task_status(t.status),
            owner_id: t.owner_id.clone(),
            owner_name: t.owner_name.clone(),
            blocked_by: t.blocked_by.clone(),
            write_scopes: t.write_scopes.clone(),
        }
    }
}

impl From<&SessionProjectionsSnapshot> for SessionSnapshotDto {
    fn from(s: &SessionProjectionsSnapshot) -> Self {
        Self {
            session_id: s.session_id.clone(),
            plugin_projections: s.custom_views.clone(),
            event_count: s.event_count,
            active_surface_count: s.active_surface_count,
            current_turn: s.current_turn,
            total_usage: TokenUsageDto::from(&s.total_usage),
            tool_cards: s.tool_cards.iter().map(ToolCardDto::from).collect(),
            team_tasks: s.team_tasks.iter().map(TeamTaskDto::from).collect(),
            pending_inbox_next_turn: s.pending_inbox_next_turn,
            pending_inbox_next_step: s.pending_inbox_next_step,
            pending_hitl_calls: s.pending_hitl_calls.clone(),
            last_turn_end_reason: s.last_turn_end_reason.map(format_turn_end_reason),
        }
    }
}

impl From<&AssistantStreamFrame> for StreamFrameDto {
    fn from(f: &AssistantStreamFrame) -> Self {
        match f {
            AssistantStreamFrame::Start { turn, step } => Self::Start {
                turn: *turn,
                step: *step,
            },
            AssistantStreamFrame::Chunk { turn, step, delta } => match delta {
                CompactStreamFrame::TextDelta { text } => Self::TextDelta {
                    turn: *turn,
                    step: *step,
                    text: text.clone(),
                },
                CompactStreamFrame::ThinkingDelta { text } => Self::ThinkingDelta {
                    turn: *turn,
                    step: *step,
                    text: text.clone(),
                },
                CompactStreamFrame::ToolCallDelta {
                    call_id,
                    name,
                    delta,
                } => Self::ToolCallDelta {
                    turn: *turn,
                    step: *step,
                    call_id: call_id.clone(),
                    name: name.clone(),
                    delta: delta.clone(),
                },
            },
            AssistantStreamFrame::End {
                turn,
                step,
                interrupted,
            } => Self::End {
                turn: *turn,
                step: *step,
                interrupted: *interrupted,
            },
        }
    }
}

impl From<Memory> for MemoryItemDto {
    fn from(m: Memory) -> Self {
        Self {
            id: m.id,
            project_id: m.project_id,
            title: m.title,
            content: m.content,
            tags: m.tags,
            created_at_ms: m.created_at_ms,
        }
    }
}

impl From<GraphEntity> for GraphNodeDto {
    fn from(e: GraphEntity) -> Self {
        Self {
            uuid: e.uuid,
            name: e.name,
            entity_type: e.entity_type,
            summary: e.summary,
        }
    }
}

impl From<Relationship> for GraphEdgeDto {
    fn from(r: Relationship) -> Self {
        Self {
            uuid: r.uuid,
            source_uuid: r.source_uuid,
            target_uuid: r.target_uuid,
            relation_type: r.relation_type,
            fact: r.fact,
        }
    }
}

impl From<ScheduledTriggerInfo> for ScheduleDto {
    fn from(s: ScheduledTriggerInfo) -> Self {
        Self {
            id: s.id,
            title: s.title,
            kind: s.kind,
            next_fire_at_ms: s.next_fire_at_ms,
            active: s.active,
        }
    }
}

#[cfg(test)]
#[path = "core_conversions_tests.rs"]
mod tests;
