"""Host-provider coverage for voice session admission."""

from __future__ import annotations

from types import SimpleNamespace
from typing import Any

import pytest

from src.infrastructure.plugins.v2 import voice_provider
from src.infrastructure.plugins.v2.voice_provider import (
    VOICE_SESSION_PROVIDER_MODULE_V2,
    VoicePackageGrantDeniedV2,
    VoicePackageGrantV2,
    VoiceSessionProviderV2,
    VoiceSpeechCredentialsUnavailableV2,
    voice_package_frame_authority_v2,
    voice_session_provider_definition_v2,
)

pytestmark = pytest.mark.unit

_SPEECH_PROFILES = """
[
  {
    "id": "profile-a",
    "tenant_id": "tenant-a",
    "provider": "volcengine",
    "app_id_ref": "env://MEMSTACK_SPEECH_APP_ID",
    "access_token_ref": "env://MEMSTACK_SPEECH_ACCESS_TOKEN"
  }
]
"""


def _provider(
    monkeypatch: pytest.MonkeyPatch, *, profiles: str | None = None
) -> VoiceSessionProviderV2:
    monkeypatch.setattr(
        voice_provider,
        "get_settings",
        lambda: SimpleNamespace(
            speech_profiles_json=_SPEECH_PROFILES if profiles is None else profiles,
            speech_ws_proxy="wss://speech-proxy.test",
        ),
    )
    return VoiceSessionProviderV2()


def test_exact_tenant_speech_profile_projects_opaque_credentials(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MEMSTACK_SPEECH_APP_ID", "app-a")
    monkeypatch.setenv("MEMSTACK_SPEECH_ACCESS_TOKEN", "token-a")
    provider = _provider(monkeypatch)

    credentials = provider.resolve_speech_credentials(
        tenant_id="tenant-a",
        provider_profile_id="profile-a",
    )

    assert credentials.app_id == "app-a"
    assert credentials.access_token == "token-a"
    assert credentials.proxy == "wss://speech-proxy.test"
    assert "app-a" not in repr(credentials)
    assert "token-a" not in repr(credentials)


@pytest.mark.parametrize("tenant_id", ["tenant-b", "tenant-a"])
def test_missing_or_ambiguous_speech_profile_is_unavailable(
    monkeypatch: pytest.MonkeyPatch,
    tenant_id: str,
) -> None:
    monkeypatch.setenv("MEMSTACK_SPEECH_APP_ID", "app-a")
    monkeypatch.setenv("MEMSTACK_SPEECH_ACCESS_TOKEN", "token-a")
    provider = _provider(monkeypatch)

    with pytest.raises(VoiceSpeechCredentialsUnavailableV2) as error:
        provider.resolve_speech_credentials(
            tenant_id=tenant_id,
            provider_profile_id="profile-b",
        )

    assert str(error.value) == "speech_profile_required"


async def test_malformed_package_ticket_is_denied_before_the_database(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def unexpected_session() -> Any:
        raise AssertionError("a rejected ticket must not open a database session")

    provider = VoiceSessionProviderV2(session_factory=unexpected_session)

    with pytest.raises(VoicePackageGrantDeniedV2):
        await provider.admit_package_grant(
            ticket="not-a-signed-ticket",
            user_id="user-a",
            tenant_id="tenant-a",
            project_id="project-a",
            conversation_id="conversation-a",
        )


def test_frame_authority_binds_the_host_grant_query(monkeypatch: pytest.MonkeyPatch) -> None:
    observed: list[tuple[object, object]] = []
    marker = object()

    def approved_frame(db: object, query: object) -> object:
        observed.append((db, query))
        return marker

    monkeypatch.setattr(voice_provider, "approved_voice_frame", approved_frame)
    db = object()
    grant = VoicePackageGrantV2(authorization_query="grant-query")

    authority = voice_package_frame_authority_v2(db, grant)  # type: ignore[arg-type]

    assert authority is marker
    assert observed == [(db, "grant-query")]


def test_provider_definition_uses_the_generated_contract_binding() -> None:
    definition = voice_session_provider_definition_v2()

    assert definition.module_ref == VOICE_SESSION_PROVIDER_MODULE_V2
    assert definition.contract_digest.startswith("sha256:")
