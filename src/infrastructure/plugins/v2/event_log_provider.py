"""Generation-owned persistence seam for tenant event-log queries."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Protocol, runtime_checkable

from sqlalchemy.ext.asyncio import AsyncSession

from src.application.services.event_log_service import EventLogService
from src.domain.model.tenant.event_log import EventLog
from src.infrastructure.adapters.secondary.persistence.sql_event_log_repository import (
    SqlEventLogRepository,
)

from .runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

EVENT_LOG_PROVIDER_MODULE_V2 = "builtin://memstack/persistence/event-log-query-provider"
EVENT_LOG_PROVIDER_SERVICE_V2 = "service:persistence.event-log-query-provider"
EVENT_LOG_PROVIDER_INJECT_V2 = "provider"
_OPERATION_DB_SESSION_SERVICE_V2 = "service:operation.db-session"


@runtime_checkable
class EventLogQueryProtocolV2(Protocol):
    """Read-only event-log operations exposed to the application Consumer."""

    async def list_events(
        self,
        *,
        tenant_id: str,
        event_type: str | None,
        date_from: datetime | None,
        date_to: datetime | None,
        page: int,
        page_size: int,
    ) -> tuple[list[EventLog], int]: ...

    async def get_event_types(self, tenant_id: str) -> list[str]: ...


@runtime_checkable
class EventLogQueryFactoryProtocolV2(Protocol):
    """Provider contract hiding concrete event-log persistence construction."""

    def build(self, operation: OperationContextV2) -> EventLogQueryProtocolV2: ...


@dataclass(frozen=True, kw_only=True)
class SqlEventLogQueryFactoryV2:
    """Build the existing query service from one operation-owned SQL session."""

    strategy: str

    def build(self, operation: OperationContextV2) -> EventLogQueryProtocolV2:
        db = operation.require(_OPERATION_DB_SESSION_SERVICE_V2)
        if not isinstance(db, AsyncSession):
            raise RuntimeV2Error(
                "invalid_operation_db_session",
                "event-log queries require an AsyncSession operation service",
            )
        return EventLogService(SqlEventLogRepository(db))


def _apply_event_log_provider_v2(context: ContextV2, config: Mapping[str, Any]) -> None:
    strategy = config.get("strategy")
    if strategy != "request-async-session":
        raise ValueError("event-log query provider requires strategy request-async-session")
    _ = context.provide(
        EVENT_LOG_PROVIDER_SERVICE_V2,
        SqlEventLogQueryFactoryV2(strategy=strategy),
        label="event-log-query-provider",
    )


def event_log_provider_definition_v2() -> PluginDefinitionV2:
    """Return the event-log persistence Provider."""
    return PluginDefinitionV2(
        module_ref=EVENT_LOG_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(EVENT_LOG_PROVIDER_MODULE_V2),
        apply=_apply_event_log_provider_v2,
    )


__all__ = [
    "EVENT_LOG_PROVIDER_INJECT_V2",
    "EVENT_LOG_PROVIDER_MODULE_V2",
    "EVENT_LOG_PROVIDER_SERVICE_V2",
    "EventLogQueryFactoryProtocolV2",
    "EventLogQueryProtocolV2",
    "SqlEventLogQueryFactoryV2",
    "event_log_provider_definition_v2",
]
