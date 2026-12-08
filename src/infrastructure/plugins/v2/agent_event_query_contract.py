"""Agent event-query contract consumed by HTTP and workspace runtime adapters."""

from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING, Protocol, runtime_checkable

if TYPE_CHECKING:
    from src.domain.model.agent.execution.agent_execution_event import AgentExecutionEvent
    from src.infrastructure.plugins.v2.runtime import OperationContextV2

AGENT_EVENT_QUERY_SERVICE_V2 = "service:application.agent-event-query"


@dataclass(frozen=True, kw_only=True)
class AgentEventRecoveryStateV2:
    """Transport-neutral recovery state for one execution status query."""

    can_recover: bool
    stream_exists: bool = False
    recovery_source: str = "none"
    missed_events_count: int = 0


@dataclass(frozen=True, kw_only=True)
class AgentEventExecutionStatusV2:
    """Transport-neutral persisted and live execution status."""

    is_running: bool
    last_event_time_us: int
    last_event_counter: int
    current_message_id: str | None
    recovery: AgentEventRecoveryStateV2 | None = None


class AgentEventQueryProtocolV2(Protocol):
    """The two read operations, without repository or Redis access."""

    async def get_events(
        self,
        *,
        conversation_id: str,
        from_time_us: int,
        from_counter: int,
        limit: int,
    ) -> list[AgentExecutionEvent]: ...

    async def get_execution_status(
        self,
        *,
        conversation_id: str,
        include_recovery: bool,
        from_time_us: int,
    ) -> AgentEventExecutionStatusV2: ...


@runtime_checkable
class AgentEventQueryResolverProtocolV2(Protocol):
    """Resolve the provider selected by the pinned operation."""

    def resolve(self, operation: OperationContextV2) -> AgentEventQueryProtocolV2: ...
