"""WebSocket client-turn generation boundary tests."""

from __future__ import annotations

from dataclasses import replace
from inspect import getsource
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import pytest

from plugins.business.agent.backend.builtin.agent_definition import (
    AGENT_DEFINITION_RESOLVER_SERVICE_V2,
)
from plugins.business.agent.backend.builtin.agent_turn_services import (
    AGENT_TURN_MODULE_V2,
    AGENT_TURN_SERVICE_V2,
    AgentTurnResolverV2,
)
from src.domain.model.agent.agent_definition import Agent
from src.domain.model.agent.subagent import AgentTrigger
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2, ServiceRequiredV2
from src.infrastructure.adapters.primary.web.websocket.handlers import chat_handler
from src.infrastructure.plugins.v2.boundary import (
    OPERATION_DB_SESSION_SERVICE_V2,
    OPERATION_IDENTITY_SERVICE_V2,
    OPERATION_METADATA_SERVICE_V2,
    OPERATION_PLUGIN_DISTRIBUTION_SERVICE_V2,
    clear_process_generation_host_v2,
    current_operation_context_v2,
    install_process_generation_host_v2,
    pin_generation_v2,
)
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.composer import ProfileDocumentV2
from src.infrastructure.plugins.v2.protocol import control_envelope_v2
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.runtime_host import PlatformPluginRuntimeHostV2
from src.infrastructure.plugins.v2.scoped_runtime_registry import ScopedRuntimeRegistryV2
from src.infrastructure.plugins.v2.service_closure import project_service_closure_v2

_ROOT = Path(__file__).resolve().parents[8]
_DI_CONTAINER_PATH = _ROOT / "src/configuration/di_container.py"


class _ConnectionManager:
    def __init__(self) -> None:
        self.broadcasts: list[tuple[str, dict[str, Any]]] = []
        self.errors: list[tuple[str, dict[str, Any]]] = []

    def is_subscribed(self, _session_id: str, _conversation_id: str) -> bool:
        return True

    async def broadcast_to_conversation(
        self,
        conversation_id: str,
        event: dict[str, Any],
    ) -> None:
        self.broadcasts.append((conversation_id, event))

    async def broadcast_agent_stream_event(
        self,
        conversation_id: str,
        event: dict[str, Any],
        *,
        message_id: str | None = None,
    ) -> int:
        self.broadcasts.append((conversation_id, event))
        return 1

    async def send_to_session(self, session_id: str, event: dict[str, Any]) -> None:
        self.errors.append((session_id, event))


class _TurnContext:
    tenant_id = "tenant-1"
    user_id = "user-1"
    session_id = "websocket-session-1"
    api_key = "redacted-test-token"
    db = object()

    def __init__(self) -> None:
        self.connection_manager = _ConnectionManager()


class _DefinitionResolver:
    def __init__(self, result: object | None) -> None:
        self.result = result
        self.calls: list[dict[str, object | None]] = []

    async def resolve(
        self,
        *,
        agent_id: str,
        tenant_id: str,
        project_id: str | None,
    ) -> object | None:
        self.calls.append(
            {
                "agent_id": agent_id,
                "tenant_id": tenant_id,
                "project_id": project_id,
            }
        )
        return self.result


def _external_agent() -> Agent:
    return Agent(
        id="external-agent",
        tenant_id="tenant-1",
        project_id="project-1",
        name="external-agent",
        display_name="External Agent",
        system_prompt="Run through ACP.",
        trigger=AgentTrigger(description="External ACP test agent"),
        metadata={
            "execution_backend": {
                "type": "acp_external",
                "acp_agent_key": "opencode-local",
            }
        },
    )


@pytest.mark.unit
async def test_external_acp_backend_uses_pinned_v2_agent_definition_resolver(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    agent = _external_agent()
    resolver = _DefinitionResolver(agent)
    operation = SimpleNamespace(require=MagicMock(return_value=resolver))
    context = _TurnContext()
    monkeypatch.setattr(chat_handler, "current_operation_context_v2", lambda: operation)

    result = await chat_handler._load_external_acp_backend(
        context,  # type: ignore[arg-type]
        agent_id=agent.id,
        project_id="project-1",
    )

    assert result == (
        agent,
        {"type": "acp_external", "acp_agent_key": "opencode-local"},
    )
    operation.require.assert_called_once_with(AGENT_DEFINITION_RESOLVER_SERVICE_V2)
    assert resolver.calls == [
        {
            "agent_id": agent.id,
            "tenant_id": "tenant-1",
            "project_id": "project-1",
        }
    ]


@pytest.mark.unit
async def test_external_acp_backend_rejects_invalid_v2_resolver_without_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    operation = SimpleNamespace(require=MagicMock(return_value=object()))
    context = _TurnContext()
    monkeypatch.setattr(chat_handler, "current_operation_context_v2", lambda: operation)

    with pytest.raises(RuntimeV2Error) as error:
        await chat_handler._load_external_acp_backend(
            context,  # type: ignore[arg-type]
            agent_id="external-agent",
            project_id="project-1",
        )

    assert error.value.code == "invalid_agent_definition_resolver"
    operation.require.assert_called_once_with(AGENT_DEFINITION_RESOLVER_SERVICE_V2)


@pytest.mark.unit
async def test_external_acp_backend_propagates_missing_v2_service_without_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    operation = SimpleNamespace(
        require=MagicMock(
            side_effect=RuntimeV2Error(
                "missing_service",
                "Agent Definition resolver is unavailable",
            )
        )
    )
    context = _TurnContext()
    monkeypatch.setattr(chat_handler, "current_operation_context_v2", lambda: operation)

    with pytest.raises(RuntimeV2Error) as error:
        await chat_handler._load_external_acp_backend(
            context,  # type: ignore[arg-type]
            agent_id="external-agent",
            project_id="project-1",
        )

    assert error.value.code == "missing_service"
    operation.require.assert_called_once_with(AGENT_DEFINITION_RESOLVER_SERVICE_V2)


@pytest.mark.unit
def test_external_acp_backend_has_no_static_agent_registry_fallback() -> None:
    source = getsource(chat_handler._load_external_acp_backend)

    assert "get_scoped_container" not in source
    assert "agent_registry" not in source
    assert "def agent_registry(" not in _DI_CONTAINER_PATH.read_text(encoding="utf-8")


@pytest.mark.unit
async def test_websocket_agent_turn_reuses_outer_generation_and_publishes_complete_services(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=1,
        version=1,
        nonce="websocket-turn-1",
    )
    install_process_generation_host_v2(host)
    context = _TurnContext()
    observed: dict[str, object] = {}
    registry = ScopedRuntimeRegistryV2(builtin_runtime_definitions_v2())

    class AgentService:
        async def stream_chat_v2(self, **_kwargs: Any):
            operation = current_operation_context_v2()
            observed["generation"] = operation.descriptor.generation
            observed["db"] = operation.require(OPERATION_DB_SESSION_SERVICE_V2)
            observed["identity"] = operation.require(OPERATION_IDENTITY_SERVICE_V2)
            observed["metadata"] = operation.require(OPERATION_METADATA_SERVICE_V2)
            observed["distribution"] = operation.require(OPERATION_PLUGIN_DISTRIBUTION_SERVICE_V2)
            yield {"type": "complete", "data": {"content": "done"}}

    async def resolve_turn(
        self: AgentTurnResolverV2,
        operation: object,
    ) -> AgentService:
        observed["resolver"] = self
        observed["resolved_operation"] = operation
        return AgentService()

    monkeypatch.setattr(AgentTurnResolverV2, "resolve", resolve_turn)
    monkeypatch.setattr(chat_handler, "_load_external_acp_backend", AsyncMock(return_value=None))

    try:
        async with pin_generation_v2(host) as outer_generation:
            outer_turn_resolver = outer_generation.resolve(
                AGENT_TURN_SERVICE_V2,
                ScopeV2(kind=ScopeKindV2.ROOT),
            )
            scoped_publication = await host.bootstrap(
                profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
                manifest_paths=(
                    _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",
                ),
                generation=2,
                version=2,
                nonce="websocket-turn-2",
            )
            scope = ScopeV2(
                kind=ScopeKindV2.SESSION,
                tenant_id=context.tenant_id,
                project_id="project-1",
                session_id="conversation-1",
            )
            snapshot = _scoped_snapshot(scoped_publication.snapshot, scope)
            published = await registry.publish(
                scope, snapshot, control_envelope_v2(snapshot, version=2)
            )
            assert published.accepted
            reservation = await registry.acquire_bound(scope)
            scoped_resolver = reservation.lease.generation.resolve(AGENT_TURN_SERVICE_V2, scope)
            monkeypatch.setattr(
                chat_handler,
                "acquire_scoped_chat_turn_v2",
                AsyncMock(return_value=reservation),
                raising=False,
            )
            await chat_handler.stream_agent_to_websocket(
                context=context,  # type: ignore[arg-type]
                conversation_id="conversation-1",
                user_message="hello",
                project_id="project-1",
                execution_message_id="turn-1",
            )

            assert outer_generation.generation == 1
            assert observed["generation"] == 2
            assert reservation.lease._released is True
        assert observed["db"] is context.db
        assert observed["resolver"] is scoped_resolver
        assert observed["resolver"] is not outer_turn_resolver
        assert observed["identity"] == {
            "tenant_id": "tenant-1",
            "user_id": "user-1",
            "project_id": "project-1",
        }
        assert observed["metadata"] == {
            "kind": "agent-turn",
            "channel": "websocket",
            "conversation_id": "conversation-1",
            "execution_message_id": "turn-1",
        }
        distribution = observed["distribution"]
        assert isinstance(distribution, dict)
        assert distribution["descriptor"]["generation"] == 2
        assert context.connection_manager.errors == []
        assert len(context.connection_manager.broadcasts) == 1
    finally:
        clear_process_generation_host_v2(host)
        await registry.close()
        await host.close()


@pytest.mark.unit
async def test_websocket_agent_turn_fails_closed_without_process_host(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    unconfigured_host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    install_process_generation_host_v2(unconfigured_host)
    clear_process_generation_host_v2(unconfigured_host)
    await unconfigured_host.close()
    context = _TurnContext()
    monkeypatch.setattr(
        chat_handler,
        "acquire_scoped_chat_turn_v2",
        AsyncMock(
            side_effect=RuntimeV2Error(
                "scoped_runtime_unavailable", "scoped runtime is unavailable"
            )
        ),
        raising=False,
    )
    called = False

    async def resolve_turn() -> object:
        nonlocal called
        called = True
        return object()

    monkeypatch.setattr(chat_handler, "current_agent_turn_service_v2", resolve_turn)
    monkeypatch.setattr(chat_handler, "_load_external_acp_backend", AsyncMock(return_value=None))

    await chat_handler.stream_agent_to_websocket(
        context=context,  # type: ignore[arg-type]
        conversation_id="conversation-1",
        user_message="hello",
        project_id="project-1",
        execution_message_id="turn-1",
    )

    assert called is False
    assert context.connection_manager.broadcasts == []
    assert len(context.connection_manager.errors) == 1
    error = context.connection_manager.errors[0][1]
    assert error["data"]["code"] == "scoped_runtime_unavailable"


@pytest.mark.unit
async def test_websocket_agent_turn_rejects_missing_v2_service_without_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def disable_turn_service(document: ProfileDocumentV2) -> ProfileDocumentV2:
        return replace(
            document,
            entries=tuple(
                replace(entry, enabled=False) if entry.module_ref == AGENT_TURN_MODULE_V2 else entry
                for entry in document.entries
            ),
        )

    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    publication = await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=3,
        version=3,
        nonce="websocket-turn-missing-service",
        profile_projector=disable_turn_service,
    )
    assert publication.accepted is True
    install_process_generation_host_v2(host)
    context = _TurnContext()
    registry = ScopedRuntimeRegistryV2(builtin_runtime_definitions_v2())
    scope = ScopeV2(
        kind=ScopeKindV2.SESSION,
        tenant_id=context.tenant_id,
        project_id="project-1",
        session_id="conversation-1",
    )
    snapshot = _scoped_snapshot(publication.snapshot, scope, AGENT_DEFINITION_RESOLVER_SERVICE_V2)
    scoped = await registry.publish(scope, snapshot, control_envelope_v2(snapshot, version=3))
    assert scoped.accepted
    reservation = await registry.acquire_bound(scope)
    monkeypatch.setattr(
        chat_handler,
        "acquire_scoped_chat_turn_v2",
        AsyncMock(return_value=reservation),
        raising=False,
    )
    monkeypatch.setattr(chat_handler, "_load_external_acp_backend", AsyncMock(return_value=None))

    try:
        await chat_handler.stream_agent_to_websocket(
            context=context,  # type: ignore[arg-type]
            conversation_id="conversation-1",
            user_message="hello",
            project_id="project-1",
            execution_message_id="turn-missing-service",
        )

        assert context.connection_manager.broadcasts == []
        assert len(context.connection_manager.errors) == 1
        error = context.connection_manager.errors[0][1]
        assert error["data"]["code"] == "missing_service"
        assert "service:agent.turn-service" in error["data"]["message"]
    finally:
        clear_process_generation_host_v2(host)
        await registry.close()
        await host.close()


@pytest.mark.unit
async def test_websocket_unsubscribe_closes_agent_stream(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    context = _TurnContext()
    context.connection_manager.is_subscribed = lambda *_args: False  # type: ignore[method-assign]
    closed = False

    class AgentService:
        async def stream_chat_v2(self, **_kwargs: Any):
            nonlocal closed
            try:
                yield {"type": "text_delta", "data": {"delta": "partial"}}
                yield {"type": "complete", "data": {"content": "late"}}
            finally:
                closed = True

    monkeypatch.setattr(chat_handler, "_load_external_acp_backend", AsyncMock(return_value=None))
    monkeypatch.setattr(
        chat_handler,
        "current_agent_turn_service_v2",
        AsyncMock(return_value=AgentService()),
    )

    await chat_handler._stream_agent_to_websocket_pinned(
        context=context,  # type: ignore[arg-type]
        conversation_id="conversation-1",
        user_message="hello",
        project_id="project-1",
    )

    assert closed is True
    assert context.connection_manager.broadcasts == []


@pytest.mark.unit
async def test_scoped_stream_cancellation_releases_real_reservation(monkeypatch):
    import asyncio

    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    publication = await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=4,
        version=4,
        nonce="cancel-scoped-turn",
    )
    registry = ScopedRuntimeRegistryV2(builtin_runtime_definitions_v2())
    context = _TurnContext()
    scope = ScopeV2(
        kind=ScopeKindV2.SESSION,
        tenant_id=context.tenant_id,
        project_id="project-1",
        session_id="conversation-1",
    )
    snapshot = _scoped_snapshot(publication.snapshot, scope)
    accepted = await registry.publish(scope, snapshot, control_envelope_v2(snapshot, version=4))
    assert accepted.accepted
    reservation = await registry.acquire_bound(scope)
    monkeypatch.setattr(
        chat_handler,
        "acquire_scoped_chat_turn_v2",
        AsyncMock(return_value=reservation),
        raising=False,
    )
    started = asyncio.Event()
    finished = asyncio.Event()

    async def stream(**kwargs):
        assert current_operation_context_v2().descriptor == reservation.lease.generation.descriptor
        started.set()
        try:
            await asyncio.Event().wait()
        finally:
            finished.set()

    monkeypatch.setattr(chat_handler, "_stream_agent_to_websocket_pinned", stream)
    task = asyncio.create_task(
        chat_handler.stream_agent_to_websocket(
            context=context,
            conversation_id="conversation-1",
            user_message="hello",
            project_id="project-1",
            execution_message_id="cancel-turn",
        )
    )
    try:
        await asyncio.wait_for(started.wait(), 3)
        task.cancel()
        await task  # Existing websocket wrapper deliberately handles cancellation.
        assert finished.is_set()
        assert reservation.lease._released is True
        with pytest.raises(RuntimeV2Error, match="consumed"):
            reservation.claim()
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await reservation.lease.release()
        await registry.close()
        await host.close()


def _scoped_snapshot(snapshot, scope, service=AGENT_TURN_SERVICE_V2):
    return project_service_closure_v2(
        snapshot,
        scope=scope,
        required_services=(ServiceRequiredV2(service=service, version="1.0.0", alias="turn"),),
    )
