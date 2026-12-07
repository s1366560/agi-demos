"""Own a fresh database session for each independently admitted agent turn."""

from __future__ import annotations

from collections.abc import AsyncIterator, Mapping
from contextlib import asynccontextmanager
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from contextlib import AbstractAsyncContextManager

    from src.domain.model.plugins.generated_v2 import ScopeV2
    from src.infrastructure.agent.actor.types import ProjectAgentActorConfig, ProjectChatRequest
    from src.infrastructure.plugins.v2.runtime import OperationContextV2
    from src.infrastructure.plugins.v2.runtime_host import DataPlaneGenerationAdmissionV2


@asynccontextmanager
async def admit_agent_turn_v2(
    admission: DataPlaneGenerationAdmissionV2,
    *,
    descriptor_payload: Mapping[str, object] | None,
    distribution_payload: Mapping[str, object] | None,
    operation_id: str,
    scope: ScopeV2,
    services: Mapping[str, object] | None = None,
) -> AsyncIterator[OperationContextV2]:
    """Never carry the HTTP/WebSocket session into another task or worker process.

    The operation disposes its consumers before the session closes. Errors and cancellation
    roll back remaining work; individual application services own their explicit commits.
    """
    from src.infrastructure.adapters.secondary.persistence.database import async_session_factory
    from src.infrastructure.plugins.v2.boundary import OPERATION_DB_SESSION_SERVICE_V2

    async with (
        async_session_factory() as db,
        admission.admit(
            descriptor_payload=descriptor_payload,
            distribution_payload=distribution_payload,
            operation_id=operation_id,
            scope=scope,
            services={**(services or {}), OPERATION_DB_SESSION_SERVICE_V2: db},
        ) as operation,
    ):
        yield operation


def admit_ray_plugin_turn(
    admission: DataPlaneGenerationAdmissionV2,
    config: ProjectAgentActorConfig | None,
    request: ProjectChatRequest,
) -> AbstractAsyncContextManager[OperationContextV2]:
    """Build the exact generation admission context for one actor turn."""
    from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
    from src.infrastructure.plugins.v2.boundary import (
        OPERATION_IDENTITY_SERVICE_V2,
        OPERATION_METADATA_SERVICE_V2,
    )
    from src.infrastructure.plugins.v2.runtime import RuntimeV2Error

    if config is None:
        raise RuntimeV2Error(
            "operation_scope_unavailable",
            "actor configuration is required to scope a plugin turn",
        )
    scope = ScopeV2(
        kind=ScopeKindV2.SESSION,
        tenant_id=config.tenant_id,
        project_id=config.project_id,
        session_id=request.conversation_id,
    )
    services = {
        OPERATION_IDENTITY_SERVICE_V2: {
            "tenant_id": config.tenant_id,
            "project_id": config.project_id,
            "user_id": request.user_id,
        },
        OPERATION_METADATA_SERVICE_V2: {
            "kind": "ray-agent-turn",
            "conversation_id": request.conversation_id,
            "message_id": request.message_id,
        },
    }
    return admit_agent_turn_v2(
        admission,
        descriptor_payload=request.plugin_generation,
        distribution_payload=request.plugin_distribution,
        operation_id=f"ray-turn:{request.message_id}",
        scope=scope,
        services=services,
    )
