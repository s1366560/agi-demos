"""Generation-owned persistence seam for Agent event queries."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, Protocol, runtime_checkable

from sqlalchemy.ext.asyncio import AsyncSession

from src.domain.ports.repositories.agent_repository import AgentExecutionEventRepository
from src.infrastructure.adapters.secondary.persistence.sql_agent_execution_event_repository import (
    SqlAgentExecutionEventRepository,
)

from .runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

AGENT_EVENT_QUERY_REPOSITORY_PROVIDER_MODULE_V2 = (
    "builtin://memstack/persistence/agent-event-query-repository-provider"
)
AGENT_EVENT_QUERY_REPOSITORY_PROVIDER_SERVICE_V2 = (
    "service:persistence.agent-event-query-repository-provider"
)
_OPERATION_DB_SESSION_SERVICE_V2 = "service:operation.db-session"


@runtime_checkable
class AgentEventQueryRepositoryFactoryProtocolV2(Protocol):
    """Build an event repository from one operation-owned DB session."""

    def build(self, operation: OperationContextV2) -> AgentExecutionEventRepository: ...


@dataclass(frozen=True, kw_only=True)
class SqlAgentEventQueryRepositoryFactoryV2:
    """Hide the SQL event repository behind an explicit Provider seam."""

    strategy: str

    def build(self, operation: OperationContextV2) -> AgentExecutionEventRepository:
        db = operation.require(_OPERATION_DB_SESSION_SERVICE_V2)
        if not isinstance(db, AsyncSession):
            raise RuntimeV2Error(
                "invalid_operation_db_session",
                "Agent event queries require an AsyncSession operation service",
            )
        return SqlAgentExecutionEventRepository(db)


def _apply_agent_event_query_repository_provider_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    strategy = config.get("strategy")
    if strategy != "request-async-session":
        raise ValueError(
            "Agent event query repository provider requires strategy request-async-session"
        )
    _ = context.provide(
        AGENT_EVENT_QUERY_REPOSITORY_PROVIDER_SERVICE_V2,
        SqlAgentEventQueryRepositoryFactoryV2(strategy=strategy),
        label="agent-event-query-repository-provider",
    )


def agent_event_query_repository_provider_definition_v2() -> PluginDefinitionV2:
    """Return the host-owned event repository Provider definition."""
    return PluginDefinitionV2(
        module_ref=AGENT_EVENT_QUERY_REPOSITORY_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(
            AGENT_EVENT_QUERY_REPOSITORY_PROVIDER_MODULE_V2
        ),
        apply=_apply_agent_event_query_repository_provider_v2,
    )


__all__ = [
    "AGENT_EVENT_QUERY_REPOSITORY_PROVIDER_MODULE_V2",
    "AGENT_EVENT_QUERY_REPOSITORY_PROVIDER_SERVICE_V2",
    "AgentEventQueryRepositoryFactoryProtocolV2",
    "SqlAgentEventQueryRepositoryFactoryV2",
    "agent_event_query_repository_provider_definition_v2",
]
