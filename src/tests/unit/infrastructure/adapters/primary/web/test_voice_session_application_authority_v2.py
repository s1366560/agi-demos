"""Connection-lifetime coverage for the voice session application V2 authority."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest
from sqlalchemy.ext.asyncio import AsyncSession

from plugins.business.agent.backend.builtin.voice_session_application import (
    VoiceSessionApplicationV2,
)
from src.domain.model.plugins.generated_v2 import ScopeKindV2
from src.infrastructure.adapters.primary.web.voice_session_application_authority_v2 import (
    VoiceSessionApplicationAuthorityV2,
    voice_session_application_authority_v2,
)
from src.infrastructure.plugins.v2.boundary import (
    OPERATION_DB_SESSION_SERVICE_V2,
    OPERATION_IDENTITY_SERVICE_V2,
    OPERATION_METADATA_SERVICE_V2,
    pin_generation_v2,
)
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.runtime import FiberPhaseV2, RuntimeV2Error
from src.infrastructure.plugins.v2.runtime_host import PlatformPluginRuntimeHostV2
from src.infrastructure.plugins.v2.voice_provider import VoiceSessionProviderV2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[7]


async def test_authority_uses_pinned_generation_identity_and_operation_session() -> None:
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    publication = await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=202,
        version=202,
        nonce="voice-session-authority",
    )
    assert publication.accepted is True
    db = AsyncSession()
    authority: VoiceSessionApplicationAuthorityV2 | None = None
    try:
        async with (
            pin_generation_v2(host),
            voice_session_application_authority_v2(
                db=db,
                user_id="user-a",
                tenant_id="tenant-a",
                project_id="project-a",
                conversation_id="conversation-a",
            ) as resolved,
        ):
            authority = resolved
            assert resolved.operation.phase is FiberPhaseV2.ACTIVE
            assert resolved.operation.descriptor.generation == 202
            assert resolved.operation.context.scope.kind is ScopeKindV2.ROOT
            assert resolved.operation.require(OPERATION_DB_SESSION_SERVICE_V2) is db
            assert resolved.operation.require(OPERATION_IDENTITY_SERVICE_V2) == {
                "tenant_id": "tenant-a",
                "user_id": "user-a",
                "project_id": "project-a",
            }
            assert resolved.operation.require(OPERATION_METADATA_SERVICE_V2) == {
                "kind": "websocket-voice-session",
                "conversation_id": "conversation-a",
            }
            assert isinstance(resolved.application, VoiceSessionApplicationV2)
            assert isinstance(resolved.application.provider, VoiceSessionProviderV2)

        assert authority is not None
        assert authority.operation.phase is FiberPhaseV2.DISPOSED
    finally:
        await db.close()
        await host.close()


async def test_authority_fails_closed_without_a_pinned_generation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def missing_generation() -> Any:
        raise RuntimeV2Error("generation_not_pinned", "test")

    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.voice_session_application_authority_v2"
        ".current_generation_v2",
        missing_generation,
    )
    db = AsyncSession()
    try:
        with pytest.raises(RuntimeV2Error) as error:
            async with voice_session_application_authority_v2(
                db=db,
                user_id="user-a",
                tenant_id="tenant-a",
                project_id="project-a",
                conversation_id="conversation-a",
            ):
                pytest.fail("authority must not yield without a pinned generation")
    finally:
        await db.close()

    assert error.value.code == "generation_not_pinned"
