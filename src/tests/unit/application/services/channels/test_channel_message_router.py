"""Unit tests for ChannelMessageRouter."""

import asyncio
import json
import logging
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, MagicMock, Mock, patch

import pytest

import src.application.services.channels.channel_message_router as channel_message_router_module
from src.application.services.channels.channel_message_router import ChannelMessageRouter
from src.domain.model.channels.message import (
    ChatType,
    Message,
    MessageContent,
    MessageType,
    SenderInfo,
)
from src.infrastructure.agent.sisyphus.builtin_agent import BUILTIN_SISYPHUS_ID
from src.infrastructure.plugins.v2.boundary import (
    OPERATION_DB_SESSION_SERVICE_V2,
    OPERATION_IDENTITY_SERVICE_V2,
    OPERATION_METADATA_SERVICE_V2,
    OPERATION_PLUGIN_DISTRIBUTION_SERVICE_V2,
    clear_process_generation_host_v2,
    current_operation_context_v2,
    install_process_generation_host_v2,
    pin_agent_turn_operation_v2 as real_pin_agent_turn_operation_v2,
)
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.channel_runtime import UnavailableChannelRuntimeServiceV2
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.runtime_host import PlatformPluginRuntimeHostV2

_ROOT = Path(__file__).resolve().parents[6]
_REAL_RESOLVE_CHANNEL_AGENT_ID_V2 = ChannelMessageRouter._resolve_channel_agent_id_v2


@asynccontextmanager
async def _noop_agent_turn_operation(**_kwargs: object) -> AsyncIterator[None]:
    yield None


@asynccontextmanager
async def _noop_operation(*_args: object, **_kwargs: object) -> AsyncIterator[None]:
    yield None


@asynccontextmanager
async def _test_session(session: object) -> AsyncIterator[object]:
    yield session


async def _profile_default_agent_id(*_args: object, **_kwargs: object) -> str:
    return BUILTIN_SISYPHUS_ID


@pytest.fixture(autouse=True)
def _isolate_legacy_router_tests_from_generation_host(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        channel_message_router_module,
        "pin_agent_turn_operation_v2",
        _noop_agent_turn_operation,
        raising=False,
    )
    monkeypatch.setattr(
        ChannelMessageRouter,
        "_resolve_channel_agent_id_v2",
        _profile_default_agent_id,
    )


def _build_message(*, text: str, raw_data: dict | None = None) -> Message:
    """Build a minimal channel message for tests."""
    return Message(
        channel="feishu",
        chat_type=ChatType.P2P,
        chat_id="chat-1",
        sender=SenderInfo(id="sender-1", name="Test User"),
        content=MessageContent(type=MessageType.TEXT, text=text),
        project_id="project-1",
        raw_data=raw_data,
    )


@pytest.mark.unit
async def test_route_channel_message_pins_process_generation_for_complete_boundary() -> None:
    host = object()
    events: list[str] = []

    @asynccontextmanager
    async def pin_generation(target: object) -> AsyncIterator[object]:
        assert target is host
        events.append("pin-enter")
        yield object()
        events.append("pin-exit")

    async def route_message(_message: Message) -> None:
        events.append("route")

    router = SimpleNamespace(route_message=route_message)
    with (
        patch.object(
            channel_message_router_module,
            "current_process_generation_host_v2",
            return_value=host,
        ),
        patch.object(
            channel_message_router_module,
            "pin_generation_v2",
            pin_generation,
            create=True,
        ),
        patch.object(
            channel_message_router_module,
            "get_channel_message_router",
            return_value=router,
        ),
    ):
        await channel_message_router_module.route_channel_message(_build_message(text="hello"))

    assert events == ["pin-enter", "route", "pin-exit"]


@pytest.mark.unit
def test_extract_channel_config_id_rejects_untrusted_top_level_payload() -> None:
    """Router should trust only internally injected _routing metadata."""
    router = ChannelMessageRouter()
    message = _build_message(
        text="hello",
        raw_data={"channel_config_id": "untrusted-config-id"},
    )

    assert router._extract_channel_config_id(message) is None


@pytest.mark.unit
def test_build_session_key_includes_topic_and_thread() -> None:
    """Session key should deterministically include topic/thread when present."""
    router = ChannelMessageRouter()
    message = _build_message(
        text="hello",
        raw_data={
            "_routing": {
                "channel_config_id": "cfg-1",
                "topic_id": "topic-42",
                "thread_id": "thread-99",
            }
        },
    )

    session_key = router._build_session_key(message, "cfg-1")
    assert "config:cfg-1" in session_key
    assert ":topic:topic-42" in session_key
    assert ":thread:thread-99" in session_key


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_error_reply_log_omits_error_message(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Error reply logs should not echo user-visible error details."""
    router = ChannelMessageRouter()
    router._resolve_channel_config_id_from_message = AsyncMock(return_value="cfg-1")
    adapter = SimpleNamespace(send_text=AsyncMock())
    manager = SimpleNamespace(connections={"cfg-1": SimpleNamespace(adapter=adapter)})
    message = _build_message(
        text="upload failed",
        raw_data={"_routing": {"channel_message_id": "msg-1"}},
    )
    error_message = (
        "Sorry, file import failed. Filename: private-roadmap.pdf "
        "at /workspace/input/private-roadmap.pdf"
    )
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.plugins.v2.channel_runtime.current_channel_runtime_v2",
        return_value=manager,
    ):
        await router._send_error_reply(message, error_message)

    adapter.send_text.assert_awaited_once_with(
        to="chat-1",
        text=error_message,
        reply_to="msg-1",
    )
    assert "private-roadmap.pdf" not in caplog.text
    assert "Sorry, file import failed" not in caplog.text
    assert "/workspace/input/private-roadmap.pdf" not in caplog.text
    assert "has_error_message=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_error_reply_missing_connection_log_omits_config_id(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Missing connection logs should not expose channel config identifiers."""
    router = ChannelMessageRouter()
    router._resolve_channel_config_id_from_message = AsyncMock(return_value="secret-config-id")
    manager = SimpleNamespace(connections={})
    message = _build_message(text="hello")
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.plugins.v2.channel_runtime.current_channel_runtime_v2",
        return_value=manager,
    ):
        await router._send_error_reply(message, "Sorry, failed")

    assert "secret-config-id" not in caplog.text
    assert "has_channel_config_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_error_reply_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Error reply failures should not expose channel IDs, error text, or exception details."""
    router = ChannelMessageRouter()
    router._resolve_channel_config_id_from_message = AsyncMock(return_value="cfg-1")
    adapter = SimpleNamespace(send_text=AsyncMock(side_effect=RuntimeError("secret-reply-token")))
    manager = SimpleNamespace(connections={"cfg-1": SimpleNamespace(adapter=adapter)})
    message = _build_message(text="hello")
    error_message = "Sensitive failure with private-roadmap.pdf"
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.plugins.v2.channel_runtime.current_channel_runtime_v2",
        return_value=manager,
    ):
        await router._send_error_reply(message, error_message)

    assert "secret-reply-token" not in caplog.text
    assert "private-roadmap.pdf" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_route_message_skips_bot_echo_messages() -> None:
    """Router should skip app/bot sender messages to avoid echo loops."""
    router = ChannelMessageRouter()
    router._get_or_create_conversation = AsyncMock()
    router._store_message_history = AsyncMock()
    router._invoke_agent = AsyncMock()

    message = _build_message(
        text="hello",
        raw_data={"event": {"sender": {"sender_type": "app"}}},
    )

    await router.route_message(message)

    router._get_or_create_conversation.assert_not_called()
    router._store_message_history.assert_not_called()
    router._invoke_agent.assert_not_called()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_route_message_broadcasts_inbound_user_message_to_workspace(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Router should emit realtime inbound user message event for workspace."""
    router = ChannelMessageRouter()
    router._get_or_create_conversation = AsyncMock(return_value="secret-conversation-id")
    router._store_message_history = AsyncMock()
    router._broadcast_workspace_event = AsyncMock()
    router._invoke_agent = AsyncMock()

    message = _build_message(
        text="hello from feishu",
        raw_data={
            "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "om_1"},
            "event": {"sender": {"sender_type": "user"}},
        },
    )
    message.chat_id = "secret-chat-id"
    message.sender = SenderInfo(id="secret-sender-id", name="Test User")
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    await router.route_message(message)

    message_calls = [
        call.kwargs
        for call in router._broadcast_workspace_event.await_args_list
        if call.kwargs.get("event_type") == "message"
    ]
    assert len(message_calls) == 1
    broadcast_call = message_calls[0]
    assert broadcast_call["event_data"]["metadata"]["source"] == "channel_inbound"
    assert broadcast_call["event_data"]["content"] == "hello from feishu"
    router._invoke_agent.assert_awaited_once_with(message, "secret-conversation-id", None)
    assert "secret-conversation-id" not in caplog.text
    assert "secret-chat-id" not in caplog.text
    assert "secret-sender-id" not in caplog.text
    assert "has_conversation_id=True" in caplog.text
    assert "has_chat_id=True" in caplog.text
    assert "has_sender_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_route_message_missing_conversation_log_omits_chat_identifier(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Conversation lookup failure logs should not expose channel chat identifiers."""
    router = ChannelMessageRouter()
    router._get_or_create_conversation = AsyncMock(return_value=None)
    router._store_message_history = AsyncMock()
    router._invoke_agent = AsyncMock()
    message = _build_message(text="hello")
    message.chat_id = "secret-chat-id"
    message.sender = SenderInfo(id="secret-sender-id", name="Test User")
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    await router.route_message(message)

    router._get_or_create_conversation.assert_awaited_once_with(message)
    router._store_message_history.assert_not_awaited()
    router._invoke_agent.assert_not_awaited()
    assert "secret-chat-id" not in caplog.text
    assert "secret-sender-id" not in caplog.text
    assert "has_chat_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_route_message_error_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Route exception logs should keep error shape without echoing exception details."""
    router = ChannelMessageRouter()
    router._get_or_create_conversation = AsyncMock(side_effect=RuntimeError("secret-routing-token"))
    message = _build_message(text="hello")
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    await router.route_message(message)

    assert "secret-routing-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_get_or_create_conversation_database_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Conversation DB errors should log error type without exception details."""
    router = ChannelMessageRouter()
    message = _build_message(
        text="hello",
        raw_data={"_routing": {"channel_config_id": "cfg-1"}},
    )
    session_ctx = AsyncMock()
    session_ctx.__aenter__.side_effect = RuntimeError("secret-database-token")
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
        return_value=session_ctx,
    ):
        result = await router._get_or_create_conversation(message)

    assert result is None
    assert "secret-database-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_find_or_create_conversation_project_log_omits_project_id(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Missing project logs should not expose project identifiers."""
    router = ChannelMessageRouter()
    session = MagicMock()
    session.get = AsyncMock(return_value=None)
    message = _build_message(text="hello")
    message.project_id = "secret-project-id"
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    result = await router._find_or_create_conversation_db(
        session=session,
        message=message,
        session_key="session-key",
        channel_config_id="cfg-1",
    )

    assert result is None
    assert "secret-project-id" not in caplog.text
    assert "has_project_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_find_or_create_conversation_config_log_omits_config_id(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Invalid channel config logs should not expose config identifiers."""
    router = ChannelMessageRouter()
    session = MagicMock()
    project = SimpleNamespace(id="project-1")
    session.get = AsyncMock(side_effect=[project, None])
    message = _build_message(text="hello")
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    result = await router._find_or_create_conversation_db(
        session=session,
        message=message,
        session_key="session-key",
        channel_config_id="secret-config-id",
    )

    assert result is None
    assert "secret-config-id" not in caplog.text
    assert "has_channel_config_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_find_or_create_conversation_success_log_omits_ids(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Conversation creation logs should not expose conversation or chat IDs."""
    router = ChannelMessageRouter()
    project = SimpleNamespace(id="project-1", tenant_id="tenant-1", owner_id="owner-1")
    config = SimpleNamespace(id="secret-config-id", project_id="project-1", created_by=None)
    session = MagicMock()
    session.get = AsyncMock(side_effect=[project, config])
    session.add = MagicMock()
    session.flush = AsyncMock()

    binding_repo = MagicMock()
    binding_repo.get_by_session_key = AsyncMock(return_value=None)

    async def _upsert_binding(**kwargs: object) -> SimpleNamespace:
        return SimpleNamespace(conversation_id=kwargs["conversation_id"])

    binding_repo.upsert = AsyncMock(side_effect=_upsert_binding)
    message = _build_message(text="hello")
    message.chat_id = "secret-chat-id"
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.adapters.secondary.persistence.channel_repository."
        "ChannelSessionBindingRepository",
        return_value=binding_repo,
    ):
        result = await router._find_or_create_conversation_db(
            session=session,
            message=message,
            session_key="session-key",
            channel_config_id="secret-config-id",
        )

    created_conversation = session.add.call_args.args[0]
    assert result == created_conversation.id
    assert created_conversation.id not in caplog.text
    assert "secret-chat-id" not in caplog.text
    assert "secret-config-id" not in caplog.text
    assert "Created new conversation" in caplog.text
    assert "has_conversation_id=True" in caplog.text
    assert "has_chat_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_store_message_history_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Message history persistence failures should not expose exception details."""
    router = ChannelMessageRouter()
    message = _build_message(
        text="hello",
        raw_data={"_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"}},
    )
    session_ctx = AsyncMock()
    session_ctx.__aenter__.side_effect = RuntimeError("secret-history-token")
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
        return_value=session_ctx,
    ):
        await router._store_message_history(message, "conv-1")

    assert "secret-history-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_store_message_history_missing_message_id_log_omits_synthetic_id(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Synthetic channel message IDs should not be echoed in persistence logs."""
    router = ChannelMessageRouter()
    router._resolve_channel_config_id = AsyncMock(return_value="secret-config-id")
    message = _build_message(
        text="hello",
        raw_data={"_routing": {"channel_config_id": "secret-config-id"}},
    )

    mock_dedupe_result = MagicMock()
    mock_dedupe_result.scalar_one_or_none.return_value = None
    session = MagicMock()
    session.execute = AsyncMock(return_value=mock_dedupe_result)
    session.commit = AsyncMock()

    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    mock_repo = MagicMock()
    mock_repo.create = AsyncMock()
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch(
            "src.infrastructure.adapters.secondary.persistence.channel_repository.ChannelMessageRepository",
            return_value=mock_repo,
        ),
    ):
        await router._store_message_history(message, "conv-1")

    assert "secret-config-id" not in caplog.text
    assert "generated-" not in caplog.text
    assert "Missing channel_message_id" in caplog.text
    assert "has_synthetic_channel_message_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_store_message_history_duplicate_log_omits_channel_identifiers(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Duplicate inbound logs should not echo channel config or message IDs."""
    router = ChannelMessageRouter()
    router._resolve_channel_config_id = AsyncMock(return_value="secret-config-id")
    message = _build_message(
        text="hello",
        raw_data={
            "_routing": {
                "channel_config_id": "secret-config-id",
                "channel_message_id": "secret-message-id",
            }
        },
    )

    mock_dedupe_result = MagicMock()
    mock_dedupe_result.scalar_one_or_none.return_value = "existing-row-id"
    session = MagicMock()
    session.execute = AsyncMock(return_value=mock_dedupe_result)

    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    mock_repo = MagicMock()
    mock_repo.create = AsyncMock()
    caplog.set_level(
        logging.DEBUG,
        logger="src.application.services.channels.channel_message_router",
    )

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch(
            "src.infrastructure.adapters.secondary.persistence.channel_repository.ChannelMessageRepository",
            return_value=mock_repo,
        ),
    ):
        await router._store_message_history(message, "conv-1")

    mock_repo.create.assert_not_awaited()
    assert "secret-config-id" not in caplog.text
    assert "secret-message-id" not in caplog.text
    assert "Duplicate inbound message skipped" in caplog.text
    assert "has_channel_config_id=True" in caplog.text
    assert "has_channel_message_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_process_media_if_needed_logs_metadata_without_media_identifiers(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Media import logs should not expose platform keys or file names."""
    router = ChannelMessageRouter()
    router._ensure_media_import_service = AsyncMock()
    router._do_media_import = AsyncMock()
    router._media_import_service = object()
    message = Message(
        channel="feishu",
        chat_type=ChatType.P2P,
        chat_id="chat-1",
        sender=SenderInfo(id="sender-1", name="Test User"),
        content=MessageContent(
            type=MessageType.FILE,
            image_key="img-secret-key",
            file_key="file-secret-key",
            file_name="private-roadmap.pdf",
            size=42,
            mime_type="application/pdf",
        ),
        project_id="project-1",
    )
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._process_media_if_needed(message, "conv-1")

    router._ensure_media_import_service.assert_awaited_once()
    router._do_media_import.assert_awaited_once_with(message, "conv-1")
    assert "file-secret-key" not in caplog.text
    assert "img-secret-key" not in caplog.text
    assert "private-roadmap.pdf" not in caplog.text
    assert "type=file" in caplog.text
    assert "has_media=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_emit_inbound_event_rate_limit_log_omits_chat_identifier(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Rate limit logs should not expose channel chat identifiers."""
    router = ChannelMessageRouter()
    router._check_access_control = AsyncMock(return_value=None)
    router._check_rate_limit = MagicMock(return_value=False)
    router._broadcast_workspace_event = AsyncMock()
    message = _build_message(text="hello")
    message.chat_id = "secret-chat-id"
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._emit_inbound_event(message, "conv-1")

    router._broadcast_workspace_event.assert_not_awaited()
    assert "secret-chat-id" not in caplog.text
    assert "has_chat_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_emit_inbound_event_access_denied_log_omits_identifiers(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Access denied logs should not expose sender, chat, or denial details."""
    router = ChannelMessageRouter()
    router._check_access_control = AsyncMock(
        return_value="sender secret-sender-id not in allowlist"
    )
    router._check_rate_limit = MagicMock(return_value=True)
    router._broadcast_workspace_event = AsyncMock()
    message = _build_message(text="hello")
    message.chat_id = "secret-chat-id"
    message.sender = SenderInfo(id="secret-sender-id", name="Test User")
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._emit_inbound_event(message, "conv-1")

    router._broadcast_workspace_event.assert_not_awaited()
    assert "secret-chat-id" not in caplog.text
    assert "secret-sender-id" not in caplog.text
    assert "not in allowlist" not in caplog.text
    assert "has_sender_id=True" in caplog.text
    assert "has_chat_id=True" in caplog.text
    assert "has_denied_reason=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_check_access_control_error_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Access-control errors should not expose identifiers or exception details."""
    router = ChannelMessageRouter()
    router._load_channel_config = AsyncMock(side_effect=RuntimeError("secret-access-token"))
    message = _build_message(text="hello")
    message.chat_id = "secret-chat-id"
    message.sender = SenderInfo(id="secret-sender-id", name="Test User")
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    result = await router._check_access_control(message)

    assert result is None
    assert "secret-chat-id" not in caplog.text
    assert "secret-sender-id" not in caplog.text
    assert "secret-access-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_get_conversation_channel_config_id_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Conversation metadata fallback failures should not expose IDs or exception details."""
    router = ChannelMessageRouter()

    class _FailingSessionContext:
        async def __aenter__(self) -> object:
            raise RuntimeError("secret-metadata-token")

        async def __aexit__(self, exc_type: object, exc: object, tb: object) -> None:
            return None

    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.channel_message_router.with_session",
        return_value=_FailingSessionContext(),
    ):
        result = await router._get_conversation_channel_config_id("secret-conversation-id")

    assert result is None
    assert "secret-conversation-id" not in caplog.text
    assert "secret-metadata-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_process_media_if_needed_unavailable_log_omits_message_identifier(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Media import unavailable logs should not expose the domain message ID."""
    router = ChannelMessageRouter()
    router._ensure_media_import_service = AsyncMock()
    router._media_import_service = None
    message = Message(
        id="secret-domain-message-id",
        channel="feishu",
        chat_type=ChatType.P2P,
        chat_id="chat-1",
        sender=SenderInfo(id="sender-1", name="Test User"),
        content=MessageContent(
            type=MessageType.FILE,
            file_key="secret-file-key",
            file_name="private-roadmap.pdf",
        ),
        project_id="project-1",
    )
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._process_media_if_needed(message, "conv-1")

    router._ensure_media_import_service.assert_awaited_once()
    assert "secret-domain-message-id" not in caplog.text
    assert "secret-file-key" not in caplog.text
    assert "private-roadmap.pdf" not in caplog.text
    assert "has_domain_message_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_ensure_media_import_service_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Media import service initialization failures should not expose exception details."""
    router = ChannelMessageRouter()

    class _FailingSessionContext:
        async def __aenter__(self) -> object:
            raise RuntimeError("secret-media-init-token")

        async def __aexit__(self, exc_type: object, exc: object, tb: object) -> None:
            return None

    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.channel_message_router.with_session",
        return_value=_FailingSessionContext(),
    ):
        await router._ensure_media_import_service()

    assert router._media_import_service is None
    assert "secret-media-init-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_do_media_import_start_log_omits_message_identifier(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Media import start logs should not expose the domain message ID."""
    router = ChannelMessageRouter()
    router._handle_media_import_failure = AsyncMock()
    media_import_service = SimpleNamespace(import_media_to_workspace=AsyncMock(return_value=None))
    router._media_import_service = media_import_service
    message = Message(
        id="secret-domain-message-id",
        channel="feishu",
        chat_type=ChatType.P2P,
        chat_id="chat-1",
        sender=SenderInfo(id="sender-1", name="Test User"),
        content=MessageContent(
            type=MessageType.FILE,
            file_key="secret-file-key",
            file_name="private-roadmap.pdf",
        ),
        project_id="project-1",
    )
    session = MagicMock()
    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None
    mcp_adapter = SimpleNamespace()
    artifact_service = object()
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch.object(
            channel_message_router_module,
            "current_artifact_lifecycle_application_service_v2",
            return_value=SimpleNamespace(artifact=artifact_service),
        ),
        patch.object(
            channel_message_router_module,
            "current_process_generation_host_v2",
            return_value=object(),
        ),
        patch.object(
            channel_message_router_module,
            "pin_operation_context_v2",
            _noop_operation,
        ),
        patch.object(
            channel_message_router_module,
            "current_sandbox_application_services_v2",
            return_value=SimpleNamespace(adapter=mcp_adapter),
        ),
    ):
        await router._do_media_import(message, "conv-1")

    media_import_service.import_media_to_workspace.assert_awaited_once()
    assert (
        media_import_service.import_media_to_workspace.await_args.kwargs["artifact_service"]
        is artifact_service
    )
    router._handle_media_import_failure.assert_awaited_once_with(message)
    assert "secret-domain-message-id" not in caplog.text
    assert "secret-file-key" not in caplog.text
    assert "private-roadmap.pdf" not in caplog.text
    assert "has_domain_message_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_do_media_import_failure_omits_exception_text_from_log_and_reply(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Media import failures should not expose exception details in logs or replies."""
    router = ChannelMessageRouter()
    router._send_error_reply = AsyncMock()
    media_import_service = SimpleNamespace(
        import_media_to_workspace=AsyncMock(side_effect=RuntimeError("secret-import-token"))
    )
    router._media_import_service = media_import_service
    message = Message(
        id="secret-domain-message-id",
        channel="feishu",
        chat_type=ChatType.P2P,
        chat_id="chat-1",
        sender=SenderInfo(id="sender-1", name="Test User"),
        content=MessageContent(
            type=MessageType.FILE,
            file_key="secret-file-key",
            file_name="private-roadmap.pdf",
        ),
        project_id="project-1",
    )
    session = MagicMock()
    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None
    mcp_adapter = SimpleNamespace()
    artifact_service = object()
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch.object(
            channel_message_router_module,
            "current_artifact_lifecycle_application_service_v2",
            return_value=SimpleNamespace(artifact=artifact_service),
        ),
        patch.object(
            channel_message_router_module,
            "current_process_generation_host_v2",
            return_value=object(),
        ),
        patch.object(
            channel_message_router_module,
            "pin_operation_context_v2",
            _noop_operation,
        ),
        patch.object(
            channel_message_router_module,
            "current_sandbox_application_services_v2",
            return_value=SimpleNamespace(adapter=mcp_adapter),
        ),
    ):
        await router._do_media_import(message, "conv-1")

    router._send_error_reply.assert_awaited_once()
    error_reply = router._send_error_reply.await_args.args[1]
    assert "secret-import-token" not in caplog.text
    assert "secret-import-token" not in error_reply
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
def test_apply_sandbox_path_log_omits_sandbox_path_and_filename(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Import success logs should not echo workspace paths or file names."""
    router = ChannelMessageRouter()
    message = Message(
        channel="feishu",
        chat_type=ChatType.P2P,
        chat_id="chat-1",
        sender=SenderInfo(id="sender-1", name="Test User"),
        content=MessageContent(
            type=MessageType.FILE,
            file_name="private-roadmap.pdf",
        ),
        project_id="project-1",
    )
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    router._apply_sandbox_path(message, "/workspace/input/private-roadmap.pdf")

    assert message.content.sandbox_path == "/workspace/input/private-roadmap.pdf"
    assert "/workspace/input/private-roadmap.pdf" in (message.content.text or "")
    assert "/workspace/input/private-roadmap.pdf" not in caplog.text
    assert "private-roadmap.pdf" not in caplog.text
    assert "has_sandbox_path=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_handle_media_import_failure_log_omits_filename(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Import failure logs should keep diagnostics without echoing file names."""
    router = ChannelMessageRouter()
    router._send_error_reply = AsyncMock()
    message = Message(
        channel="feishu",
        chat_type=ChatType.P2P,
        chat_id="chat-1",
        sender=SenderInfo(id="sender-1", name="Test User"),
        content=MessageContent(
            type=MessageType.FILE,
            file_name="private-roadmap.pdf",
            size=42,
            mime_type="application/pdf",
        ),
        project_id="project-1",
    )
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._handle_media_import_failure(message)

    error_message = router._send_error_reply.await_args.kwargs["error_message"]
    assert "private-roadmap.pdf" in error_message
    assert "private-roadmap.pdf" not in caplog.text
    assert "type=file" in caplog.text
    assert "mime_type=application/pdf" in caplog.text


@pytest.mark.unit
def test_build_file_metadata_log_omits_filename_and_sandbox_path(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Agent file metadata logs should avoid names and sandbox paths."""
    router = ChannelMessageRouter()
    message = Message(
        channel="feishu",
        chat_type=ChatType.P2P,
        chat_id="chat-1",
        sender=SenderInfo(id="sender-1", name="Test User"),
        content=MessageContent(
            type=MessageType.FILE,
            file_name="private-roadmap.pdf",
            sandbox_path="/workspace/private-roadmap.pdf",
            size=42,
            mime_type="application/pdf",
        ),
        project_id="project-1",
    )
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    metadata = router._build_file_metadata(message)

    assert metadata == [
        {
            "filename": "private-roadmap.pdf",
            "sandbox_path": "/workspace/private-roadmap.pdf",
            "mime_type": "application/pdf",
            "size_bytes": 42,
        }
    ]
    assert "private-roadmap.pdf" not in caplog.text
    assert "/workspace/private-roadmap.pdf" not in caplog.text
    assert "has_filename=True" in caplog.text
    assert "has_sandbox_path=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_invoke_agent_streams_and_sends_final_response() -> None:
    """Router should invoke AgentService stream and forward complete response to channel."""
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    router._broadcast_workspace_event = AsyncMock()

    message = _build_message(
        text="What is the status?",
        raw_data={
            "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"},
            "event": {"sender": {"sender_type": "user"}},
        },
    )

    conversation = SimpleNamespace(
        id="conv-1",
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )

    session = MagicMock()
    session.get = AsyncMock(return_value=conversation)

    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    async def fake_stream_chat_v2(**_: dict):
        yield {"type": "text_delta", "data": {"delta": "partial "}}
        yield {"type": "complete", "data": {"content": "final answer"}}

    agent_service = MagicMock()
    agent_service.stream_chat_v2 = fake_stream_chat_v2

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch.object(
            channel_message_router_module,
            "current_agent_turn_service_v2",
            new=AsyncMock(return_value=agent_service),
        ) as resolve_turn_service,
    ):
        await router._invoke_agent(message, "conv-1")

    resolve_turn_service.assert_awaited_once_with()
    session_ctx.__aexit__.assert_awaited_once_with(None, None, None)
    # text_delta and complete are both broadcast to WebSocket for web UI rendering
    assert router._broadcast_workspace_event.await_count == 2
    router._send_response.assert_awaited_once_with(message, "conv-1", "final answer")


@pytest.mark.unit
async def test_channel_stream_closes_when_broadcast_fails() -> None:
    router = ChannelMessageRouter()
    router._broadcast_workspace_event = AsyncMock(side_effect=RuntimeError("broadcast failed"))
    router._get_streaming_adapter = Mock(return_value=None)
    closed = False

    class AgentService:
        async def stream_chat_v2(self, **_kwargs: object) -> AsyncIterator[dict[str, object]]:
            nonlocal closed
            try:
                yield {"type": "text_delta", "data": {"delta": "partial"}}
                yield {"type": "complete", "data": {"content": "late"}}
            finally:
                closed = True

    message = _build_message(text="hello")
    conversation = SimpleNamespace(
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )

    with pytest.raises(RuntimeError, match="broadcast failed"):
        await router._run_agent_stream_pinned(
            message=message,
            conversation_id="conv-1",
            conversation=conversation,
            agent_service=AgentService(),
        )

    assert closed is True


@pytest.mark.unit
async def test_invoke_agent_pins_channel_turn_with_persisted_identity_and_message_ids(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    router._broadcast_workspace_event = AsyncMock()
    message = _build_message(
        text="What is the status?",
        raw_data={
            "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"},
            "event": {"sender": {"sender_type": "user"}},
        },
    )
    conversation = SimpleNamespace(
        id="conv-1",
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )
    db_session = object()
    observed: dict[str, object] = {}

    class BindingRepository:
        async def resolve_binding(self, **_kwargs: object) -> None:
            operation = current_operation_context_v2()
            observed["routing_operation"] = operation
            observed["routing_distribution"] = operation.require(
                OPERATION_PLUGIN_DISTRIBUTION_SERVICE_V2
            )
            return None

    binding_repository = BindingRepository()

    class AgentService:
        async def stream_chat_v2(self, **kwargs: object):
            operation = current_operation_context_v2()
            observed["stream_operation"] = operation
            observed["operation_id"] = operation.operation_id
            observed["db"] = operation.require(OPERATION_DB_SESSION_SERVICE_V2)
            observed["identity"] = operation.require(OPERATION_IDENTITY_SERVICE_V2)
            observed["metadata"] = operation.require(OPERATION_METADATA_SERVICE_V2)
            observed["distribution"] = operation.require(OPERATION_PLUGIN_DISTRIBUTION_SERVICE_V2)
            observed["agent_id"] = kwargs["agent_id"]
            yield {"type": "complete", "data": {"content": "final answer"}}

    async def resolve_turn_service() -> AgentService:
        observed["resolver_operation"] = current_operation_context_v2()
        return AgentService()

    router._setup_agent_session = AsyncMock(return_value=conversation)
    monkeypatch.setattr(
        channel_message_router_module,
        "with_session",
        lambda: _test_session(db_session),
    )
    monkeypatch.setattr(
        channel_message_router_module,
        "current_agent_turn_service_v2",
        resolve_turn_service,
    )
    monkeypatch.setattr(
        router,
        "_resolve_channel_agent_id_v2",
        _REAL_RESOLVE_CHANNEL_AGENT_ID_V2.__get__(router, ChannelMessageRouter),
    )
    monkeypatch.setattr(
        channel_message_router_module,
        "pin_agent_turn_operation_v2",
        real_pin_agent_turn_operation_v2,
    )
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    with (
        patch(
            "plugins.business.agent.backend.builtin.agent_routing._build_binding_repository_v2",
            return_value=binding_repository,
        ),
        patch(
            "plugins.business.agent.backend.builtin.agent_persisted_definition._build_agent_registry_v2"
        ) as build_persisted_registry,
    ):
        await host.bootstrap(
            profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
            manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
            generation=1,
            version=1,
            nonce="channel-agent-turn",
        )
    install_process_generation_host_v2(host)

    try:
        await router._invoke_agent(message, "conv-1")

        assert observed["operation_id"] == "channel-turn:msg-1"
        assert observed["routing_operation"] is observed["stream_operation"]
        assert observed["resolver_operation"] is observed["stream_operation"]
        assert observed["db"] is db_session
        assert observed["agent_id"] == BUILTIN_SISYPHUS_ID
        assert observed["identity"] == {
            "tenant_id": "tenant-1",
            "user_id": "user-1",
            "project_id": "project-1",
        }
        assert observed["metadata"] == {
            "kind": "agent-turn",
            "channel": "feishu",
            "conversation_id": "conv-1",
            "message_id": message.id,
            "channel_message_id": "msg-1",
        }
        distribution = observed["distribution"]
        assert isinstance(distribution, dict)
        assert distribution["descriptor"]["generation"] == 1
        assert observed["routing_distribution"] == distribution
        build_persisted_registry.assert_not_called()
        router._send_response.assert_awaited_once_with(
            message,
            "conv-1",
            "final answer",
        )
    finally:
        clear_process_generation_host_v2(host)
        await host.close()


@pytest.mark.unit
async def test_invoke_agent_routing_failure_never_starts_stream_or_default_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    router = ChannelMessageRouter()
    message = _build_message(text="hello")
    conversation = SimpleNamespace(
        id="conv-1",
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )
    agent_service = SimpleNamespace(stream_chat_v2=Mock())
    db_session = object()
    router._setup_agent_session = AsyncMock(return_value=conversation)
    monkeypatch.setattr(
        channel_message_router_module,
        "with_session",
        lambda: _test_session(db_session),
    )
    resolve_turn_service = AsyncMock(return_value=agent_service)
    monkeypatch.setattr(
        channel_message_router_module,
        "current_agent_turn_service_v2",
        resolve_turn_service,
    )
    routing = AsyncMock(
        side_effect=RuntimeV2Error(
            "agent_route_definition_not_found",
            "the explicit Profile default is unavailable",
        )
    )
    monkeypatch.setattr(router, "_resolve_channel_agent_id_v2", routing)

    await router._invoke_agent(message, "conv-1")

    routing.assert_awaited_once_with(message, conversation)
    resolve_turn_service.assert_not_awaited()
    agent_service.stream_chat_v2.assert_not_called()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_invoke_agent_error_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Agent invocation errors should log error type without exception details."""
    router = ChannelMessageRouter()
    router._setup_agent_session = AsyncMock(side_effect=RuntimeError("secret-agent-token"))
    message = _build_message(text="hello")
    db_session = object()
    monkeypatch.setattr(
        channel_message_router_module,
        "with_session",
        lambda: _test_session(db_session),
    )
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._invoke_agent(message, "conv-1")

    assert "secret-agent-token" not in caplog.text
    assert "RuntimeError" in caplog.text
    router._setup_agent_session.assert_awaited_once_with(message, "conv-1", db_session)


@pytest.mark.unit
@pytest.mark.asyncio
async def test_setup_agent_session_missing_conversation_log_omits_id(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Missing conversation logs should not expose conversation identifiers."""
    router = ChannelMessageRouter()
    message = _build_message(text="hello")
    session = MagicMock()
    session.get = AsyncMock(return_value=None)
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    result = await router._setup_agent_session(
        message,
        "secret-conversation-id",
        session,
    )

    assert result is None
    session.get.assert_awaited_once()
    assert "secret-conversation-id" not in caplog.text
    assert "has_conversation_id=True" in caplog.text


@pytest.mark.unit
async def test_invoke_agent_closes_session_when_conversation_is_missing() -> None:
    router = ChannelMessageRouter()
    message = _build_message(text="hello")
    session = MagicMock()
    session.get = AsyncMock(return_value=None)
    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    with patch(
        "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
        return_value=session_ctx,
    ):
        await router._invoke_agent(message, "missing-conversation")

    session_ctx.__aexit__.assert_awaited_once_with(None, None, None)


@pytest.mark.unit
async def test_invoke_agent_closes_session_when_v2_turn_service_fails() -> None:
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    message = _build_message(text="hello")
    conversation = SimpleNamespace(
        id="conv-1",
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )
    session = MagicMock()
    session.get = AsyncMock(return_value=conversation)
    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None
    resolve_turn_service = AsyncMock(
        side_effect=RuntimeV2Error(
            "missing_service_provider",
            "channel turn service is unavailable",
        )
    )

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch.object(
            channel_message_router_module,
            "current_agent_turn_service_v2",
            resolve_turn_service,
        ),
    ):
        await router._invoke_agent(message, "conv-1")

    resolve_turn_service.assert_awaited_once_with()
    router._send_response.assert_not_awaited()
    session_ctx.__aexit__.assert_awaited_once()
    exit_args = session_ctx.__aexit__.await_args.args
    assert exit_args[0] is RuntimeV2Error
    assert isinstance(exit_args[1], RuntimeV2Error)
    assert exit_args[1].code == "missing_service_provider"


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_final_response_logs_agent_errors_without_details(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Agent error logs should keep delivery state without echoing error details."""
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    router._send_error_feedback = AsyncMock()
    router._record_streaming_outbox = AsyncMock()
    message = _build_message(
        text="hi",
        raw_data={"_routing": {"channel_message_id": "msg-1"}},
    )
    error_message = (
        "Tool failed while reading private-roadmap.pdf from /workspace/input/private-roadmap.pdf"
    )
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._send_final_response(
        message=message,
        conversation_id="conv-1",
        response="partial answer",
        card_msg_id=None,
        error_message=error_message,
    )

    router._send_response.assert_awaited_once_with(message, "conv-1", "partial answer")
    router._send_error_feedback.assert_not_awaited()
    assert "Tool failed" not in caplog.text
    assert "private-roadmap.pdf" not in caplog.text
    assert "/workspace/input/private-roadmap.pdf" not in caplog.text
    assert "has_error_message=True" in caplog.text
    assert "has_response=True" in caplog.text

    caplog.clear()

    await router._send_final_response(
        message=message,
        conversation_id="conv-1",
        response="streamed answer",
        card_msg_id="card-1",
        error_message=error_message,
    )

    router._record_streaming_outbox.assert_awaited_once_with(
        message,
        "conv-1",
        "streamed answer",
        "card-1",
    )
    assert "Tool failed" not in caplog.text
    assert "private-roadmap.pdf" not in caplog.text
    assert "/workspace/input/private-roadmap.pdf" not in caplog.text
    assert "has_error_message=True" in caplog.text
    assert "has_response=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_final_response_empty_log_omits_conversation_identifier(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Empty response logs should not expose conversation identifiers."""
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    router._send_error_feedback = AsyncMock()
    message = _build_message(text="hi")
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._send_final_response(
        message=message,
        conversation_id="secret-conversation-id",
        response="   ",
        card_msg_id=None,
        error_message=None,
    )

    router._send_response.assert_not_awaited()
    router._send_error_feedback.assert_awaited_once_with(
        message,
        "secret-conversation-id",
    )
    assert "secret-conversation-id" not in caplog.text
    assert "has_conversation_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_await_card_updater_error_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Card updater failures should log error type without exception details."""
    router = ChannelMessageRouter()

    async def failing_task() -> None:
        raise RuntimeError("secret-card-token")

    task = asyncio.create_task(failing_task())
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._await_card_updater(task)

    assert "secret-card-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_invoke_agent_sends_response_text_on_no_progress_error() -> None:
    """When agent errors with 'no-progress' but has accumulated text, send that text."""
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    router._send_error_feedback = AsyncMock()
    router._broadcast_workspace_event = AsyncMock()

    message = _build_message(
        text="hi",
        raw_data={
            "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"},
            "event": {"sender": {"sender_type": "user"}},
        },
    )

    conversation = SimpleNamespace(
        id="conv-1",
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )

    session = MagicMock()
    session.get = AsyncMock(return_value=conversation)

    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    async def fake_stream(**_):
        yield {"type": "text_delta", "data": {"delta": "Hello! How can I help?"}}
        yield {"type": "text_end", "data": {"full_text": "Hello! How can I help?"}}
        yield {"type": "error", "data": {"message": "Goal not achieved after 3 no-progress turns."}}

    agent_service = MagicMock()
    agent_service.stream_chat_v2 = fake_stream

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch.object(
            channel_message_router_module,
            "current_agent_turn_service_v2",
            new=AsyncMock(return_value=agent_service),
        ) as resolve_turn_service,
    ):
        await router._invoke_agent(message, "conv-1")

    resolve_turn_service.assert_awaited_once_with()
    session_ctx.__aexit__.assert_awaited_once_with(None, None, None)
    # Should send the accumulated response, NOT the generic error feedback
    router._send_response.assert_awaited_once_with(message, "conv-1", "Hello! How can I help?")
    router._send_error_feedback.assert_not_awaited()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_invoke_agent_streams_via_card_when_adapter_supports_it() -> None:
    """Background card updater sends initial card and patches with content."""
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    router._send_error_feedback = AsyncMock()
    router._broadcast_workspace_event = AsyncMock()
    router._record_streaming_outbox = AsyncMock()

    fake_adapter = MagicMock(spec=["send_streaming_card", "patch_card", "_build_streaming_card"])
    fake_adapter.send_streaming_card = AsyncMock(return_value="om_stream_1")
    fake_adapter.patch_card = AsyncMock(return_value=True)
    fake_adapter._build_streaming_card = MagicMock(return_value='{"elements":[]}')

    message = _build_message(
        text="Tell me a story",
        raw_data={
            "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"},
            "event": {"sender": {"sender_type": "user"}},
        },
    )

    conversation = SimpleNamespace(
        id="conv-1",
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )

    session = MagicMock()
    session.get = AsyncMock(return_value=conversation)
    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    async def fake_stream(**_):
        yield {"type": "text_delta", "data": {"delta": "Once "}}
        yield {"type": "text_delta", "data": {"delta": "upon a time"}}
        yield {"type": "complete", "data": {"content": "Once upon a time"}}

    agent_service = MagicMock()
    agent_service.stream_chat_v2 = fake_stream

    # Return an adapter that supports legacy streaming but NOT CardKit
    router._get_streaming_adapter = MagicMock(return_value=fake_adapter)

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch.object(
            channel_message_router_module,
            "current_agent_turn_service_v2",
            new=AsyncMock(return_value=agent_service),
        ) as resolve_turn_service,
    ):
        await router._invoke_agent(message, "conv-1")

    resolve_turn_service.assert_awaited_once_with()
    session_ctx.__aexit__.assert_awaited_once_with(None, None, None)
    # Background task sent initial streaming card
    fake_adapter.send_streaming_card.assert_awaited_once()
    # Streaming path handled response -- _send_response NOT called
    router._send_response.assert_not_awaited()
    router._record_streaming_outbox.assert_awaited_once()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_invoke_agent_falls_back_when_initial_card_fails() -> None:
    """When send_streaming_card returns None, falls through to _send_response."""
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    router._send_error_feedback = AsyncMock()
    router._broadcast_workspace_event = AsyncMock()
    router._record_streaming_outbox = AsyncMock()

    fake_adapter = MagicMock(spec=["send_streaming_card", "patch_card", "_build_streaming_card"])
    fake_adapter.send_streaming_card = AsyncMock(return_value=None)  # card send fails
    fake_adapter.patch_card = AsyncMock(return_value=True)
    fake_adapter._build_streaming_card = MagicMock(return_value='{"elements":[]}')

    message = _build_message(
        text="hello",
        raw_data={
            "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"},
            "event": {"sender": {"sender_type": "user"}},
        },
    )

    conversation = SimpleNamespace(
        id="conv-1",
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )

    session = MagicMock()
    session.get = AsyncMock(return_value=conversation)
    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    async def fake_stream(**_):
        yield {"type": "text_delta", "data": {"delta": "Hello world"}}
        yield {"type": "complete", "data": {"content": "Hello world"}}

    agent_service = MagicMock()
    agent_service.stream_chat_v2 = fake_stream

    router._get_streaming_adapter = MagicMock(return_value=fake_adapter)

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch.object(
            channel_message_router_module,
            "current_agent_turn_service_v2",
            new=AsyncMock(return_value=agent_service),
        ) as resolve_turn_service,
    ):
        await router._invoke_agent(message, "conv-1")

    resolve_turn_service.assert_awaited_once_with()
    session_ctx.__aexit__.assert_awaited_once_with(None, None, None)
    # Initial card failed (_card_msg_id=None) -> falls through to regular send
    router._send_response.assert_awaited_once_with(message, "conv-1", "Hello world")
    router._record_streaming_outbox.assert_not_awaited()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_initial_streaming_card_log_omits_message_id(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Initial streaming card success logs should not expose channel message IDs."""
    router = ChannelMessageRouter()
    adapter = SimpleNamespace(send_streaming_card=AsyncMock(return_value="secret-stream-msg-id"))
    message = _build_message(
        text="hello",
        raw_data={"_routing": {"channel_message_id": "reply-msg-1"}},
    )
    caplog.set_level(
        logging.DEBUG,
        logger="src.application.services.channels.channel_message_router",
    )

    result = await router._send_initial_streaming_card(adapter, message)

    assert result == "secret-stream-msg-id"
    assert "secret-stream-msg-id" not in caplog.text
    assert "has_message_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_initial_streaming_card_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Initial streaming card failures should not expose exception details."""
    router = ChannelMessageRouter()
    adapter = SimpleNamespace(
        send_streaming_card=AsyncMock(side_effect=RuntimeError("secret-card-token"))
    )
    message = _build_message(text="hello")
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    result = await router._send_initial_streaming_card(adapter, message)

    assert result is None
    assert "secret-card-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_patch_streaming_card_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Streaming card patch failures should not expose message IDs or exception details."""
    router = ChannelMessageRouter()
    adapter = SimpleNamespace(
        _build_streaming_card=MagicMock(side_effect=RuntimeError("secret-patch-token")),
    )
    caplog.set_level(
        logging.DEBUG,
        logger="src.application.services.channels.channel_message_router",
    )

    result = await router._patch_streaming_card(adapter, "secret-stream-msg-id", "hello")

    assert result is False
    assert "secret-stream-msg-id" not in caplog.text
    assert "secret-patch-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_run_cardkit_updater_start_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """CardKit start failures should not expose chat IDs or exception details."""
    router = ChannelMessageRouter()
    router._run_legacy_card_updater = AsyncMock()
    message = _build_message(text="hello")
    message.chat_id = "secret-chat-id"
    stream_state = SimpleNamespace(stream_done=True)
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.adapters.secondary.channels.channel_plugin_loader.load_channel_module",
        side_effect=RuntimeError("secret-cardkit-token"),
    ):
        await router._run_cardkit_updater(
            message,
            "secret-conversation-id",
            SimpleNamespace(),
            stream_state,
            reply_to="secret-reply-id",
        )

    router._run_legacy_card_updater.assert_awaited_once()
    assert "secret-chat-id" not in caplog.text
    assert "secret-conversation-id" not in caplog.text
    assert "secret-reply-id" not in caplog.text
    assert "secret-cardkit-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_invoke_agent_uses_cardkit_streaming_when_available() -> None:
    """When adapter supports CardKit, the CardKit streaming path is used."""
    router = ChannelMessageRouter()
    router._send_response = AsyncMock()
    router._send_error_feedback = AsyncMock()
    router._broadcast_workspace_event = AsyncMock()
    router._record_streaming_outbox = AsyncMock()

    # Adapter that supports CardKit
    fake_adapter = MagicMock(
        spec=[
            "create_card_entity",
            "update_card_settings",
            "stream_text_content",
            "send_card_entity_message",
        ]
    )
    fake_adapter.create_card_entity = AsyncMock(return_value="card_999")
    fake_adapter.update_card_settings = AsyncMock(return_value=True)
    fake_adapter.send_card_entity_message = AsyncMock(return_value="msg_999")
    fake_adapter.stream_text_content = AsyncMock(return_value=True)

    message = _build_message(
        text="Hello CardKit",
        raw_data={
            "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"},
            "event": {"sender": {"sender_type": "user"}},
        },
    )

    conversation = SimpleNamespace(
        id="conv-1",
        project_id="project-1",
        user_id="user-1",
        tenant_id="tenant-1",
    )

    session = MagicMock()
    session.get = AsyncMock(return_value=conversation)
    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    async def fake_stream(**_):
        yield {"type": "text_delta", "data": {"delta": "Answer "}}
        yield {"type": "text_delta", "data": {"delta": "here"}}
        yield {"type": "complete", "data": {"content": "Answer here"}}

    agent_service = MagicMock()
    agent_service.stream_chat_v2 = fake_stream

    router._get_streaming_adapter = MagicMock(return_value=fake_adapter)

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch.object(
            channel_message_router_module,
            "current_agent_turn_service_v2",
            new=AsyncMock(return_value=agent_service),
        ) as resolve_turn_service,
    ):
        await router._invoke_agent(message, "conv-1")

    resolve_turn_service.assert_awaited_once_with()
    session_ctx.__aexit__.assert_awaited_once_with(None, None, None)
    # CardKit flow: card entity was created, settings were updated, card was sent
    fake_adapter.create_card_entity.assert_awaited_once()
    fake_adapter.update_card_settings.assert_awaited()  # enable + disable
    fake_adapter.send_card_entity_message.assert_awaited_once()
    # Streaming path handled response -- _send_response NOT called
    router._send_response.assert_not_awaited()
    router._record_streaming_outbox.assert_awaited_once()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_response_marks_outbox_failed_when_connection_missing(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Router should persist failed outbox state if channel connection is unavailable."""
    router = ChannelMessageRouter()
    router._create_outbox_record = AsyncMock(return_value="outbox-1")
    router._mark_outbox_failed = AsyncMock()

    message = _build_message(
        text="hello",
        raw_data={
            "_routing": {
                "channel_config_id": "secret-config-id",
                "channel_message_id": "msg-1",
            }
        },
    )
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    channel_manager = SimpleNamespace(connections={})
    with patch(
        "src.infrastructure.plugins.v2.channel_runtime.current_channel_runtime_v2",
        return_value=channel_manager,
    ):
        await router._send_response(message, "conv-1", "reply")

    router._mark_outbox_failed.assert_awaited_once_with("outbox-1", "no active connection")
    assert "secret-config-id" not in caplog.text
    assert "has_channel_config_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_response_marks_outbox_failed_when_manager_missing() -> None:
    """Router should mark outbox failed when channel manager is unavailable."""
    router = ChannelMessageRouter()
    router._create_outbox_record = AsyncMock(return_value="outbox-1")
    router._mark_outbox_failed = AsyncMock()

    message = _build_message(
        text="hello",
        raw_data={"_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"}},
    )

    with patch(
        "src.infrastructure.plugins.v2.channel_runtime.current_channel_runtime_v2",
        return_value=UnavailableChannelRuntimeServiceV2(),
    ):
        await router._send_response(message, "conv-1", "reply")

    router._mark_outbox_failed.assert_awaited_once_with(
        "outbox-1",
        "channel runtime manager is not installed on this data plane",
    )


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_response_success_log_omits_identifiers(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Successful response logs should not expose chat or channel message IDs."""
    router = ChannelMessageRouter()
    router._create_outbox_record = AsyncMock(return_value="outbox-1")
    router._mark_outbox_sent = AsyncMock()
    router._store_outbound_message_history = AsyncMock()
    router._smart_send = AsyncMock(return_value="secret-sent-msg-id")
    message = _build_message(
        text="hello",
        raw_data={
            "_routing": {
                "channel_config_id": "secret-config-id",
                "channel_message_id": "secret-inbound-msg-id",
            }
        },
    )
    message.chat_id = "secret-chat-id"
    channel_manager = SimpleNamespace(
        connections={
            "secret-config-id": SimpleNamespace(adapter=object(), config_id="secret-config-id")
        }
    )
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.plugins.v2.channel_runtime.current_channel_runtime_v2",
        return_value=channel_manager,
    ):
        await router._send_response(message, "secret-conversation-id", "private response body")

    assert "secret-chat-id" not in caplog.text
    assert "secret-sent-msg-id" not in caplog.text
    assert "private response body" not in caplog.text
    assert "has_chat_id=True" in caplog.text
    assert "has_message_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_response_error_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Response send errors should not expose IDs, response text, or exception details."""
    router = ChannelMessageRouter()
    router._create_outbox_record = AsyncMock(return_value="outbox-1")
    router._mark_outbox_failed = AsyncMock()
    router._smart_send = AsyncMock(side_effect=RuntimeError("secret-send-token"))
    message = _build_message(
        text="hello",
        raw_data={
            "_routing": {
                "channel_config_id": "secret-config-id",
                "channel_message_id": "secret-inbound-msg-id",
            }
        },
    )
    message.chat_id = "secret-chat-id"
    channel_manager = SimpleNamespace(
        connections={
            "secret-config-id": SimpleNamespace(adapter=object(), config_id="secret-config-id")
        }
    )
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.infrastructure.plugins.v2.channel_runtime.current_channel_runtime_v2",
        return_value=channel_manager,
    ):
        await router._send_response(message, "secret-conversation-id", "private response body")

    assert "secret-chat-id" not in caplog.text
    assert "secret-conversation-id" not in caplog.text
    assert "private response body" not in caplog.text
    assert "secret-send-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("method_name", "args", "secret"),
    [
        ("_mark_outbox_sent", ("secret-outbox-id", "secret-message-id"), "secret-sent-token"),
        (
            "_mark_outbox_failed",
            ("secret-outbox-id", "private failure reason"),
            "secret-failed-token",
        ),
    ],
)
async def test_mark_outbox_status_failure_logs_omit_exception_text(
    caplog: pytest.LogCaptureFixture,
    method_name: str,
    args: tuple[str, ...],
    secret: str,
) -> None:
    """Outbox status persistence failures should not expose IDs or exception details."""
    router = ChannelMessageRouter()

    class _FailingSessionContext:
        async def __aenter__(self) -> object:
            raise RuntimeError(secret)

        async def __aexit__(self, exc_type: object, exc: object, tb: object) -> None:
            return None

    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.channel_message_router.with_session",
        return_value=_FailingSessionContext(),
    ):
        await getattr(router, method_name)(*args)

    for arg in args:
        assert arg not in caplog.text
    assert secret not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("method_name", "args", "secret"),
    [
        (
            "_record_streaming_outbox",
            (
                "secret-conversation-id",
                "private response body",
                "secret-stream-msg-id",
            ),
            "secret-record-token",
        ),
        (
            "_store_outbound_message_history",
            (
                "secret-conversation-id",
                "private response body",
                "secret-config-id",
                "secret-outbound-msg-id",
            ),
            "secret-history-token",
        ),
        (
            "_create_outbox_record",
            (
                "secret-conversation-id",
                "secret-config-id",
                "private response body",
                "secret-reply-msg-id",
            ),
            "secret-create-token",
        ),
    ],
)
async def test_outbox_persistence_failure_logs_omit_exception_text(
    caplog: pytest.LogCaptureFixture,
    method_name: str,
    args: tuple[str, ...],
    secret: str,
) -> None:
    """Outbox persistence failures should not expose IDs, response text, or exception details."""
    router = ChannelMessageRouter()
    message = _build_message(
        text="hello",
        raw_data={"_routing": {"channel_config_id": "secret-config-id"}},
    )

    class _FailingSessionContext:
        async def __aenter__(self) -> object:
            raise RuntimeError(secret)

        async def __aexit__(self, exc_type: object, exc: object, tb: object) -> None:
            return None

    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.channel_message_router.with_session",
        return_value=_FailingSessionContext(),
    ):
        await getattr(router, method_name)(message, *args)

    for arg in args:
        assert arg not in caplog.text
    assert "secret-config-id" not in caplog.text
    assert secret not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_track_push_outbox_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Push outbox tracking failures should not expose IDs, content, or exception details."""
    router = ChannelMessageRouter()

    class _FailingSessionContext:
        async def __aenter__(self) -> object:
            raise RuntimeError("secret-push-token")

        async def __aexit__(self, exc_type: object, exc: object, tb: object) -> None:
            return None

    caplog.set_level(
        logging.DEBUG,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.channel_message_router.with_session",
        return_value=_FailingSessionContext(),
    ):
        await router._track_push_outbox(
            conversation_id="secret-conversation-id",
            channel_config_id="secret-config-id",
            chat_id="secret-chat-id",
            content="private push body",
            content_type="text",
        )

    assert "secret-conversation-id" not in caplog.text
    assert "secret-config-id" not in caplog.text
    assert "secret-chat-id" not in caplog.text
    assert "private push body" not in caplog.text
    assert "secret-push-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_record_streaming_outbox_success_log_omits_identifiers(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Streaming outbox success logs should not expose chat or channel message IDs."""
    router = ChannelMessageRouter()
    router._create_outbox_record = AsyncMock(return_value="secret-outbox-id")
    router._mark_outbox_sent = AsyncMock()
    router._store_outbound_message_history = AsyncMock()
    message = _build_message(
        text="hello",
        raw_data={"_routing": {"channel_config_id": "secret-config-id"}},
    )
    message.chat_id = "secret-chat-id"
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._record_streaming_outbox(
        message=message,
        conversation_id="secret-conversation-id",
        response_text="private response body",
        streaming_msg_id="secret-stream-msg-id",
    )

    assert "secret-chat-id" not in caplog.text
    assert "secret-stream-msg-id" not in caplog.text
    assert "private response body" not in caplog.text
    assert "has_chat_id=True" in caplog.text
    assert "has_message_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_load_channel_config_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Channel config load failures should not expose config IDs or exception details."""
    router = ChannelMessageRouter()
    message = _build_message(
        text="hello",
        raw_data={"_routing": {"channel_config_id": "secret-config-id"}},
    )

    class _FailingSessionContext:
        async def __aenter__(self) -> object:
            raise RuntimeError("secret-load-token")

        async def __aexit__(self, exc_type: object, exc: object, tb: object) -> None:
            return None

    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.channel_message_router.with_session",
        return_value=_FailingSessionContext(),
    ):
        result = await router._load_channel_config(message)

    assert result is None
    assert "secret-config-id" not in caplog.text
    assert "secret-load-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_error_feedback_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Error feedback failure logs should not expose conversation IDs or exception details."""
    router = ChannelMessageRouter()
    router._send_response = AsyncMock(side_effect=RuntimeError("secret-feedback-token"))
    message = _build_message(text="hello")
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    await router._send_error_feedback(message, "secret-conversation-id")

    assert "secret-conversation-id" not in caplog.text
    assert "secret-feedback-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_resolve_channel_config_id_error_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Config ID resolution errors should not expose raw payload exception details."""
    router = ChannelMessageRouter()

    class _ExplodingRawData(dict):
        def __init__(self) -> None:
            super().__init__({"event": {}})

        def get(self, key: object, default: object = None) -> object:
            raise RuntimeError("secret-resolve-token")

    message = _build_message(text="hello")
    message.raw_data = _ExplodingRawData()
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    result = await router._resolve_channel_config_id_from_message(message)

    assert result is None
    assert "secret-resolve-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_broadcast_workspace_event_sanitizes_payload() -> None:
    """Workspace broadcast payload should be JSON-safe."""
    router = ChannelMessageRouter()

    class _SenderId:
        def __init__(self, open_id: str) -> None:
            self.open_id = open_id

    manager = SimpleNamespace(broadcast_to_conversation=AsyncMock(return_value=1))
    with patch(
        "src.infrastructure.adapters.primary.web.websocket.connection_manager.get_connection_manager",
        return_value=manager,
    ):
        await router._broadcast_workspace_event(
            conversation_id="conv-1",
            event_type="text_delta",
            event_data={"sender_id": _SenderId("ou_123")},
            raw_event={},
        )

    sent_event = manager.broadcast_to_conversation.await_args.args[1]
    assert sent_event["data"]["sender_id"]["open_id"] == "ou_123"


@pytest.mark.unit
@pytest.mark.asyncio
async def test_broadcast_workspace_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Workspace broadcast failures should not expose event names or exception details."""
    router = ChannelMessageRouter()
    manager = SimpleNamespace(
        broadcast_to_conversation=AsyncMock(side_effect=RuntimeError("secret-broadcast-token"))
    )
    bridge = SimpleNamespace(on_agent_event=AsyncMock())
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with (
        patch(
            "src.infrastructure.adapters.primary.web.websocket.connection_manager.get_connection_manager",
            return_value=manager,
        ),
        patch(
            "src.application.services.channels.event_bridge.get_channel_event_bridge",
            return_value=bridge,
        ),
    ):
        await router._broadcast_workspace_event(
            conversation_id="secret-conversation-id",
            event_type="secret-event-type",
            event_data={"ok": True},
            raw_event={},
        )

    assert "secret-conversation-id" not in caplog.text
    assert "secret-event-type" not in caplog.text
    assert "secret-broadcast-token" not in caplog.text
    assert "has_event_type=True" in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_channel_bridge_forward_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Channel bridge forwarding failures should not expose IDs or exception details."""
    router = ChannelMessageRouter()
    manager = SimpleNamespace(broadcast_to_conversation=AsyncMock(return_value=1))
    bridge = SimpleNamespace(
        on_agent_event=AsyncMock(side_effect=RuntimeError("secret-bridge-token"))
    )
    caplog.set_level(
        logging.DEBUG,
        logger="src.application.services.channels.channel_message_router",
    )

    with (
        patch(
            "src.infrastructure.adapters.primary.web.websocket.connection_manager.get_connection_manager",
            return_value=manager,
        ),
        patch(
            "src.application.services.channels.event_bridge.get_channel_event_bridge",
            return_value=bridge,
        ),
    ):
        await router._broadcast_workspace_event(
            conversation_id="secret-conversation-id",
            event_type="text_delta",
            event_data={"ok": True},
            raw_event={},
        )

    assert "secret-conversation-id" not in caplog.text
    assert "secret-bridge-token" not in caplog.text
    assert "RuntimeError" in caplog.text


@pytest.mark.unit
def test_to_json_safe_converts_sdk_objects_to_dicts() -> None:
    """Router should sanitize SDK objects before JSON persistence."""
    router = ChannelMessageRouter()

    class _UserId:
        def __init__(self, open_id: str) -> None:
            self.open_id = open_id

    payload = {
        "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"},
        "event": {"sender": {"sender_id": _UserId("ou_x"), "sender_type": "user"}},
    }
    safe_payload = router._to_json_safe(payload)

    assert safe_payload["event"]["sender"]["sender_id"]["open_id"] == "ou_x"
    json.dumps(safe_payload, allow_nan=False)


@pytest.mark.unit
def test_to_json_safe_sanitizes_non_finite_floats() -> None:
    """Router should sanitize non-finite floats for strict JSON safety."""
    router = ChannelMessageRouter()
    safe_payload = router._to_json_safe({"nan": float("nan"), "inf": float("inf"), "ok": 1.25})

    assert safe_payload["nan"] is None
    assert safe_payload["inf"] is None
    assert safe_payload["ok"] == 1.25
    json.dumps(safe_payload, allow_nan=False)


@pytest.mark.unit
@pytest.mark.asyncio
async def test_store_message_history_sanitizes_non_serializable_raw_data() -> None:
    """Storing history should sanitize raw_data to avoid JSON serialization errors."""
    router = ChannelMessageRouter()
    router._resolve_channel_config_id = AsyncMock(return_value="cfg-1")

    class _UserId:
        def __init__(self, open_id: str) -> None:
            self.open_id = open_id

    message = _build_message(
        text="hello",
        raw_data={
            "_routing": {"channel_config_id": "cfg-1", "channel_message_id": "msg-1"},
            "event": {"sender": {"sender_id": _UserId("ou_x"), "sender_type": "user"}},
        },
    )

    mock_dedupe_result = MagicMock()
    mock_dedupe_result.scalar_one_or_none.return_value = None
    session = MagicMock()
    session.execute = AsyncMock(return_value=mock_dedupe_result)
    session.commit = AsyncMock()

    session_ctx = AsyncMock()
    session_ctx.__aenter__.return_value = session
    session_ctx.__aexit__.return_value = None

    mock_repo = MagicMock()
    mock_repo.create = AsyncMock()

    with (
        patch(
            "src.infrastructure.adapters.secondary.persistence.database.async_session_factory",
            return_value=session_ctx,
        ),
        patch(
            "src.infrastructure.adapters.secondary.persistence.channel_repository.ChannelMessageRepository",
            return_value=mock_repo,
        ),
    ):
        await router._store_message_history(message, "conv-1")

    saved_message = mock_repo.create.await_args.args[0]
    assert saved_message.raw_data["event"]["sender"]["sender_id"]["open_id"] == "ou_x"
    json.dumps(saved_message.raw_data, allow_nan=False)


# ------------------------------------------------------------------
# send_to_channel tests
# ------------------------------------------------------------------


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_to_channel_text_success(caplog: pytest.LogCaptureFixture):
    """send_to_channel dispatches text to the adapter."""
    router = ChannelMessageRouter()
    mock_adapter = AsyncMock()
    mock_adapter.send_text = AsyncMock(return_value="msg-1")

    mock_binding = SimpleNamespace(channel_config_id="cfg-1", chat_id="secret-chat-id")
    mock_bridge = MagicMock()
    mock_bridge._lookup_binding = AsyncMock(return_value=mock_binding)
    mock_bridge._get_adapter = MagicMock(return_value=mock_adapter)
    caplog.set_level(
        logging.INFO,
        logger="src.application.services.channels.channel_message_router",
    )

    with (
        patch(
            "src.application.services.channels.event_bridge.get_channel_event_bridge",
            return_value=mock_bridge,
        ),
        patch.object(router, "_track_push_outbox", new_callable=AsyncMock),
    ):
        result = await router.send_to_channel("secret-conversation-id", "Hello from agent")

    assert result is True
    mock_adapter.send_text.assert_awaited_once_with("secret-chat-id", "Hello from agent")
    assert "secret-chat-id" not in caplog.text
    assert "secret-conversation-id" not in caplog.text
    assert "Push message sent" in caplog.text
    assert "content_type=text" in caplog.text
    assert "has_chat_id=True" in caplog.text
    assert "has_conversation_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_to_channel_markdown():
    """send_to_channel dispatches markdown card."""
    router = ChannelMessageRouter()
    mock_adapter = AsyncMock()
    mock_adapter.send_markdown_card = AsyncMock(return_value="msg-2")

    mock_binding = SimpleNamespace(channel_config_id="cfg-1", chat_id="chat-42")
    mock_bridge = MagicMock()
    mock_bridge._lookup_binding = AsyncMock(return_value=mock_binding)
    mock_bridge._get_adapter = MagicMock(return_value=mock_adapter)

    with (
        patch(
            "src.application.services.channels.event_bridge.get_channel_event_bridge",
            return_value=mock_bridge,
        ),
        patch.object(router, "_track_push_outbox", new_callable=AsyncMock),
    ):
        result = await router.send_to_channel("conv-1", "# Title\nBody", content_type="markdown")

    assert result is True
    mock_adapter.send_markdown_card.assert_awaited_once_with("chat-42", "# Title\nBody")


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_to_channel_card():
    """send_to_channel dispatches card JSON."""
    router = ChannelMessageRouter()
    mock_adapter = AsyncMock()
    mock_adapter.send_card = AsyncMock(return_value="msg-3")

    card_data = {"header": {"title": {"content": "Test"}}, "elements": []}
    mock_binding = SimpleNamespace(channel_config_id="cfg-1", chat_id="chat-42")
    mock_bridge = MagicMock()
    mock_bridge._lookup_binding = AsyncMock(return_value=mock_binding)
    mock_bridge._get_adapter = MagicMock(return_value=mock_adapter)

    with (
        patch(
            "src.application.services.channels.event_bridge.get_channel_event_bridge",
            return_value=mock_bridge,
        ),
        patch.object(router, "_track_push_outbox", new_callable=AsyncMock),
    ):
        result = await router.send_to_channel("conv-1", "", content_type="card", card=card_data)

    assert result is True
    mock_adapter.send_card.assert_awaited_once_with("chat-42", card_data)


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_to_channel_no_binding(caplog: pytest.LogCaptureFixture):
    """send_to_channel returns False when no binding exists."""
    router = ChannelMessageRouter()
    mock_bridge = MagicMock()
    mock_bridge._lookup_binding = AsyncMock(return_value=None)
    caplog.set_level(
        logging.DEBUG,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.event_bridge.get_channel_event_bridge",
        return_value=mock_bridge,
    ):
        result = await router.send_to_channel("secret-conversation-id", "Hello")

    assert result is False
    assert "secret-conversation-id" not in caplog.text
    assert "No channel binding" in caplog.text
    assert "has_conversation_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_to_channel_no_adapter(caplog: pytest.LogCaptureFixture):
    """send_to_channel returns False when adapter not found."""
    router = ChannelMessageRouter()
    mock_binding = SimpleNamespace(channel_config_id="secret-config-id", chat_id="chat-42")
    mock_bridge = MagicMock()
    mock_bridge._lookup_binding = AsyncMock(return_value=mock_binding)
    mock_bridge._get_adapter = MagicMock(return_value=None)
    caplog.set_level(
        logging.WARNING,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.event_bridge.get_channel_event_bridge",
        return_value=mock_bridge,
    ):
        result = await router.send_to_channel("conv-1", "Hello")

    assert result is False
    assert "secret-config-id" not in caplog.text
    assert "has_channel_config_id=True" in caplog.text


@pytest.mark.unit
@pytest.mark.asyncio
async def test_send_to_channel_failure_log_omits_exception_text(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Push failure logs should not expose conversation IDs or exception details."""
    router = ChannelMessageRouter()
    mock_bridge = MagicMock()
    mock_bridge._lookup_binding = AsyncMock(side_effect=RuntimeError("secret-push-token"))
    caplog.set_level(
        logging.ERROR,
        logger="src.application.services.channels.channel_message_router",
    )

    with patch(
        "src.application.services.channels.event_bridge.get_channel_event_bridge",
        return_value=mock_bridge,
    ):
        result = await router.send_to_channel("secret-conversation-id", "Hello")

    assert result is False
    assert "secret-conversation-id" not in caplog.text
    assert "secret-push-token" not in caplog.text
    assert "has_conversation_id=True" in caplog.text
    assert "RuntimeError" in caplog.text
