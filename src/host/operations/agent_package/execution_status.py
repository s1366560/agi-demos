"""Bound read of Agent event recovery state for the trusted application guest."""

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
from src.infrastructure.adapters.secondary.persistence.models import User
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)


class _ExecutionStatusInput(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    conversation_id: str = Field(min_length=1)
    include_recovery: bool = False
    from_time_us: int = Field(default=0, ge=0, le=2**53 - 1)


async def read_execution_status(
    context: PackageOperationContext | TenantPackageContext,
    payload: dict[str, Any],
) -> dict[str, Any]:
    if not isinstance(context.scope, ScopeBindingV2):
        raise OptionalBusinessError("forbidden", "project installation required")
    try:
        query = _ExecutionStatusInput.model_validate(payload)
    except ValidationError as error:
        raise OptionalBusinessError("invalid_input", "invalid execution status query") from error

    db = context.db
    fresh_user = await db.get(User, context.user.id, populate_existing=True)
    if fresh_user is None or not fresh_user.is_active:
        raise OptionalBusinessError("forbidden", "execution status is not available")
    try:
        await get_accessible_conversation(
            query.conversation_id, fresh_user, db, context.request, expected_scope=context.scope
        )
        async with open_agent_event_query_authority_v2(
            context.request, fresh_user, db
        ) as authority:
            state = await authority.service.get_execution_status(
                conversation_id=query.conversation_id,
                include_recovery=query.include_recovery,
                from_time_us=query.from_time_us,
            )
    except HTTPException as error:
        if error.status_code in {403, 404}:
            raise OptionalBusinessError("forbidden", "execution status is not available") from error
        raise OptionalBusinessError(
            "runtime_unavailable", "execution status service unavailable"
        ) from error
    except RuntimeV2Error as error:
        raise OptionalBusinessError(
            "runtime_unavailable", "execution status service unavailable"
        ) from error
    return {"conversation_id": query.conversation_id, **asdict(state)}
