"""T1e-1: the reflection route pins the Agent package and dispatches its command."""

from __future__ import annotations

from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from fastapi import HTTPException

from src.infrastructure.plugins.v2 import reflection_package_execution as subject

pytestmark = pytest.mark.unit


async def test_run_reflection_command_pins_agent_and_dispatches(monkeypatch) -> None:
    db = AsyncMock()
    db.scalar.return_value = "tenant-a"
    user = SimpleNamespace(id="user-a")
    db.get.return_value = user
    monkeypatch.setattr(
        subject,
        "resolve_plugin_read_scope_v2",
        AsyncMock(return_value=SimpleNamespace(tenant_id="tenant-a")),
    )
    service = SimpleNamespace(call_active=AsyncMock(return_value={"items": []}))
    monkeypatch.setattr(subject, "ProjectPluginInstallationService", lambda *_a, **_k: service)
    request = SimpleNamespace(
        app=SimpleNamespace(
            state=SimpleNamespace(plugin_marketplace_trusted_public_keys_v2=())
        )
    )

    result = await subject.run_reflection_command(
        request,
        db,
        user,
        project_id="project-a",
        command_id="reflection-playbooks",
        limit=25,
    )

    assert result == {"items": []}
    db.scalar.assert_awaited_once()
    db.get.assert_awaited_once()
    service.call_active.assert_awaited_once()
    args, kwargs = service.call_active.await_args
    assert args[0] == "memstack-agent"
    assert kwargs["application_command"] == "reflection-playbooks"
    assert kwargs["operation_kind"] == "command"


async def test_run_reflection_command_rejects_unknown_project() -> None:
    db = AsyncMock()
    db.scalar.return_value = None
    request = SimpleNamespace(app=SimpleNamespace(state=SimpleNamespace()))

    with pytest.raises(HTTPException) as error:
        await subject.run_reflection_command(
            request,
            db,
            SimpleNamespace(id="user-a"),
            project_id="project-a",
            command_id="reflection-playbooks",
            limit=25,
        )

    assert error.value.status_code == 404
