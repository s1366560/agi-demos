"""FastAPI authority dependency for generation-owned reflection services."""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from dataclasses import dataclass
from uuid import uuid4

from fastapi import Depends, Request
from sqlalchemy.ext.asyncio import AsyncSession

from plugins.business.agent.backend.builtin.reflection_application import (
    REFLECTION_APPLICATION_SERVICE_V2,
    ReflectionApplicationResolverProtocolV2,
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
from src.infrastructure.plugins.v2.reflection_provider import (
    ReflectionApplicationServicesV2,
)
from src.infrastructure.plugins.v2.runtime import OperationContextV2, RuntimeV2Error


@dataclass(frozen=True, kw_only=True)
class ReflectionApplicationAuthorityV2:
    """Request-owned reflection services and their disposable operation boundary."""

    operation: OperationContextV2
    db: AsyncSession
    services: ReflectionApplicationServicesV2


async def reflection_application_authority_dependency_v2(
    request: Request,
    current_user: User = Depends(get_current_user),
    db: AsyncSession = Depends(get_db),
) -> AsyncIterator[ReflectionApplicationAuthorityV2]:
    """Yield reflection services from the generation pinned to this HTTP request."""
    async with reflection_authority(request, current_user, db, _request_scope_v2(request)) as bound:
        yield bound


@asynccontextmanager
async def reflection_authority(
    request: Request, current_user: User, db: AsyncSession, scope: ScopeV2
) -> AsyncIterator[ReflectionApplicationAuthorityV2]:
    operation = OperationContextV2(
        generation=current_generation_v2(),
        operation_id=f"http-reflection-application:{uuid4()}",
        scope=scope,
    )
    async with operation:
        _ = operation.provide(OPERATION_DB_SESSION_SERVICE_V2, db)
        _ = operation.provide(
            OPERATION_IDENTITY_SERVICE_V2,
            {"tenant_id": scope.tenant_id, "user_id": current_user.id},
        )
        _ = operation.provide(
            OPERATION_METADATA_SERVICE_V2,
            {"kind": "http-authority", "method": request.method, "path": request.url.path},
        )
        resolver = operation.require(REFLECTION_APPLICATION_SERVICE_V2)
        if not isinstance(resolver, ReflectionApplicationResolverProtocolV2):
            raise RuntimeV2Error(
                "invalid_reflection_application_resolver",
                "reflection application service has an invalid implementation",
            )
        yield ReflectionApplicationAuthorityV2(
            operation=operation,
            db=db,
            services=resolver.resolve(operation),
        )


def _request_scope_v2(request: Request) -> ScopeV2:
    tenant_id = _scope_id_v2(
        request.path_params.get("tenant_id") or request.query_params.get("tenant_id")
    )
    project_id = _scope_id_v2(
        request.path_params.get("project_id") or request.query_params.get("project_id")
    )
    if tenant_id is not None and project_id is not None:
        return ScopeV2(
            kind=ScopeKindV2.PROJECT,
            tenant_id=tenant_id,
            project_id=project_id,
        )
    if tenant_id is not None:
        return ScopeV2(kind=ScopeKindV2.TENANT, tenant_id=tenant_id)
    return ScopeV2(kind=ScopeKindV2.ROOT)


def _scope_id_v2(value: object) -> str | None:
    if value is None:
        return None
    normalized = str(value).strip()
    return normalized or None


__all__ = [
    "ReflectionApplicationAuthorityV2",
    "reflection_application_authority_dependency_v2",
]
