# pyright: reportImportCycles=false
"""WebSocket authority for the generation-owned voice session application."""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from dataclasses import dataclass
from uuid import uuid4

from sqlalchemy.ext.asyncio import AsyncSession

from plugins.business.agent.backend.builtin.voice_session_application import (
    VOICE_SESSION_APPLICATION_SERVICE_V2,
    VoiceSessionApplicationResolverProtocolV2,
    VoiceSessionApplicationV2,
)
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.infrastructure.plugins.v2.boundary import (
    OPERATION_DB_SESSION_SERVICE_V2,
    OPERATION_IDENTITY_SERVICE_V2,
    OPERATION_METADATA_SERVICE_V2,
    current_generation_v2,
)
from src.infrastructure.plugins.v2.runtime import OperationContextV2, RuntimeV2Error


@dataclass(frozen=True, kw_only=True)
class VoiceSessionApplicationAuthorityV2:
    """Connection-owned voice session application and its disposable operation."""

    operation: OperationContextV2
    application: VoiceSessionApplicationV2


@asynccontextmanager
async def voice_session_application_authority_v2(
    *,
    db: AsyncSession,
    user_id: str,
    tenant_id: str,
    project_id: str,
    conversation_id: str,
) -> AsyncIterator[VoiceSessionApplicationAuthorityV2]:
    """Resolve voice session admission from the generation pinned to this socket."""
    operation = OperationContextV2(
        generation=current_generation_v2(),
        operation_id=f"websocket-voice-session:{conversation_id}:{uuid4()}",
        scope=ScopeV2(kind=ScopeKindV2.ROOT),
    )
    async with operation:
        _ = operation.provide(OPERATION_DB_SESSION_SERVICE_V2, db)
        _ = operation.provide(
            OPERATION_IDENTITY_SERVICE_V2,
            {
                "tenant_id": tenant_id,
                "user_id": user_id,
                "project_id": project_id,
            },
        )
        _ = operation.provide(
            OPERATION_METADATA_SERVICE_V2,
            {
                "kind": "websocket-voice-session",
                "conversation_id": conversation_id,
            },
        )
        resolver = operation.require(VOICE_SESSION_APPLICATION_SERVICE_V2)
        if not isinstance(resolver, VoiceSessionApplicationResolverProtocolV2):
            raise RuntimeV2Error(
                "invalid_voice_session_application_resolver",
                "Voice session application service has an invalid implementation",
            )
        yield VoiceSessionApplicationAuthorityV2(
            operation=operation,
            application=resolver.resolve(operation),
        )


__all__ = [
    "VoiceSessionApplicationAuthorityV2",
    "voice_session_application_authority_v2",
]
