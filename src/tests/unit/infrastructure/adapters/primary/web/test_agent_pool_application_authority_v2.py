"""Request-lifetime coverage for the Agent Pool application V2 authority."""

from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace
from typing import Any, cast
from unittest.mock import AsyncMock, patch

import pytest
from fastapi import FastAPI
from sqlalchemy.ext.asyncio import AsyncSession
from starlette.requests import Request

from src.domain.model.auth.user import User
from src.domain.model.plugins.generated_v2 import ScopeKindV2
from src.infrastructure.adapters.primary.web.agent_pool_application_authority_v2 import (
    agent_pool_application_authority_dependency_v2,
)
from src.infrastructure.agent.pool.manager import AgentPoolManager
from src.infrastructure.plugins.v2.agent_pool_read_provider import (
    GenerationAgentPoolReadQueryV2,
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

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[7]


def _request() -> Request:
    return Request(
        {
            "type": "http",
            "app": FastAPI(),
            "headers": [],
            "method": "GET",
            "path": "/api/v1/admin/pool/status",
            "path_params": {},
            "query_string": b"",
            "route": SimpleNamespace(path="/api/v1/admin/pool/status"),
            "scheme": "http",
            "server": ("test", 80),
        }
    )


def _user() -> User:
    return cast(User, SimpleNamespace(id="user-a", is_superuser=False))


async def test_authority_uses_pinned_generation_and_operation_identity() -> None:
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=171,
        version=171,
    )
    db = AsyncSession()
    dependency = None
    authority = None
    try:
        async with pin_generation_v2(host):
            dependency = agent_pool_application_authority_dependency_v2(
                request=_request(),
                current_user=_user(),
                db=db,
            )
            authority = await anext(dependency)

            assert authority.operation.phase is FiberPhaseV2.ACTIVE
            assert authority.operation.descriptor.generation == 171
            assert authority.operation.context.scope.kind is ScopeKindV2.ROOT
            assert isinstance(authority.services.read.provider, GenerationAgentPoolReadQueryV2)
            assert authority.operation.require(OPERATION_DB_SESSION_SERVICE_V2) is db
            assert authority.operation.require(OPERATION_IDENTITY_SERVICE_V2) == {
                "tenant_id": None,
                "user_id": "user-a",
                "is_superuser": False,
            }
            assert authority.operation.require(OPERATION_METADATA_SERVICE_V2) == {
                "kind": "http-authority",
                "method": "GET",
                "path": "/api/v1/admin/pool/status",
            }
            await dependency.aclose()

        assert authority.operation.phase is FiberPhaseV2.DISPOSED
    finally:
        if dependency is not None:
            await dependency.aclose()
        await db.close()
        await host.close()


async def test_authority_fails_closed_without_a_pinned_generation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def missing_generation() -> Any:
        raise RuntimeV2Error("generation_not_pinned", "test")

    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.agent_pool_application_authority_v2."
        "current_generation_v2",
        missing_generation,
    )
    db = AsyncSession()
    dependency = agent_pool_application_authority_dependency_v2(
        request=_request(),
        current_user=_user(),
        db=db,
    )
    try:
        with pytest.raises(RuntimeV2Error) as error:
            await anext(dependency)
    finally:
        await dependency.aclose()
        await db.close()

    assert error.value.code == "generation_not_pinned"


async def test_read_query_uses_the_generation_owned_manager() -> None:
    manager = AgentPoolManager()
    with patch(
        "src.infrastructure.plugins.v2.agent_pool_read_provider.agent_pool_manager_optional_v2",
        AsyncMock(return_value=manager),
    ):
        query = GenerationAgentPoolReadQueryV2()
        availability = await query.availability()
        instances = await query.instances()
        instance = await query.instance("missing")
        stats = await query.stats()

    assert availability.available is True
    assert availability.enabled is True
    assert instances == ()
    assert instance is None
    assert stats.total_instances == 0
