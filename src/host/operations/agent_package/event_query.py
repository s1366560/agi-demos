"""Pinned, project-bound Agent event query port for the application guest."""

import json
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from dataclasses import asdict
from typing import Any

from fastapi import HTTPException
from pydantic import BaseModel, ConfigDict, Field, ValidationError

from src.host.operations.application_commands import PackageOperationContext
from src.host.operations.tenant_commands import TenantPackageContext
from src.infrastructure.adapters.primary.web.agent_conversation_access import (
    get_accessible_conversation,
)
from src.infrastructure.adapters.primary.web.agent_event_query_http_application_authority_v2 import (
    open_agent_event_query_authority_v2,
)
from src.infrastructure.adapters.primary.web.agent_event_replay_projection import (
    event_replay_envelope,
)
from src.infrastructure.adapters.secondary.persistence.models import User
from src.infrastructure.adapters.secondary.persistence.sql_agent_run_authority import (
    load_conversation_execution_index,
)
from src.infrastructure.plugins.v2.agent_event_query_contract import AgentEventQueryProtocolV2
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

# Cap the page well below both stdio framing limits, including escaped Unicode
# and the per-message envelope. A complete event is never silently discarded.
REPLAY_EVENT_BYTES_MAX = 4 * 1024 * 1024
_REPLAY_BATCH = 256


class _QueryInput(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    conversation_id: str = Field(min_length=1)
    from_time_us: int = Field(default=0, ge=0, le=2**53 - 1)


class _ExecutionStatusInput(_QueryInput):
    include_recovery: bool = False


class _ReplayInput(_QueryInput):
    from_counter: int = Field(default=0, ge=0, le=2**31 - 1)
    limit: int = Field(default=1000, ge=1, le=10000)


@asynccontextmanager
async def _authorized_query(
    context: PackageOperationContext | TenantPackageContext, conversation_id: str
) -> AsyncIterator[AgentEventQueryProtocolV2]:
    if not isinstance(context.scope, ScopeBindingV2):
        raise OptionalBusinessError("forbidden", "project installation required")
    db = context.db
    fresh_user = await db.get(User, context.user.id, populate_existing=True)
    if fresh_user is None or not fresh_user.is_active:
        raise OptionalBusinessError("forbidden", "event query is not available")
    try:
        await get_accessible_conversation(
            conversation_id, fresh_user, db, context.request, expected_scope=context.scope
        )
        async with open_agent_event_query_authority_v2(
            context.request, fresh_user, db
        ) as authority:
            yield authority.service
    except HTTPException as error:
        if error.status_code in {403, 404}:
            raise OptionalBusinessError("forbidden", "event query is not available") from error
        raise OptionalBusinessError(
            "runtime_unavailable", "event query service unavailable"
        ) from error
    except RuntimeV2Error as error:
        raise OptionalBusinessError(
            "runtime_unavailable", "event query service unavailable"
        ) from error


def _validate[T: _QueryInput](schema: type[T], payload: dict[str, Any]) -> T:
    try:
        return schema.model_validate(payload)
    except ValidationError as error:
        raise OptionalBusinessError("invalid_input", "invalid event query") from error


async def read_execution_status(
    context: PackageOperationContext | TenantPackageContext,
    payload: dict[str, Any],
) -> dict[str, Any]:
    query = _validate(_ExecutionStatusInput, payload)
    async with _authorized_query(context, query.conversation_id) as service:
        state = await service.get_execution_status(
            conversation_id=query.conversation_id,
            include_recovery=query.include_recovery,
            from_time_us=query.from_time_us,
        )
    return {"conversation_id": query.conversation_id, **asdict(state)}


async def read_event_replay(
    context: PackageOperationContext | TenantPackageContext,
    payload: dict[str, Any],
) -> dict[str, Any]:
    query = _validate(_ReplayInput, payload)
    cursor = (query.from_time_us, query.from_counter)
    remaining_bytes = REPLAY_EVENT_BYTES_MAX
    events: list[dict[str, Any]] = []
    async with _authorized_query(context, query.conversation_id) as service:
        index = await load_conversation_execution_index(
            context.db,
            conversation_id=query.conversation_id,
            tenant_id=context.scope.tenant_id,
            project_id=getattr(context.scope, "project_id", None),
        )
        while len(events) < query.limit:
            count = min(query.limit - len(events), _REPLAY_BATCH)
            batch = await service.get_events(
                conversation_id=query.conversation_id,
                from_time_us=cursor[0],
                from_counter=cursor[1],
                limit=count,
            )
            for event in batch:
                envelope = event_replay_envelope(event, index)
                # Count exactly the ASCII-escaped JSON for the element and its separator.
                remaining_bytes -= len(json.dumps(envelope, separators=(",", ":"))) + 1
                if remaining_bytes < 0:
                    if not events:
                        raise OptionalBusinessError(
                            "output_too_large",
                            "one replay event exceeds the signed page byte limit",
                        )
                    return {"events": events, "has_more": True}
                events.append(envelope)
                cursor = (event.event_time_us, event.event_counter)
            if len(batch) < count:
                break
    return {"events": events, "has_more": len(events) == query.limit}
