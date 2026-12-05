"""Public WebSocket admission behaviour for the package voice session application."""

from __future__ import annotations

import asyncio
from pathlib import Path
from types import SimpleNamespace
from typing import ClassVar
from unittest.mock import AsyncMock

import pytest

from src.infrastructure.adapters.primary.web.routers import voice_websocket
from src.infrastructure.adapters.secondary.external.volcengine import (
    asr_streaming_client,
    speech_credentials,
)
from src.infrastructure.plugins.v2 import voice_provider
from src.infrastructure.plugins.v2.boundary import pin_generation_v2
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.runtime_host import PlatformPluginRuntimeHostV2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[8]


class FakeSocket:
    def __init__(
        self,
        config: object,
        *,
        query_params: dict[str, str] | None = None,
        receive: object | None = None,
    ) -> None:
        self.headers: dict[str, str] = {"authorization": "Bearer ms_sk_fixture"}
        self.query_params = query_params or {}
        self.accept = AsyncMock()
        self.close = AsyncMock()
        self.send_json = AsyncMock()
        self.send_bytes = AsyncMock()
        self.receive_json = AsyncMock(return_value=config)
        self.receive = AsyncMock(
            return_value={"type": "websocket.disconnect"} if receive is None else receive
        )


class FakeASRStreamingClient:
    instances: ClassVar[list[FakeASRStreamingClient]] = []

    def __init__(self, access_token: str, app_id: str, *, proxy: str | None = None) -> None:
        self.access_token = access_token
        self.app_id = app_id
        self.proxy = proxy
        self.connected = False
        self.closed = False
        self.sent: list[tuple[bytes, bool]] = []
        type(self).instances.append(self)

    async def connect(self) -> None:
        self.connected = True

    async def send_audio(self, data: bytes, *, is_last: bool) -> None:
        self.sent.append((data, is_last))

    async def receive(self) -> None:
        return None

    async def close(self) -> None:
        self.closed = True


async def _host() -> PlatformPluginRuntimeHostV2:
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    publication = await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=303,
        version=303,
        nonce="voice-session-admission",
    )
    assert publication.accepted is True
    return host


async def _run(
    host: PlatformPluginRuntimeHostV2,
    monkeypatch: pytest.MonkeyPatch,
    socket: FakeSocket,
) -> None:
    monkeypatch.setattr(
        voice_websocket,
        "authenticate_websocket",
        AsyncMock(return_value=("user-a", "tenant-a")),
    )
    monkeypatch.setattr(
        voice_websocket,
        "voice_conversation_tenant",
        AsyncMock(return_value="tenant-a"),
    )
    async with pin_generation_v2(host):
        await asyncio.wait_for(
            voice_websocket.voice_chat_endpoint(
                socket,
                None,
                "project-a",
                "conversation-a",
                AsyncMock(),
            ),
            timeout=10,
        )


async def test_route_rejects_non_config_first_message(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    host = await _host()
    socket = FakeSocket({"type": "hello"})
    try:
        await _run(host, monkeypatch, socket)
    finally:
        await host.close()

    assert socket.accept.await_count == 1
    socket.send_json.assert_awaited_once_with(
        {"type": "error", "message": "First message must be type 'voice_config'"}
    )
    socket.close.assert_awaited_once_with(code=4000)


async def test_route_rejects_unknown_mode(monkeypatch: pytest.MonkeyPatch) -> None:
    host = await _host()
    socket = FakeSocket({"type": "voice_config", "mode": "automatic"})
    try:
        await _run(host, monkeypatch, socket)
    finally:
        await host.close()

    socket.send_json.assert_awaited_once_with(
        {"type": "error", "message": "Unsupported voice mode"}
    )
    socket.close.assert_awaited_once_with(code=4000)


async def test_route_rejects_package_ticket_without_explicit_socket_grant(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    host = await _host()
    socket = FakeSocket(
        {"type": "voice_config", "mode": "voice", "package_ticket": "ticket"},
    )
    try:
        await _run(host, monkeypatch, socket)
    finally:
        await host.close()

    socket.send_json.assert_awaited_once_with({"type": "error", "message": "voice_grant_revoked"})
    socket.close.assert_awaited_once_with(code=4003)


async def test_route_reports_unresolvable_tenant_speech_profile(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        voice_provider,
        "get_settings",
        lambda: SimpleNamespace(speech_profiles_json=None, speech_ws_proxy=None),
    )
    host = await _host()
    socket = FakeSocket({"type": "voice_config"})
    try:
        await _run(host, monkeypatch, socket)
    finally:
        await host.close()

    socket.send_json.assert_awaited_once_with(
        {"type": "error", "message": "speech_profile_required"}
    )
    socket.close.assert_awaited_once_with(code=4000)


async def test_route_opens_dictation_pipeline_after_admission(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    FakeASRStreamingClient.instances.clear()
    monkeypatch.setattr(
        speech_credentials,
        "resolve_speech_credentials",
        lambda *_args: SimpleNamespace(app_id="app-a", access_token="token-a"),
    )
    monkeypatch.setattr(
        voice_provider,
        "get_settings",
        lambda: SimpleNamespace(speech_profiles_json=None, speech_ws_proxy=None),
    )
    monkeypatch.setattr(
        asr_streaming_client,
        "AsyncASRStreamingClient",
        FakeASRStreamingClient,
    )
    host = await _host()
    socket = FakeSocket({"type": "voice_config"})
    try:
        await _run(host, monkeypatch, socket)
    finally:
        await host.close()

    assert socket.close.await_count == 0
    assert FakeASRStreamingClient.instances
    client = FakeASRStreamingClient.instances[0]
    assert (client.access_token, client.app_id, client.proxy) == ("token-a", "app-a", None)
    assert client.connected is True
    assert client.closed is True
    assert client.sent == [(b"", True)]
    assert all(call.args[0].get("type") != "error" for call in socket.send_json.call_args_list)


def test_source_has_no_unused_voice_protocol_helpers() -> None:
    source = (Path(voice_websocket.__file__)).read_text(encoding="utf-8")

    assert "PackageVoiceLease" not in source
    assert "approved_voice_frame" not in source
    assert "get_settings" not in source
    assert "voice_mode(" not in source
