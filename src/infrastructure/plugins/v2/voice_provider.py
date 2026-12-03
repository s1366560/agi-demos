"""Generation-owned provider seam for voice session admission.

The host keeps the database grant check and the Volcengine speech settings here.
The package application maps config messages and authorization policy onto a typed
admission; the router keeps the WebSocket transport and the audio pipeline.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from contextlib import AbstractAsyncContextManager
from dataclasses import dataclass, field
from typing import Any, Protocol, runtime_checkable

from sqlalchemy.ext.asyncio import AsyncSession

from src.configuration.config import get_settings
from src.host.operations.package_voice_lease import (
    PackageVoiceLease,
    VoiceGrantDenied,
    approved_voice_frame,
)
from src.infrastructure.adapters.secondary.persistence.database import async_session_factory

from .runtime import (
    ContextV2,
    PluginDefinitionV2,
    generated_contract_digest_v2,
)

VOICE_SESSION_PROVIDER_MODULE_V2 = "builtin://memstack/voice/session-provider"
VOICE_SESSION_PROVIDER_SERVICE_V2 = "service:voice.session-provider"
VOICE_SESSION_PROVIDER_INJECT_V2 = "provider"


class VoiceSessionProviderErrorV2(RuntimeError):
    """Base failure for the host-owned voice session provider seam."""


class VoicePackageGrantDeniedV2(VoiceSessionProviderErrorV2):
    """The signed package microphone grant is absent, expired, or withdrawn."""


class VoiceSpeechCredentialsUnavailableV2(VoiceSessionProviderErrorV2):
    """No exact tenant speech profile can be resolved from runtime settings."""


@dataclass(frozen=True, kw_only=True)
class VoiceSpeechCredentialsV2:
    """Tenant speech credentials projected away from process settings."""

    app_id: str = field(repr=False)
    access_token: str = field(repr=False)
    proxy: str | None


@dataclass(frozen=True, kw_only=True)
class VoicePackageGrantV2:
    """One admitted signed-page grant and its opaque per-frame authority."""

    authorization_query: Any = field(repr=False)


type VoiceSessionFactoryV2 = Callable[[], AsyncSession]


@runtime_checkable
class VoiceSessionProviderProtocolV2(Protocol):
    """Host-owned speech settings and package grant authority."""

    def resolve_speech_credentials(
        self,
        *,
        tenant_id: str,
        provider_profile_id: str | None,
    ) -> VoiceSpeechCredentialsV2: ...

    async def admit_package_grant(
        self,
        *,
        ticket: object,
        user_id: str,
        tenant_id: str,
        project_id: str,
        conversation_id: str,
    ) -> VoicePackageGrantV2: ...


@dataclass(frozen=True, kw_only=True)
class VoiceSessionProviderV2:
    """Settings and database authority shared by every generation-owned session."""

    session_factory: VoiceSessionFactoryV2 = async_session_factory

    def resolve_speech_credentials(
        self,
        *,
        tenant_id: str,
        provider_profile_id: str | None,
    ) -> VoiceSpeechCredentialsV2:
        from src.infrastructure.adapters.secondary.external.volcengine import (
            speech_credentials as speech_credentials_module,
        )

        settings = get_settings()
        try:
            credentials = speech_credentials_module.resolve_speech_credentials(
                settings.speech_profiles_json,
                tenant_id,
                provider_profile_id,
            )
        except ValueError as error:
            raise VoiceSpeechCredentialsUnavailableV2(str(error)) from error
        return VoiceSpeechCredentialsV2(
            app_id=credentials.app_id,
            access_token=credentials.access_token,
            proxy=settings.speech_ws_proxy,
        )

    async def admit_package_grant(
        self,
        *,
        ticket: object,
        user_id: str,
        tenant_id: str,
        project_id: str,
        conversation_id: str,
    ) -> VoicePackageGrantV2:
        try:
            lease = PackageVoiceLease.admit(
                ticket,
                user=user_id,
                tenant=tenant_id,
                project=project_id,
                conversation=conversation_id,
            )
        except VoiceGrantDenied as error:
            raise VoicePackageGrantDeniedV2() from error
        query = lease.authorization_query()
        try:
            async with self.session_factory() as lease_db, approved_voice_frame(lease_db, query):
                pass
        except VoiceGrantDenied as error:
            raise VoicePackageGrantDeniedV2() from error
        return VoicePackageGrantV2(authorization_query=query)


def voice_package_frame_authority_v2(
    db: AsyncSession,
    grant: VoicePackageGrantV2,
) -> AbstractAsyncContextManager[None]:
    """Return the per-frame database authority for one admitted grant."""
    return approved_voice_frame(db, grant.authorization_query)


def _apply_voice_session_provider_v2(context: ContextV2, config: Mapping[str, Any]) -> None:
    if config.get("strategy") != "settings-shared":
        raise ValueError("Voice session provider requires strategy settings-shared")
    _ = context.provide(
        VOICE_SESSION_PROVIDER_SERVICE_V2,
        VoiceSessionProviderV2(),
        label="voice-session-provider",
    )


def voice_session_provider_definition_v2() -> PluginDefinitionV2:
    """Return the host-owned voice session provider."""
    return PluginDefinitionV2(
        module_ref=VOICE_SESSION_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(VOICE_SESSION_PROVIDER_MODULE_V2),
        apply=_apply_voice_session_provider_v2,
    )


__all__ = [
    "VOICE_SESSION_PROVIDER_INJECT_V2",
    "VOICE_SESSION_PROVIDER_MODULE_V2",
    "VOICE_SESSION_PROVIDER_SERVICE_V2",
    "VoicePackageGrantDeniedV2",
    "VoicePackageGrantV2",
    "VoiceSessionFactoryV2",
    "VoiceSessionProviderErrorV2",
    "VoiceSessionProviderProtocolV2",
    "VoiceSessionProviderV2",
    "VoiceSpeechCredentialsUnavailableV2",
    "VoiceSpeechCredentialsV2",
    "voice_package_frame_authority_v2",
    "voice_session_provider_definition_v2",
]
