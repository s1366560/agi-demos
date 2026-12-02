# pyright: reportImportCycles=false
"""FastAPI authority for generation-owned task-session application services."""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from dataclasses import dataclass
from uuid import uuid4

from fastapi import Request
from sqlalchemy.ext.asyncio import AsyncSession

from plugins.business.agent.backend.builtin.task_session_application import (
    TASK_SESSION_APPLICATION_SERVICE_V2,
    TaskSessionApplicationResolverProtocolV2,
    TaskSessionApplicationServicesV2,
    TaskSessionCoreClientFactoryProtocolV2,
    TaskSessionCoreClientProtocolV2,
    TaskSessionWorkspaceUnavailableV2,
)
from src.domain.model.auth.user import User
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.infrastructure.adapters.primary.web.workspace_core_runtime_resolver import (
    workspace_core_client_v2_from_request,
)
from src.infrastructure.plugins.v2.boundary import (
    OPERATION_DB_SESSION_SERVICE_V2,
    OPERATION_IDENTITY_SERVICE_V2,
    OPERATION_METADATA_SERVICE_V2,
    current_generation_v2,
)
from src.infrastructure.plugins.v2.runtime import OperationContextV2, RuntimeV2Error


@dataclass(frozen=True, kw_only=True)
class TaskSessionApplicationAuthorityV2:
    """Request-owned task-session services and their disposable operation boundary."""

    operation: OperationContextV2
    services: TaskSessionApplicationServicesV2
    core_client_factory: TaskSessionCoreClientFactoryProtocolV2


def _route_template(request: Request) -> str:
    route = request.scope.get("route")
    route_path = getattr(route, "path", None)
    return route_path if isinstance(route_path, str) else "-"


def _core_client_factory(request: Request) -> TaskSessionCoreClientFactoryProtocolV2:
    def resolve() -> TaskSessionCoreClientProtocolV2:
        try:
            client = workspace_core_client_v2_from_request(request)
        except (RuntimeError, TypeError) as exc:
            raise TaskSessionWorkspaceUnavailableV2() from exc
        if not isinstance(client, TaskSessionCoreClientProtocolV2):
            raise TaskSessionWorkspaceUnavailableV2()
        return client

    return resolve


@asynccontextmanager
async def task_session_application_authority_v2(
    *,
    request: Request,
    current_user: User,
    db: AsyncSession,
) -> AsyncIterator[TaskSessionApplicationAuthorityV2]:
    """Yield task-session services from the generation pinned to this HTTP request."""
    operation = OperationContextV2(
        generation=current_generation_v2(),
        operation_id=f"http-task-session-application:{uuid4()}",
        scope=ScopeV2(kind=ScopeKindV2.ROOT),
    )
    async with operation:
        _ = operation.provide(OPERATION_DB_SESSION_SERVICE_V2, db)
        _ = operation.provide(
            OPERATION_IDENTITY_SERVICE_V2,
            {
                "tenant_id": None,
                "user_id": str(current_user.id),
                "is_superuser": bool(getattr(current_user, "is_superuser", False)),
            },
        )
        _ = operation.provide(
            OPERATION_METADATA_SERVICE_V2,
            {
                "kind": "http-authority",
                "method": request.method,
                "path": _route_template(request),
            },
        )
        resolver = operation.require(TASK_SESSION_APPLICATION_SERVICE_V2)
        if not isinstance(resolver, TaskSessionApplicationResolverProtocolV2):
            raise RuntimeV2Error(
                "invalid_task_session_application_resolver",
                "task-session application service has an invalid implementation",
            )
        yield TaskSessionApplicationAuthorityV2(
            operation=operation,
            services=resolver.resolve(operation),
            core_client_factory=_core_client_factory(request),
        )


__all__ = [
    "TaskSessionApplicationAuthorityV2",
    "task_session_application_authority_v2",
]
