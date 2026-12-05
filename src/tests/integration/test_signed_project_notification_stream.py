"""A project state change reaches a signed page stream through the production WS router."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from fastapi import FastAPI
from sqlalchemy.ext.asyncio import async_sessionmaker, create_async_engine

from src.host.operations.agent_package.runtime import run_agent_command
from src.host.operations.business_guest.grant import issue_grant
from src.infrastructure.adapters.primary.web.startup.plugin_runtime_v2 import (
    PlatformPluginRuntimeHostV2,
)
from src.infrastructure.adapters.primary.web.websocket import connection_manager
from src.infrastructure.adapters.primary.web.websocket.router import router as websocket_router
from src.infrastructure.adapters.secondary.persistence.models import (
    Project,
    UserProject,
    UserTenant,
)
from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2

pytestmark = pytest.mark.integration


def configure_event_router(app, sessions, monkeypatch):
    """Wire the real WebSocket router to an isolated connection manager and idle Redis stream."""
    from importlib import import_module

    router_module = import_module("src.infrastructure.adapters.primary.web.websocket.router")
    manager = connection_manager.ConnectionManager()
    redis_queue = asyncio.Queue()

    class Container:
        def with_db(self, _db):
            return self

        def redis(self):
            return self

        async def xrevrange(self, _key, *, count):
            return []

        async def xread(self, *_args, **_kwargs):
            return await redis_queue.get()

    app.include_router(websocket_router)
    app.state.container = Container()
    app.state.platform_plugin_runtime_v2 = Mock(spec=PlatformPluginRuntimeHostV2)
    monkeypatch.setattr(router_module, "async_session_factory", sessions)
    monkeypatch.setattr(connection_manager, "_connection_manager", manager)
    monkeypatch.setattr(
        "src.infrastructure.agent.actor.actor_manager.get_actor_if_exists",
        AsyncMock(return_value=None),
    )
    return manager


async def test_lifecycle_initial_snapshot_broadcast_and_disconnect(monkeypatch) -> None:
    engine = create_async_engine("sqlite+aiosqlite:///:memory:")
    sessions = async_sessionmaker(engine, expire_on_commit=False)
    scope = ScopeBindingV2(tenant_id="tenant", project_id="project")
    app = FastAPI()
    manager = configure_event_router(app, sessions, monkeypatch)
    try:
        async with engine.begin() as connection:
            for model in (Project, UserProject, UserTenant):
                await connection.run_sync(model.__table__.create)
        async with sessions() as db, db.begin():
            db.add(
                Project(
                    id=scope.project_id, tenant_id=scope.tenant_id, owner_id="actor", name="test"
                )
            )
            db.add(UserProject(id="user-project", user_id="actor", project_id=scope.project_id))
            db.add(UserTenant(id="user-tenant", user_id="actor", tenant_id=scope.tenant_id))
        operation = "app.agent.chat.socket"
        grant = issue_grant(
            plugin_id="memstack-agent",
            command_id="chat-socket",
            release_digest="test-release",
            operation=operation,
            approved_permissions=frozenset({operation}),
        )
        application = SimpleNamespace(
            request=SimpleNamespace(app=app), user=SimpleNamespace(id="actor"), scope=scope
        )
        queue = asyncio.Queue()
        task = asyncio.create_task(
            run_agent_command(
                application,
                operation,
                {"action": "subscribe_event", "event": "agent.project.lifecycle"},
                queue.put,
                grant=grant,
            )
        )
        try:
            ready = await asyncio.wait_for(queue.get(), 8)
            assert ready == {"type": "package.event.ready", "event": "agent.project.lifecycle"}
            initial = await asyncio.wait_for(queue.get(), 2)
            assert initial["event"] == "agent.project.lifecycle"
            assert initial["payload"]["data"]["lifecycle_state"] == "uninitialized"
            assert (
                await manager.broadcast_lifecycle_state(
                    "other", scope.project_id, {"lifecycle_state": "error"}
                )
                == 0
            )
            assert (
                await manager.broadcast_lifecycle_state(
                    scope.tenant_id, scope.project_id, {"lifecycle_state": "ready"}
                )
                == 1
            )
            update = await asyncio.wait_for(queue.get(), 2)
            assert update["payload"]["type"] == "lifecycle_state_change"
            assert update["payload"]["data"]["lifecycle_state"] == "ready"
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        assert not manager.active_connections
        assert (
            await manager.broadcast_lifecycle_state(
                scope.tenant_id, scope.project_id, {"lifecycle_state": "paused"}
            )
            == 0
        )
        assert queue.empty()
    finally:
        await engine.dispose()


@pytest.mark.parametrize("event", ["agent.project.status", "agent.project.sandbox"])
async def test_real_project_event_source_delivers_and_releases_its_subscription(event, monkeypatch):
    from src.host.operations.agent_package.project_notifications import stream_project_notification
    from src.infrastructure.adapters.primary.web.websocket.topics import TopicManager
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

    engine = create_async_engine("sqlite+aiosqlite:///:memory:")
    sessions = async_sessionmaker(engine, expire_on_commit=False)
    app = FastAPI()
    manager = configure_event_router(app, sessions, monkeypatch)
    topics = TopicManager()
    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.websocket.topics._topic_manager", topics
    )
    feed = asyncio.Queue()

    class SandboxBus:
        async def stream_read(self, *, stream_key, **kwargs):
            assert stream_key == "sandbox:events:project"
            frame = await feed.get()
            if isinstance(frame, Exception):
                raise frame
            yield frame

    monkeypatch.setattr(
        "plugins.business.environments.backend.sandbox.sandbox_projection.current_sandbox_application_services_v2",
        lambda: SimpleNamespace(event_publisher=SimpleNamespace(_event_bus=SandboxBus())),
    )
    output = asyncio.Queue()
    task = asyncio.create_task(
        stream_project_notification(
            app,
            name=event,
            user_id="actor",
            tenant_id="tenant",
            project_id="project",
            deliver=output.put,
        )
    )
    try:
        assert (await asyncio.wait_for(output.get(), 3))["type"] == "package.event.ready"
        if event == "agent.project.status":
            frame = await asyncio.wait_for(output.get(), 3)
            assert frame["payload"]["data"]["is_initialized"] is False
            assert frame["payload"]["type"] == "status_update"
        else:
            await feed.put({"id": "101-1", "data": {"type": "sandbox_ready", "data": {}}})
            frame = await asyncio.wait_for(output.get(), 3)
            assert frame["payload"]["event_id"] == "101-1"
            assert frame["payload"]["data"]["type"] == "sandbox_ready"
            await feed.put(RuntimeError("Test event bus offline"))
            with pytest.raises(OptionalBusinessError, match="event source unavailable") as failure:
                await asyncio.wait_for(task, 3)
            assert failure.value.code == "runtime_unavailable"
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await engine.dispose()
    assert not manager.active_connections
    assert not manager.status_tasks
    assert not topics.get_subscribers("sandbox:project")
    assert output.empty()
