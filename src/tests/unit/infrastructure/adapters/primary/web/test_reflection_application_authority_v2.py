"""Request authority and handler coverage for the reflection V2 surface."""

from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace
from typing import Any, cast
from unittest.mock import AsyncMock

import pytest
from fastapi import FastAPI, HTTPException
from sqlalchemy.ext.asyncio import AsyncSession
from starlette.requests import Request

from src.domain.model.plugins.generated_v2 import ScopeKindV2
from src.infrastructure.adapters.primary.web.reflection_application_authority_v2 import (
    reflection_application_authority_dependency_v2,
)
from src.infrastructure.adapters.secondary.persistence.models import User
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
            "path": "/api/v1/projects/project-a/playbooks",
            "path_params": {"project_id": "project-a"},
            "query_string": b"tenant_id=tenant-a",
            "scheme": "http",
            "server": ("test", 80),
        }
    )


async def test_authority_uses_pinned_generation_and_operation_session() -> None:
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=14,
        version=14,
    )
    db = AsyncSession()
    user = cast(User, SimpleNamespace(id="user-a"))
    dependency = None
    authority = None
    try:
        async with pin_generation_v2(host):
            dependency = reflection_application_authority_dependency_v2(
                request=_request(),
                current_user=user,
                db=db,
            )
            authority = await anext(dependency)

            assert authority.operation.phase is FiberPhaseV2.ACTIVE
            assert authority.operation.descriptor.generation == 14
            assert authority.operation.context.scope.kind is ScopeKindV2.PROJECT
            assert authority.operation.context.scope.tenant_id == "tenant-a"
            assert authority.operation.context.scope.project_id == "project-a"
            assert authority.db is db
            assert authority.operation.require(OPERATION_DB_SESSION_SERVICE_V2) is db
            assert authority.operation.require(OPERATION_IDENTITY_SERVICE_V2) == {
                "tenant_id": "tenant-a",
                "user_id": "user-a",
            }
            assert authority.operation.require(OPERATION_METADATA_SERVICE_V2) == {
                "kind": "http-authority",
                "method": "GET",
                "path": "/api/v1/projects/project-a/playbooks",
            }
            assert getattr(authority.services.membership, "_session", None) is db
            assert getattr(authority.services.playbooks, "_session", None) is db
            assert getattr(authority.services.verdicts, "_session", None) is db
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
        "src.infrastructure.adapters.primary.web.reflection_application_authority_v2.current_generation_v2",
        missing_generation,
    )
    db = AsyncSession()
    dependency = reflection_application_authority_dependency_v2(
        request=_request(),
        current_user=cast(User, SimpleNamespace(id="user-a")),
        db=db,
    )
    try:
        with pytest.raises(RuntimeV2Error) as error:
            await anext(dependency)
    finally:
        await dependency.aclose()
        await db.close()

    assert error.value.code == "generation_not_pinned"


async def test_package_playbooks_use_bound_scope_and_existing_membership(monkeypatch) -> None:
    from contextlib import asynccontextmanager

    from plugins.business.automation.backend import playbook_operation
    from src.host.operations.application_commands import PackageOperationContext
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2

    membership = AsyncMock(return_value=True)
    lookup = AsyncMock(return_value=[])
    ctx = PackageOperationContext(
        request=_request(),
        db=AsyncSession(),
        user=cast(User, SimpleNamespace(id="user-a")),
        scope=ScopeBindingV2(tenant_id="signed-tenant", project_id="signed-project"),
    )

    @asynccontextmanager
    async def authority(request, user, db, scope):
        assert scope.project_id == "signed-project" and scope.tenant_id == "signed-tenant"
        yield SimpleNamespace(
            services=SimpleNamespace(
                membership=SimpleNamespace(contains=membership),
                playbooks=SimpleNamespace(find_by_project=lookup),
            )
        )

    monkeypatch.setattr(playbook_operation, "reflection_authority", authority)
    async with ctx.db:
        assert await playbook_operation.read_playbooks(ctx, {}, None) == {"items": []}
        lookup.assert_awaited_once_with("signed-project", limit=200)
        membership.return_value = False
        with pytest.raises(HTTPException) as denied:
            await playbook_operation.read_playbooks(ctx, {}, None)
        assert denied.value.status_code == 403
        with pytest.raises(HTTPException) as other:
            await playbook_operation.read_playbooks(ctx, {"project_id": "other"}, None)
        assert other.value.status_code == 422
        assert lookup.await_count == 1
