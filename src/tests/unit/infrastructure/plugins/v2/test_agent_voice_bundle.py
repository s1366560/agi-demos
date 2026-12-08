"""T1e: voice-session provider stays in the host, application moves to the package."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_PROFILE = _ROOT / "config/plugin-profiles/memstack-default.v2.yaml"
_PROVIDER = _ROOT / "src/infrastructure/plugins/v2/voice_provider.py"
_APPLICATION = _ROOT / "plugins/business/agent/backend/builtin/voice_session_application.py"
_AUTHORITY = (
    _ROOT / "src/infrastructure/adapters/primary/web/voice_session_application_authority_v2.py"
)
_ROUTER = _ROOT / "src/infrastructure/adapters/primary/web/routers/voice_websocket.py"


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_voice_session_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/voice/session-provider"]
    application = modules["builtin://memstack/application/voice-session-services"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.voice_provider:voice_session_provider_definition_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/voice_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.voice_session_application:"
        "voice_session_application_definition_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/voice_session_application.py"
    )


def test_voice_boundary_keeps_grant_sql_and_speech_settings_in_the_host() -> None:
    provider = _PROVIDER.read_text(encoding="utf-8")
    application = _APPLICATION.read_text(encoding="utf-8")

    assert "PackageVoiceLease" in provider
    assert "approved_voice_frame" in provider
    assert "resolve_speech_credentials" in provider
    assert "AsyncSession" in provider
    assert "Sql" not in application
    assert "AsyncSession" not in application
    assert "approved_voice_frame" not in application
    assert "src.host.operations" not in application
    assert "VoiceGrantRevokedV2" in application


def test_voice_websocket_consumers_use_the_package_application() -> None:
    authority = _AUTHORITY.read_text(encoding="utf-8")
    router = _ROUTER.read_text(encoding="utf-8")
    profile = _PROFILE.read_text(encoding="utf-8")

    assert "plugins.business.agent.backend.builtin.voice_session_application" in authority
    assert "plugins.business.agent.backend.builtin.voice_session_application" in router
    assert "voice_session_application_authority_v2" in router
    assert "PackageVoiceLease.admit" not in router
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/voice-session-services" in refs
    assert "builtin://memstack/voice/session-provider" in refs
    assert "builtin://memstack/voice/session-provider" in profile
    assert "builtin://memstack/application/voice-session-services" in profile
