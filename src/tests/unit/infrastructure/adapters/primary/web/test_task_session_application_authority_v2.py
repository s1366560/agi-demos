"""Request-lifetime coverage for the task-session application V2 authority."""

from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace
from typing import Any, cast
from unittest.mock import AsyncMock

import pytest
from fastapi import FastAPI
from sqlalchemy.ext.asyncio import AsyncSession
from starlette.requests import Request

from plugins.business.agent.backend.builtin.task_session_application import (
    TaskSessionWorkspaceUnavailableV2,
)
from src.domain.model.auth.user import User
from src.domain.model.plugins.generated_v2 import ScopeKindV2
from src.infrastructure.adapters.primary.web.task_session_application_authority_v2 import (
    _core_client_factory,
    task_session_application_authority_v2,
)
from src.infrastructure.plugins.v2.boundary import (
    OPERATION_DB_SESSION_SERVICE_V2,
    OPERATION_IDENTITY_SERVICE_V2,
    OPERATION_METADATA_SERVICE_V2,
    pin_generation_v2,
)
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.runtime import FiberPhaseV2, RuntimeV2Error
from src.infrastructure.plugins.v2.runtime_host import PlatformPluginRuntimeHostV2
from src.infrastructure.plugins.v2.task_session_provider import (
    SqlTaskSessionProjectAccessV2,
    SqlTaskSessionSagaRepositoryV2,
)
from src.infrastructure.workspace_core.client import WorkspaceCoreClient

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[7]


def _request() -> Request:
    return Request(
        {
            "type": "http",
            "app": FastAPI(),
            "headers": [],
            "method": "POST",
            "path": "/api/v1/tenants/tenant-a/projects/project-a/task-sessions",
            "path_params": {"tenant_id": "tenant-a", "project_id": "project-a"},
            "query_string": b"",
            "route": SimpleNamespace(
                path="/api/v1/tenants/{tenant_id}/projects/{project_id}/task-sessions"
            ),
            "scheme": "http",
            "server": ("test", 80),
        }
    )


def _user() -> User:
    return cast(User, SimpleNamespace(id="user-a", is_superuser=False))


async def test_authority_uses_pinned_generation_identity_and_operation_session(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    core_client = AsyncMock(spec=WorkspaceCoreClient)
    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.task_session_application_authority_v2."
        "workspace_core_client_v2_from_request",
        lambda _request: core_client,
    )
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=160,
        version=160,
    )
    db = AsyncSession()
    try:
        async with (
            pin_generation_v2(host),
            task_session_application_authority_v2(
                request=_request(),
                current_user=_user(),
                db=db,
            ) as authority,
        ):
            assert authority.operation.phase is FiberPhaseV2.ACTIVE
            assert authority.operation.descriptor.generation == 160
            assert authority.operation.context.scope.kind is ScopeKindV2.ROOT
            project_access = authority.services.repositories.project_access
            sagas = authority.services.repositories.sagas
            assert isinstance(project_access, SqlTaskSessionProjectAccessV2)
            assert isinstance(sagas, SqlTaskSessionSagaRepositoryV2)
            assert project_access.db is db
            assert sagas.db is db
            assert authority.core_client_factory() is core_client
            assert authority.operation.require(OPERATION_DB_SESSION_SERVICE_V2) is db
            assert authority.operation.require(OPERATION_IDENTITY_SERVICE_V2) == {
                "tenant_id": None,
                "user_id": "user-a",
                "is_superuser": False,
            }
            assert authority.operation.require(OPERATION_METADATA_SERVICE_V2) == {
                "kind": "http-authority",
                "method": "POST",
                "path": ("/api/v1/tenants/{tenant_id}/projects/{project_id}/task-sessions"),
            }
    finally:
        await db.close()
        await host.close()


async def test_authority_fails_closed_without_a_pinned_generation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def missing_generation() -> Any:
        raise RuntimeV2Error("generation_not_pinned", "test")

    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.task_session_application_authority_v2."
        "current_generation_v2",
        missing_generation,
    )
    db = AsyncSession()
    try:
        with pytest.raises(RuntimeV2Error) as error:
            async with task_session_application_authority_v2(
                request=_request(),
                current_user=_user(),
                db=db,
            ):
                pytest.fail("authority yielded without a pinned generation")
    finally:
        await db.close()

    assert error.value.code == "generation_not_pinned"


def test_core_client_factory_fails_closed_without_runtime_client(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def missing_client(_request: Request) -> WorkspaceCoreClient:
        raise RuntimeV2Error("missing_service", "test")

    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.task_session_application_authority_v2."
        "workspace_core_client_v2_from_request",
        missing_client,
    )
    factory = _core_client_factory(_request())

    with pytest.raises(TaskSessionWorkspaceUnavailableV2):
        factory()
