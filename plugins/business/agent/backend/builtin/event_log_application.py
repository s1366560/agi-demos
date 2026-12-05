"""Package-owned application seam for tenant event-log queries."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Protocol, runtime_checkable

from src.domain.model.tenant.event_log import EventLog
from src.infrastructure.plugins.v2.event_log_provider import (
    EVENT_LOG_PROVIDER_INJECT_V2,
    EventLogQueryFactoryProtocolV2,
    EventLogQueryProtocolV2,
)
from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

EVENT_LOG_APPLICATION_MODULE_V2 = "builtin://memstack/application/event-log-query-services"
EVENT_LOG_APPLICATION_SERVICE_V2 = "service:application.event-log-query-services"


@dataclass(frozen=True, kw_only=True)
class EventLogQueryApplicationServicesV2:
    """Tenant-scoped query operations resolved for one HTTP request."""

    query: EventLogQueryProtocolV2

    async def list_events(
        self,
        *,
        tenant_id: str,
        event_type: str | None,
        date_from: datetime | None,
        date_to: datetime | None,
        page: int,
        page_size: int,
    ) -> tuple[list[EventLog], int]:
        return await self.query.list_events(
            tenant_id=tenant_id,
            event_type=event_type,
            date_from=date_from,
            date_to=date_to,
            page=page,
            page_size=page_size,
        )

    async def get_event_types(self, *, tenant_id: str) -> list[str]:
        return await self.query.get_event_types(tenant_id)


@runtime_checkable
class EventLogApplicationResolverProtocolV2(Protocol):
    """Resolve request-owned event-log services through a declared service alias."""

    def resolve(self, operation: OperationContextV2) -> EventLogQueryApplicationServicesV2: ...


@dataclass(frozen=True, kw_only=True)
class EventLogApplicationResolverV2:
    """Combine the application Consumer with an operation-owned query Provider."""

    provider: EventLogQueryFactoryProtocolV2

    def resolve(self, operation: OperationContextV2) -> EventLogQueryApplicationServicesV2:
        return EventLogQueryApplicationServicesV2(query=self.provider.build(operation))


def _apply_event_log_application_v2(context: ContextV2, config: Mapping[str, Any]) -> None:
    if config.get("strategy") != "operation-scoped-provider":
        raise ValueError(
            "event-log application resolver requires strategy operation-scoped-provider"
        )
    provider = context.require(EVENT_LOG_PROVIDER_INJECT_V2)
    if not isinstance(provider, EventLogQueryFactoryProtocolV2):
        raise RuntimeV2Error(
            "invalid_event_log_query_provider",
            "event-log query provider inject does not implement the factory contract",
        )
    _ = context.provide(
        EVENT_LOG_APPLICATION_SERVICE_V2,
        EventLogApplicationResolverV2(provider=provider),
        label="event-log-query-application",
    )


def event_log_application_definition_v2() -> PluginDefinitionV2:
    """Return the event-log application Consumer."""
    return PluginDefinitionV2(
        module_ref=EVENT_LOG_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(EVENT_LOG_APPLICATION_MODULE_V2),
        apply=_apply_event_log_application_v2,
    )


__all__ = [
    "EVENT_LOG_APPLICATION_MODULE_V2",
    "EVENT_LOG_APPLICATION_SERVICE_V2",
    "EventLogApplicationResolverProtocolV2",
    "EventLogApplicationResolverV2",
    "EventLogQueryApplicationServicesV2",
    "event_log_application_definition_v2",
]
