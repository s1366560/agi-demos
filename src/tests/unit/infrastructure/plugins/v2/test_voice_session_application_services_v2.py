"""Application-seam coverage for voice session admission."""

from __future__ import annotations

from typing import Any

import pytest

from plugins.business.agent.backend.builtin.voice_session_application import (
    VOICE_SESSION_APPLICATION_MODULE_V2,
    VoiceConfigInvalidV2,
    VoiceCredentialsInvalidV2,
    VoiceGrantRevokedV2,
    VoiceModeUnsupportedV2,
    VoiceSessionAdmissionV2,
    VoiceSessionApplicationV2,
    voice_mode_v2,
    voice_session_application_definition_v2,
)
from src.domain.model.audio_session import AudioMode
from src.infrastructure.plugins.v2.voice_provider import (
    VoicePackageGrantDeniedV2,
    VoicePackageGrantV2,
    VoiceSpeechCredentialsUnavailableV2,
    VoiceSpeechCredentialsV2,
)

pytestmark = pytest.mark.unit

_DEFAULT_SPEAKER = "zh_female_tianmeixiaoyuan_moon_bigtts"


class FakeProvider:
    def __init__(self) -> None:
        self.credentials = VoiceSpeechCredentialsV2(
            app_id="speech-app",
            access_token="speech-token",
            proxy="wss://speech-proxy.test",
        )
        self.credentials_error: VoiceSpeechCredentialsUnavailableV2 | None = None
        self.grant = VoicePackageGrantV2(authorization_query=object())
        self.grant_error: VoicePackageGrantDeniedV2 | None = None
        self.grant_admissions: list[dict[str, Any]] = []
        self.credential_requests: list[tuple[str, str | None]] = []

    def resolve_speech_credentials(
        self,
        *,
        tenant_id: str,
        provider_profile_id: str | None,
    ) -> VoiceSpeechCredentialsV2:
        self.credential_requests.append((tenant_id, provider_profile_id))
        if self.credentials_error is not None:
            raise self.credentials_error
        return self.credentials

    async def admit_package_grant(
        self,
        *,
        ticket: object,
        user_id: str,
        tenant_id: str,
        project_id: str,
        conversation_id: str,
    ) -> VoicePackageGrantV2:
        self.grant_admissions.append(
            {
                "ticket": ticket,
                "user_id": user_id,
                "tenant_id": tenant_id,
                "project_id": project_id,
                "conversation_id": conversation_id,
            }
        )
        if self.grant_error is not None:
            raise self.grant_error
        return self.grant


def _application(provider: FakeProvider) -> VoiceSessionApplicationV2:
    return VoiceSessionApplicationV2(provider=provider)


async def _admit(
    application: VoiceSessionApplicationV2,
    config_message: object,
    *,
    package_session: str | None = None,
    package_ticket_present: bool = False,
    package_ticket: object = None,
) -> VoiceSessionAdmissionV2:
    return await application.admit_session(
        config_message,
        package_session=package_session,
        package_ticket_present=package_ticket_present,
        package_ticket=package_ticket,
        user_id="user-a",
        tenant_id="tenant-a",
        project_id="project-a",
        conversation_id="conversation-a",
    )


@pytest.mark.parametrize(
    ("config", "expected_mode"),
    [
        ({"type": "voice_config"}, AudioMode.DICTATION),
        ({"type": "voice_config", "mode": "meeting"}, AudioMode.MEETING),
        ({"type": "voice_config", "mode": "voice"}, AudioMode.VOICE),
    ],
)
async def test_config_message_maps_to_a_closed_audio_mode(
    config: dict[str, object],
    expected_mode: AudioMode,
) -> None:
    provider = FakeProvider()

    admission = await _admit(_application(provider), config)

    assert admission.mode is expected_mode
    assert admission.sample_rate == 16000
    assert admission.speaker == _DEFAULT_SPEAKER
    assert admission.access_key == "speech-token"
    assert admission.app_key == "speech-app"
    assert admission.proxy == "wss://speech-proxy.test"
    assert admission.package_grant is None
    assert provider.grant_admissions == []


async def test_client_speaker_rate_and_profile_are_preserved() -> None:
    provider = FakeProvider()
    config = {
        "type": "voice_config",
        "mode": "voice",
        "sample_rate": 48000,
        "speaker": "voice-speaker",
        "provider_profile_id": "profile-a",
    }

    admission = await _admit(_application(provider), config)

    assert admission.mode is AudioMode.VOICE
    assert admission.sample_rate == 48000
    assert admission.speaker == "voice-speaker"
    assert provider.credential_requests == [("tenant-a", "profile-a")]


@pytest.mark.parametrize(
    "config",
    [
        {"type": "voice_config", "mode": "automatic"},
        {"type": "voice_config", "mode": None},
    ],
)
async def test_unknown_mode_fails_before_credentials(config: dict[str, object]) -> None:
    provider = FakeProvider()

    with pytest.raises(VoiceModeUnsupportedV2):
        await _admit(_application(provider), config)

    assert provider.credential_requests == []


@pytest.mark.parametrize("message", [[], None, {"type": "voice_config_v2"}, {"mode": "voice"}])
async def test_first_message_must_be_a_voice_config(message: object) -> None:
    provider = FakeProvider()

    with pytest.raises(VoiceConfigInvalidV2):
        await _admit(_application(provider), message)

    assert provider.credential_requests == []


@pytest.mark.parametrize(
    ("package_session", "expected_mode"),
    [(None, "voice"), ("", "voice"), ("0", "voice"), ("1", "meeting")],
)
async def test_package_ticket_without_an_explicit_socket_grant_is_revoked(
    package_session: str | None,
    expected_mode: str,
) -> None:
    provider = FakeProvider()
    config = {"type": "voice_config", "mode": expected_mode, "package_ticket": "ticket"}

    with pytest.raises(VoiceGrantRevokedV2):
        await _admit(
            _application(provider),
            config,
            package_session=package_session,
            package_ticket_present=True,
            package_ticket="ticket",
        )

    assert provider.grant_admissions == []


@pytest.mark.parametrize("mode", ["voice", "dictation"])
async def test_explicit_socket_grant_is_admitted_for_call_and_dictation(mode: str) -> None:
    provider = FakeProvider()
    config = {"type": "voice_config", "mode": mode, "package_ticket": "signed-ticket"}

    admission = await _admit(
        _application(provider),
        config,
        package_session="1",
        package_ticket_present=True,
        package_ticket="signed-ticket",
    )

    assert admission.package_grant is provider.grant
    assert provider.grant_admissions == [
        {
            "ticket": "signed-ticket",
            "user_id": "user-a",
            "tenant_id": "tenant-a",
            "project_id": "project-a",
            "conversation_id": "conversation-a",
        }
    ]


async def test_denied_package_grant_becomes_a_revoked_session() -> None:
    provider = FakeProvider()
    provider.grant_error = VoicePackageGrantDeniedV2()
    config = {"type": "voice_config", "mode": "voice", "package_ticket": "withdrawn"}

    with pytest.raises(VoiceGrantRevokedV2):
        await _admit(
            _application(provider),
            config,
            package_session="1",
            package_ticket_present=True,
            package_ticket="withdrawn",
        )

    assert provider.credential_requests == []


async def test_speech_profile_failure_preserves_the_public_message() -> None:
    provider = FakeProvider()
    provider.credentials_error = VoiceSpeechCredentialsUnavailableV2("speech_profile_required")

    with pytest.raises(VoiceCredentialsInvalidV2) as error:
        await _admit(_application(provider), {"type": "voice_config"})

    assert str(error.value) == "speech_profile_required"


def test_voice_mode_projection_keeps_legacy_dictation_default() -> None:
    assert voice_mode_v2({}) is AudioMode.DICTATION
    assert voice_mode_v2({"mode": "meeting"}) is AudioMode.MEETING
    assert voice_mode_v2({"mode": "voice"}) is AudioMode.VOICE
    with pytest.raises(ValueError):
        voice_mode_v2({"mode": "automatic"})


def test_application_definition_uses_the_generated_contract_binding() -> None:
    definition = voice_session_application_definition_v2()

    assert definition.module_ref == VOICE_SESSION_APPLICATION_MODULE_V2
    assert definition.contract_digest.startswith("sha256:")
