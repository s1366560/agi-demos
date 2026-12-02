"""Handler coverage for tenant ACP read models delegated to the package application."""

from __future__ import annotations

from datetime import UTC, datetime
from types import SimpleNamespace
from typing import Any, cast
from unittest.mock import AsyncMock

import pytest
from fastapi import HTTPException

from plugins.business.agent.backend.builtin.acp_application import (
    ACP_SECRET_UNCHANGED_SENTINEL_V2,
    ACPAgentNotFoundV2,
    ACPAgentReadViewV2,
    ACPSettingsViewV2,
    ACPStoredConfigValueV2,
    ACPTenantStatusReadViewV2,
)
from src.application.schemas.acp_runner_schemas import (
    ACPRunnerInstanceResponse,
    ACPRunnerPoolResponse,
)
from src.infrastructure.acp.client import (
    ExternalACPOperationEvent,
    ExternalACPSessionSummary,
)
from src.infrastructure.adapters.primary.web.routers import acp as acp_router
from src.infrastructure.adapters.secondary.persistence.models import User

pytestmark = pytest.mark.unit

_NOW = datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC)


def _user() -> User:
    return cast(User, SimpleNamespace(id="user-a", is_superuser=False))


def _agent_view() -> ACPAgentReadViewV2:
    return ACPAgentReadViewV2(
        id="row-a",
        agent_key="agent-a",
        name="Agent A",
        transport="stdio",
        command="acp-agent",
        args=("-x",),
        url=None,
        env={
            "TOKEN": ACPStoredConfigValueV2(
                type="secret", value=ACP_SECRET_UNCHANGED_SENTINEL_V2, has_value=True
            )
        },
        headers={},
        runner_pool_key="pool-a",
        required_labels={"runtime": "python"},
        cwd_policy={"mode": "project"},
        enabled=True,
        source="tenant",
        available=True,
        missing_env=("ENV_B",),
        active_sessions=2,
        total_sessions=5,
        prompt_count=7,
        update_count=9,
        last_latency_ms=11,
        last_error=None,
        last_activity=_NOW,
        created_at=_NOW,
        updated_at=None,
    )


def _session() -> ExternalACPSessionSummary:
    return ExternalACPSessionSummary(
        session_id="session-a",
        remote_session_id="remote-a",
        agent_id="agent-a",
        owner_user_id="user-a",
        tenant_id="tenant-a",
        created_at=_NOW,
        last_activity=_NOW,
    )


def _event() -> ExternalACPOperationEvent:
    return ExternalACPOperationEvent(
        tenant_id="tenant-a",
        agent_id="agent-a",
        action="prompt",
        status="success",
        timestamp=_NOW,
        duration_ms=4,
        error=None,
    )


class FakeReadServices:
    def __init__(self) -> None:
        self.agent_error: Exception | None = None
        self.tenants: list[str] = []

    async def tenant_status(self, tenant_id: str) -> ACPTenantStatusReadViewV2:
        self.tenants.append(tenant_id)
        return ACPTenantStatusReadViewV2(
            enabled=True,
            websocket_enabled=False,
            http_base_url="http://acp.test",
            external_agents_config_path=None,
            agent_count=1,
            available_count=1,
            missing_env_count=1,
            active_session_count=2,
            agents=(_agent_view(),),
            sessions=(_session(),),
            recent_events=(_event(),),
        )

    async def tenant_agents(self, tenant_id: str) -> tuple[ACPAgentReadViewV2, ...]:
        self.tenants.append(tenant_id)
        return (_agent_view(),)

    async def tenant_agent(self, tenant_id: str, agent_key: str) -> ACPAgentReadViewV2:
        self.tenants.append(tenant_id)
        if self.agent_error is not None:
            raise self.agent_error
        assert agent_key == "agent-a"
        return _agent_view()

    async def tenant_sessions(self, tenant_id: str) -> tuple[ExternalACPSessionSummary, ...]:
        self.tenants.append(tenant_id)
        return (_session(),)

    async def tenant_runner_pools(self, tenant_id: str) -> tuple[ACPRunnerPoolResponse, ...]:
        self.tenants.append(tenant_id)
        return (
            ACPRunnerPoolResponse(
                id="pool-row-a",
                tenantId="tenant-a",
                clusterId="cluster-a",
                poolKey="pool-a",
                name="Pool A",
                mode="shared",
                enabled=True,
                labels={},
                capacityPolicy={},
                schedulingPolicy={},
                runnerCount=1,
                readyRunnerCount=1,
                activeSessionCount=2,
                createdAt=_NOW,
                updatedAt=None,
            ),
        )

    async def tenant_runner_instances(
        self,
        tenant_id: str,
    ) -> tuple[ACPRunnerInstanceResponse, ...]:
        self.tenants.append(tenant_id)
        return (
            ACPRunnerInstanceResponse(
                id="instance-a",
                tenantId="tenant-a",
                poolId="pool-row-a",
                runnerId="runner-a",
                status="ready",
                version="1.0.0",
                capabilities={},
                currentSessions=2,
                maxSessions=4,
                lastHeartbeatAt=_NOW,
                connectionId="connection-a",
                lastError=None,
            ),
        )


def _authority(services: FakeReadServices) -> Any:
    return SimpleNamespace(services=services)


async def test_status_handler_projects_the_application_view(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    authorize = AsyncMock()
    monkeypatch.setattr(acp_router, "require_tenant_access", authorize)
    services = FakeReadServices()

    response = await acp_router.get_tenant_acp_status(
        tenant_id="tenant-a",
        current_user=_user(),
        db=cast(Any, object()),
        acp_read=_authority(services),
    )

    assert services.tenants == ["tenant-a"]
    authorize.assert_awaited_once()
    assert response.enabled is True
    assert response.websocket_enabled is False
    assert response.http_base_url == "http://acp.test"
    assert response.agent_count == 1
    assert response.agents[0].agent_key == "agent-a"
    assert response.agents[0].env["TOKEN"].value == ACP_SECRET_UNCHANGED_SENTINEL_V2
    assert response.agents[0].missing_env == ["ENV_B"]
    assert response.sessions[0].session_id == "session-a"
    assert response.recent_events[0].action == "prompt"


async def test_agents_handler_projects_masked_agent_views(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(acp_router, "require_tenant_access", AsyncMock())
    services = FakeReadServices()

    response = await acp_router.list_tenant_external_agents(
        tenant_id="tenant-a",
        current_user=_user(),
        db=cast(Any, object()),
        acp_read=_authority(services),
    )

    assert services.tenants == ["tenant-a"]
    assert len(response) == 1
    assert response[0].id == "row-a"
    assert response[0].active_sessions == 2
    assert response[0].env["TOKEN"].has_value is True


async def test_get_agent_handler_maps_typed_not_found_to_404(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(acp_router, "require_tenant_access", AsyncMock())
    services = FakeReadServices()
    services.agent_error = ACPAgentNotFoundV2()

    with pytest.raises(HTTPException) as error:
        await acp_router.get_tenant_external_agent(
            tenant_id="tenant-a",
            agent_key="missing-agent",
            current_user=_user(),
            db=cast(Any, object()),
            acp_read=_authority(services),
        )

    assert error.value.status_code == 404
    assert error.value.detail == acp_router._("External ACP agent not found")


async def test_sessions_handler_projects_application_sessions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(acp_router, "require_tenant_access", AsyncMock())
    services = FakeReadServices()

    response = await acp_router.list_tenant_external_agent_sessions(
        tenant_id="tenant-a",
        current_user=_user(),
        db=cast(Any, object()),
        acp_read=_authority(services),
    )

    assert services.tenants == ["tenant-a"]
    assert [session.session_id for session in response] == ["session-a"]


async def test_runner_handlers_return_application_responses(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(acp_router, "require_tenant_access", AsyncMock())
    services = FakeReadServices()

    pools = await acp_router.list_tenant_acp_runner_pools(
        tenant_id="tenant-a",
        current_user=_user(),
        db=cast(Any, object()),
        acp_read=_authority(services),
    )
    instances = await acp_router.list_tenant_acp_runner_instances(
        tenant_id="tenant-a",
        current_user=_user(),
        db=cast(Any, object()),
        acp_read=_authority(services),
    )

    assert [pool.pool_key for pool in pools] == ["pool-a"]
    assert pools[0].runner_count == 1
    assert [instance.runner_id for instance in instances] == ["runner-a"]
    assert instances[0].max_sessions == 4


def test_application_settings_are_captured_for_the_public_status_shape() -> None:
    settings = ACPSettingsViewV2(
        enabled=False,
        websocket_enabled=False,
        http_base_url="http://acp.test",
        external_agents_config_path="/etc/acp.json",
    )

    assert settings.external_agents_config_path == "/etc/acp.json"
