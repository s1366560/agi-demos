"""Package-owned application seam for voice session admission.

Config-message mapping, authorization policy for signed microphone grants, and the
typed admission projected onto the transport stay here. The host provider owns the
database grant check and the Volcengine speech settings; the WebSocket transport,
audio clients, and per-frame authority stay on the host router.
"""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass, field
from typing import Any, Protocol, runtime_checkable

from src.domain.model.audio_session import AudioMode
from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)
from src.infrastructure.plugins.v2.voice_provider import (
    VOICE_SESSION_PROVIDER_INJECT_V2,
    VoicePackageGrantDeniedV2,
    VoicePackageGrantV2,
    VoiceSessionProviderProtocolV2,
    VoiceSpeechCredentialsUnavailableV2,
)

VOICE_SESSION_APPLICATION_MODULE_V2 = "builtin://memstack/application/voice-session-services"
VOICE_SESSION_APPLICATION_SERVICE_V2 = "service:application.voice-session-services"

_DEFAULT_SPEAKER_V2 = "zh_female_tianmeixiaoyuan_moon_bigtts"
_DEFAULT_SAMPLE_RATE_V2 = 16000
_PACKAGE_GRANT_MODES_V2 = frozenset({AudioMode.VOICE, AudioMode.DICTATION})


class VoiceSessionApplicationErrorV2(RuntimeError):
    """Base failure for the voice session application seam."""


class VoiceConfigInvalidV2(VoiceSessionApplicationErrorV2):
    """The first client message is not a voice configuration message."""


class VoiceModeUnsupportedV2(VoiceSessionApplicationErrorV2):
    """The requested audio mode is outside the closed protocol modes."""


class VoiceGrantRevokedV2(VoiceSessionApplicationErrorV2):
    """The signed microphone grant is unavailable or withdrawn."""


class VoiceCredentialsInvalidV2(VoiceSessionApplicationErrorV2):
    """The exact tenant speech profile could not resolve runtime credentials."""


@dataclass(frozen=True, kw_only=True)
class VoiceSessionAdmissionV2:
    """One validated voice session projected onto the audio transport."""

    mode: AudioMode
    sample_rate: int
    speaker: str
    access_key: str = field(repr=False)
    app_key: str = field(repr=False)
    proxy: str | None
    package_grant: VoicePackageGrantV2 | None


def voice_mode_v2(config: Mapping[str, Any]) -> AudioMode:
    """Legacy clients fail safe to transcription until they explicitly select voice."""
    return AudioMode(config.get("mode", "dictation"))


@dataclass(frozen=True, kw_only=True)
class VoiceSessionApplicationV2:
    """Admission decisions for one microphone session."""

    provider: VoiceSessionProviderProtocolV2

    async def admit_session(
        self,
        config_message: object,
        *,
        package_session: str | None,
        package_ticket_present: bool,
        package_ticket: object,
        user_id: str,
        tenant_id: str,
        project_id: str,
        conversation_id: str,
    ) -> VoiceSessionAdmissionV2:
        if not isinstance(config_message, dict) or config_message.get("type") != "voice_config":
            raise VoiceConfigInvalidV2()
        try:
            mode = voice_mode_v2(config_message)
        except (ValueError, TypeError) as error:
            raise VoiceModeUnsupportedV2() from error

        package_grant: VoicePackageGrantV2 | None = None
        if package_session is not None or package_ticket_present:
            if package_session != "1" or mode not in _PACKAGE_GRANT_MODES_V2:
                raise VoiceGrantRevokedV2()
            try:
                package_grant = await self.provider.admit_package_grant(
                    ticket=package_ticket,
                    user_id=user_id,
                    tenant_id=tenant_id,
                    project_id=project_id,
                    conversation_id=conversation_id,
                )
            except VoicePackageGrantDeniedV2 as error:
                raise VoiceGrantRevokedV2() from error

        try:
            credentials = self.provider.resolve_speech_credentials(
                tenant_id=tenant_id,
                provider_profile_id=config_message.get("provider_profile_id"),
            )
        except VoiceSpeechCredentialsUnavailableV2 as error:
            raise VoiceCredentialsInvalidV2(str(error)) from error

        return VoiceSessionAdmissionV2(
            mode=mode,
            sample_rate=config_message.get("sample_rate", _DEFAULT_SAMPLE_RATE_V2),
            speaker=config_message.get("speaker", _DEFAULT_SPEAKER_V2),
            access_key=credentials.access_token,
            app_key=credentials.app_id,
            proxy=credentials.proxy,
            package_grant=package_grant,
        )


@runtime_checkable
class VoiceSessionApplicationResolverProtocolV2(Protocol):
    """Resolve the generation-owned voice session application."""

    def resolve(self, operation: OperationContextV2) -> VoiceSessionApplicationV2: ...


@dataclass(frozen=True, kw_only=True)
class VoiceSessionApplicationResolverV2:
    """Consumer that never imports or selects a concrete voice provider."""

    provider: VoiceSessionProviderProtocolV2

    def resolve(self, operation: OperationContextV2) -> VoiceSessionApplicationV2:
        _ = operation
        return VoiceSessionApplicationV2(provider=self.provider)


def _apply_voice_session_application_v2(context: ContextV2, config: Mapping[str, Any]) -> None:
    if config.get("strategy") != "operation-scoped-provider":
        raise ValueError(
            "Voice session application resolver requires strategy operation-scoped-provider"
        )
    provider = context.require(VOICE_SESSION_PROVIDER_INJECT_V2)
    if not isinstance(provider, VoiceSessionProviderProtocolV2):
        raise RuntimeV2Error(
            "invalid_voice_session_provider",
            "Voice session provider inject does not implement the provider contract",
        )
    _ = context.provide(
        VOICE_SESSION_APPLICATION_SERVICE_V2,
        VoiceSessionApplicationResolverV2(provider=provider),
        label="voice-session-application",
    )


def voice_session_application_definition_v2() -> PluginDefinitionV2:
    """Return the generation-owned voice session application consumer."""
    return PluginDefinitionV2(
        module_ref=VOICE_SESSION_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(VOICE_SESSION_APPLICATION_MODULE_V2),
        apply=_apply_voice_session_application_v2,
    )


__all__ = [
    "VOICE_SESSION_APPLICATION_MODULE_V2",
    "VOICE_SESSION_APPLICATION_SERVICE_V2",
    "VoiceConfigInvalidV2",
    "VoiceCredentialsInvalidV2",
    "VoiceGrantRevokedV2",
    "VoiceModeUnsupportedV2",
    "VoiceSessionAdmissionV2",
    "VoiceSessionApplicationErrorV2",
    "VoiceSessionApplicationResolverProtocolV2",
    "VoiceSessionApplicationResolverV2",
    "VoiceSessionApplicationV2",
    "voice_mode_v2",
    "voice_session_application_definition_v2",
]
