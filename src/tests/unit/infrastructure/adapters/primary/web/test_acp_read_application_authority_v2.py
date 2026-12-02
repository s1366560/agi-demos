"""Request-lifetime coverage for the ACP read application V2 authority."""

from __future__ import annotations

from inspect import signature
from pathlib import Path
from types import SimpleNamespace
from typing import Any, cast

import pytest
from fastapi import FastAPI
from sqlalchemy.ext.asyncio import AsyncSession
from starlette.requests import Request

from src.domain.model.plugins.generated_v2 import ScopeKindV2
from src.infrastructure.adapters.primary.web.acp_read_application_authority_v2 import (
    ACPReadApplicationAuthorityV2,
    _route_template,
    acp_read_application_authority_dependency_v2,
)
from src.infrastructure.adapters.primary.web.routers import acp as acp_router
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

_READ_HANDLERS = (
    "get_tenant_acp_status",
    "list_tenant_acp_runner_pools",
    "list_tenant_acp_runner_instances",
    "list_tenant_external_agents",
    "get_tenant_external_agent",
    "list_tenant_external_agent_sessions",
)
_WRITE_HANDLERS = (
    "create_tenant_external_agent",
    "update_tenant_external_agent",
    "delete_tenant_external_agent",
    "create_tenant_external_agent_session",
    "prompt_tenant_external_agent_session",
    "cancel_tenant_external_agent_session",
    "close_tenant_external_agent_session",
    "test_tenant_external_agent",
)


def _request() -> Request:
    return Request(
        {
            "type": "http",
            "app": FastAPI(),
            "headers": [],
            "method": "GET",
            "path": "/api/v1/acp/tenants/tenant-a/status",
            "path_params": {"tenant_id": "tenant-a"},
            "query_string": b"",
            "route": SimpleNamespace(path="/api/v1/acp/tenants/{tenant_id}/status"),
            "scheme": "http",
            "server": ("test", 80),
        }
    )


def _user() -> User:
    return cast(User, SimpleNamespace(id="user-a", is_superuser=False))


def test_unresolved_route_template_never_records_raw_request_path() -> None:
    request = _request()
    request.scope.pop("route")

    route_template = _route_template(request)

    assert route_template == "-"
    assert "tenant-a" not in route_template


async def test_authority_uses_pinned_generation_identity_and_operation_session() -> None:
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    await host.bootstrap(
        profile_path=_ROOT / "config/plugin-profiles/memstack-default.v2.yaml",
        manifest_paths=(_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json",),
        generation=201,
        version=201,
    )
    db = AsyncSession()
    dependency = None
    authority: ACPReadApplicationAuthorityV2 | None = None
    try:
        async with pin_generation_v2(host):
            dependency = acp_read_application_authority_dependency_v2(
                request=_request(),
                current_user=_user(),
                db=db,
            )
            authority = await anext(dependency)

            assert authority.operation.phase is FiberPhaseV2.ACTIVE
            assert authority.operation.descriptor.generation == 201
            assert authority.operation.context.scope.kind is ScopeKindV2.ROOT
            assert authority.operation.require(OPERATION_DB_SESSION_SERVICE_V2) is db
            assert authority.operation.require(OPERATION_IDENTITY_SERVICE_V2) == {
                "tenant_id": None,
                "user_id": "user-a",
                "is_superuser": False,
            }
            assert authority.operation.require(OPERATION_METADATA_SERVICE_V2) == {
                "kind": "http-authority",
                "method": "GET",
                "path": "/api/v1/acp/tenants/{tenant_id}/status",
            }
            assert getattr(authority.services.provider, "agents", None) is not None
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
        "src.infrastructure.adapters.primary.web.acp_read_application_authority_v2"
        ".current_generation_v2",
        missing_generation,
    )
    db = AsyncSession()
    dependency = acp_read_application_authority_dependency_v2(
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


def test_read_handlers_resolve_only_the_v2_application_authority() -> None:
    for handler_name in _READ_HANDLERS:
        parameters = signature(getattr(acp_router, handler_name)).parameters
        parameter = parameters["acp_read"]

        assert parameter.default.dependency is acp_read_application_authority_dependency_v2, (
            handler_name
        )
        assert parameter.annotation in {
            "ACPReadApplicationAuthorityV2",
            ACPReadApplicationAuthorityV2,
        }


def test_write_handlers_stay_on_the_host_persistence_path() -> None:
    for handler_name in _WRITE_HANDLERS:
        parameters = signature(getattr(acp_router, handler_name)).parameters
        assert "acp_read" not in parameters, handler_name
        assert "db" in parameters, handler_name
