# pyright: reportImportCycles=false
"""FastAPI authority dependency for generation-owned background task services."""

from __future__ import annotations

from collections.abc import AsyncIterator
from dataclasses import dataclass
from uuid import uuid4

from fastapi import Depends, Request
from sqlalchemy.ext.asyncio import AsyncSession

from plugins.business.agent.backend.builtin.background_task_application import (
    BACKGROUND_TASK_APPLICATION_SERVICE_V2,
    BackgroundTaskApplicationResolverProtocolV2,
    BackgroundTaskApplicationServicesV2,
)
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.infrastructure.adapters.primary.web.dependencies import get_current_user
from src.infrastructure.adapters.secondary.persistence.database import get_db
from src.infrastructure.adapters.secondary.persistence.models import User
from src.infrastructure.plugins.v2.boundary import (
    OPERATION_DB_SESSION_SERVICE_V2,
    OPERATION_IDENTITY_SERVICE_V2,
    OPERATION_METADATA_SERVICE_V2,
    current_generation_v2,
)
from src.infrastructure.plugins.v2.runtime import OperationContextV2, RuntimeV2Error


@dataclass(frozen=True, kw_only=True)
class BackgroundTaskApplicationAuthorityV2:
    """Request-owned task services and their disposable operation boundary."""

    operation: OperationContextV2
    db: AsyncSession
    services: BackgroundTaskApplicationServicesV2


async def background_task_application_authority_dependency_v2(
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> AsyncIterator[BackgroundTaskApplicationAuthorityV2]:
    """Yield task services from the generation pinned to this HTTP request."""
    operation = OperationContextV2(
        generation=current_generation_v2(),
        operation_id=f"http-background-task-application:{uuid4()}",
        scope=ScopeV2(kind=ScopeKindV2.ROOT),
    )
    async with operation:
        _ = operation.provide(OPERATION_DB_SESSION_SERVICE_V2, db)
        _ = operation.provide(
            OPERATION_IDENTITY_SERVICE_V2,
            {"tenant_id": None, "user_id": str(current_user.id)},
        )
        _ = operation.provide(
            OPERATION_METADATA_SERVICE_V2,
            {"kind": "http-authority", "method": request.method, "path": request.url.path},
        )
        resolver = operation.require(BACKGROUND_TASK_APPLICATION_SERVICE_V2)
        if not isinstance(resolver, BackgroundTaskApplicationResolverProtocolV2):
            raise RuntimeV2Error(
                "invalid_background_task_application_resolver",
                "background task application service has an invalid implementation",
            )
        yield BackgroundTaskApplicationAuthorityV2(
            operation=operation,
            db=db,
            services=resolver.resolve(operation),
        )


__all__ = [
    "BackgroundTaskApplicationAuthorityV2",
    "background_task_application_authority_dependency_v2",
]
