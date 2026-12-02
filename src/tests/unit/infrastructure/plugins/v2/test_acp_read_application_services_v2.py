"""Application-seam coverage for tenant ACP read models."""

from __future__ import annotations

from datetime import UTC, datetime
from typing import Any

import pytest

from plugins.business.agent.backend.builtin.acp_application import (
    ACP_SECRET_UNCHANGED_SENTINEL_V2,
    ACPAgentNotFoundV2,
    ACPReadApplicationServicesV2,
    ACPSettingsViewV2,
    stored_config_values_for_response_v2,
)
from src.infrastructure.acp.client import (
    ExternalACPAgentSummary,
    ExternalACPOperationEvent,
    ExternalACPSessionSummary,
)
from src.infrastructure.plugins.v2.acp_provider import (
    ACPAgentConfigViewV2,
    ACPRunnerInstanceViewV2,
    ACPRunnerPoolViewV2,
    ACPTenantAgentsViewV2,
)

pytestmark = pytest.mark.unit

_NOW = datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC)


def _config(
    *,
    agent_key: str = "agent-a",
    enabled: bool = True,
    env: dict[str, Any] | None = None,
) -> ACPAgentConfigViewV2:
    return ACPAgentConfigViewV2(
        id=f"row-{agent_key}",
        agent_key=agent_key,
        name=f"Agent {agent_key}",
        transport="stdio",
        command="acp-agent",
        args=("-x",),
        url=None,
        env=env or {},
        headers={},
        runner_pool_key="pool-a",
        required_labels={"runtime": "python"},
        cwd_policy={"mode": "project"},
        enabled=enabled,
        created_at=_NOW,
        updated_at=None,
    )


def _summary(
    *,
    agent_key: str = "agent-a",
    available: bool = True,
    missing_env: list[str] | None = None,
) -> ExternalACPAgentSummary:
    return ExternalACPAgentSummary(
        id=agent_key,
        name=f"Agent {agent_key}",
        transport="stdio",
        available=available,
        missing_env=missing_env or [],
        enabled=True,
        source="tenant",
        active_sessions=2,
        total_sessions=5,
        prompt_count=7,
        update_count=9,
        last_latency_ms=11,
        last_error=None,
        last_activity=_NOW,
    )


class FakeReadProvider:
    def __init__(
        self,
        *,
        configs: tuple[ACPAgentConfigViewV2, ...] = (),
        summaries: tuple[ExternalACPAgentSummary, ...] = (),
    ) -> None:
        self.configs = configs
        self.summaries = summaries
        self.pools: tuple[ACPRunnerPoolViewV2, ...] = ()
        self.instances: tuple[ACPRunnerInstanceViewV2, ...] = ()
        self.sessions: tuple[ExternalACPSessionSummary, ...] = ()
        self.events: tuple[ExternalACPOperationEvent, ...] = ()
        self.refresh_calls: list[str] = []

    async def get_agent_config(
        self,
        tenant_id: str,
        agent_key: str,
    ) -> ACPAgentConfigViewV2 | None:
        _ = tenant_id
        return next((config for config in self.configs if config.agent_key == agent_key), None)

    async def refresh_tenant_agents(self, tenant_id: str) -> ACPTenantAgentsViewV2:
        self.refresh_calls.append(tenant_id)
        return ACPTenantAgentsViewV2(agents=self.configs, summaries=self.summaries)

    async def list_sessions(
        self,
        tenant_id: str,
    ) -> tuple[ExternalACPSessionSummary, ...]:
        _ = tenant_id
        return self.sessions

    async def list_recent_events(
        self,
        tenant_id: str,
    ) -> tuple[ExternalACPOperationEvent, ...]:
        _ = tenant_id
        return self.events

    async def list_runner_pools(self, tenant_id: str) -> tuple[ACPRunnerPoolViewV2, ...]:
        _ = tenant_id
        return self.pools

    async def list_runner_instances(
        self,
        tenant_id: str,
    ) -> tuple[ACPRunnerInstanceViewV2, ...]:
        _ = tenant_id
        return self.instances


def _services(provider: FakeReadProvider) -> ACPReadApplicationServicesV2:
    return ACPReadApplicationServicesV2(
        provider=provider,
        settings=ACPSettingsViewV2(
            enabled=True,
            websocket_enabled=False,
            http_base_url="http://acp.test",
            external_agents_config_path="/etc/acp.json",
        ),
    )


@pytest.mark.parametrize(
    ("raw_value", "expected"),
    [
        ({"type": "env_ref", "value": "PATH"}, ("env_ref", "PATH", True)),
        (
            {"type": "secret", "value": "ciphertext"},
            ("secret", ACP_SECRET_UNCHANGED_SENTINEL_V2, True),
        ),
        ({"type": "secret", "value": ""}, ("secret", None, False)),
        ({"type": "unknown", "value": "x"}, None),
        ("not-a-mapping", None),
    ],
)
def test_stored_config_values_are_masked(
    raw_value: object,
    expected: tuple[str, str | None, bool] | None,
) -> None:
    masked = stored_config_values_for_response_v2({"ENTRY": raw_value})

    if expected is None:
        assert masked == {}
        return
    entry = masked["ENTRY"]
    assert (entry.type, entry.value, entry.has_value) == expected


async def test_tenant_status_aggregates_agents_and_runtime_snapshot() -> None:
    provider = FakeReadProvider(
        configs=(_config(agent_key="agent-a"), _config(agent_key="agent-b", enabled=False)),
        summaries=(
            _summary(agent_key="agent-a", missing_env=["TOKEN"]),
            _summary(agent_key="agent-b", available=False, missing_env=[]),
        ),
    )
    provider.sessions = (
        ExternalACPSessionSummary(
            session_id="session-a",
            remote_session_id="remote-a",
            agent_id="agent-a",
            owner_user_id="user-a",
            tenant_id="tenant-a",
            created_at=_NOW,
            last_activity=_NOW,
        ),
    )
    provider.events = (
        ExternalACPOperationEvent(
            tenant_id="tenant-a",
            agent_id="agent-a",
            action="prompt",
            status="success",
            timestamp=_NOW,
            duration_ms=4,
            error=None,
        ),
    )

    status = await _services(provider).tenant_status("tenant-a")

    assert provider.refresh_calls == ["tenant-a"]
    assert status.enabled is True
    assert status.websocket_enabled is False
    assert status.http_base_url == "http://acp.test"
    assert status.external_agents_config_path == "/etc/acp.json"
    assert status.agent_count == 2
    assert status.available_count == 1
    assert status.missing_env_count == 1
    assert status.active_session_count == 4
    assert [agent.agent_key for agent in status.agents] == ["agent-a", "agent-b"]
    assert status.agents[0].available is True
    assert status.agents[1].available is False
    assert [session.session_id for session in status.sessions] == ["session-a"]
    assert [event.action for event in status.recent_events] == ["prompt"]


async def test_tenant_agent_merges_the_refreshed_summary() -> None:
    provider = FakeReadProvider(
        configs=(_config(env={"TOKEN": {"type": "secret", "value": "ciphertext"}}),),
        summaries=(_summary(),),
    )

    agent = await _services(provider).tenant_agent("tenant-a", "agent-a")

    assert agent.id == "row-agent-a"
    assert agent.agent_key == "agent-a"
    assert agent.args == ("-x",)
    assert agent.runner_pool_key == "pool-a"
    assert agent.required_labels == {"runtime": "python"}
    assert agent.env["TOKEN"].value == ACP_SECRET_UNCHANGED_SENTINEL_V2
    assert agent.env["TOKEN"].has_value is True
    assert agent.source == "tenant"
    assert agent.active_sessions == 2
    assert agent.last_latency_ms == 11


async def test_tenant_agent_defaults_to_configuration_availability_without_summary() -> None:
    provider = FakeReadProvider(configs=(_config(enabled=True),), summaries=())

    agent = await _services(provider).tenant_agent("tenant-a", "agent-a")

    assert agent.source == "tenant"
    assert agent.available is True
    assert agent.active_sessions == 0
    assert agent.last_activity is None


async def test_tenant_agent_raises_typed_error_for_unknown_agent() -> None:
    provider = FakeReadProvider()

    with pytest.raises(ACPAgentNotFoundV2):
        await _services(provider).tenant_agent("tenant-a", "missing-agent")

    assert provider.refresh_calls == []


async def test_tenant_sessions_refresh_runtime_configuration_before_listing() -> None:
    provider = FakeReadProvider()

    sessions = await _services(provider).tenant_sessions("tenant-a")

    assert sessions == ()
    assert provider.refresh_calls == ["tenant-a"]


async def test_tenant_runner_pools_aggregate_instance_capacity() -> None:
    provider = FakeReadProvider()
    provider.pools = (
        ACPRunnerPoolViewV2(
            id="pool-row-a",
            tenant_id="tenant-a",
            cluster_id="cluster-a",
            pool_key="pool-a",
            name="Pool A",
            mode="shared",
            enabled=True,
            labels={"region": "cn"},
            capacity_policy={"max": 4},
            scheduling_policy={"spread": True},
            created_at=_NOW,
            updated_at=None,
        ),
    )
    provider.instances = (
        ACPRunnerInstanceViewV2(
            id="instance-a",
            tenant_id="tenant-a",
            pool_id="pool-row-a",
            runner_id="runner-a",
            status="ready",
            version="1.0.0",
            capabilities={"agents": 2},
            current_sessions=2,
            max_sessions=4,
            last_heartbeat_at=_NOW,
            connection_id="connection-a",
            last_error=None,
        ),
        ACPRunnerInstanceViewV2(
            id="instance-b",
            tenant_id="tenant-a",
            pool_id="pool-row-a",
            runner_id="runner-b",
            status="offline",
            version=None,
            capabilities={},
            current_sessions=1,
            max_sessions=2,
            last_heartbeat_at=None,
            connection_id=None,
            last_error="lost",
        ),
        ACPRunnerInstanceViewV2(
            id="instance-other",
            tenant_id="tenant-a",
            pool_id="pool-row-b",
            runner_id="runner-c",
            status="ready",
            version=None,
            capabilities={},
            current_sessions=5,
            max_sessions=5,
            last_heartbeat_at=None,
            connection_id=None,
            last_error=None,
        ),
    )

    pools = await _services(provider).tenant_runner_pools("tenant-a")

    assert len(pools) == 1
    pool = pools[0]
    assert pool.id == "pool-row-a"
    assert pool.pool_key == "pool-a"
    assert pool.runner_count == 2
    assert pool.ready_runner_count == 1
    assert pool.active_session_count == 3
    assert pool.labels == {"region": "cn"}
    assert pool.capacity_policy == {"max": 4}
    assert pool.scheduling_policy == {"spread": True}


async def test_tenant_runner_instances_project_the_public_shape() -> None:
    provider = FakeReadProvider()
    provider.instances = (
        ACPRunnerInstanceViewV2(
            id="instance-a",
            tenant_id="tenant-a",
            pool_id="pool-row-a",
            runner_id="runner-a",
            status="ready",
            version="1.0.0",
            capabilities={"agents": 2},
            current_sessions=2,
            max_sessions=4,
            last_heartbeat_at=_NOW,
            connection_id="connection-a",
            last_error=None,
        ),
    )

    instances = await _services(provider).tenant_runner_instances("tenant-a")

    assert len(instances) == 1
    instance = instances[0]
    assert instance.id == "instance-a"
    assert instance.pool_id == "pool-row-a"
    assert instance.runner_id == "runner-a"
    assert instance.current_sessions == 2
    assert instance.max_sessions == 4
    assert instance.capabilities == {"agents": 2}
