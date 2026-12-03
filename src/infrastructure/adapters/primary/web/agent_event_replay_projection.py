"""Canonical replay envelope shared by public HTTP and signed Agent commands."""

from typing import Any

from src.domain.model.agent.execution.agent_execution_event import AgentExecutionEvent
from src.infrastructure.adapters.secondary.persistence.sql_agent_run_authority import (
    ConversationExecutionIndex,
    stamp_event_envelope,
)


def event_replay_envelope(
    event: AgentExecutionEvent, index: ConversationExecutionIndex
) -> dict[str, Any]:
    return stamp_event_envelope(
        {**event.to_sse_format(), "message_id": event.message_id}, index, event.message_id
    )
