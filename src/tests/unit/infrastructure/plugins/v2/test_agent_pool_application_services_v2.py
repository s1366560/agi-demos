"""Behavior coverage for the package-owned Agent Pool read application."""

from __future__ import annotations

from dataclasses import dataclass, field
from types import SimpleNamespace

import pytest

from plugins.business.agent.backend.builtin.agent_pool_application import (
    AgentPoolApplicationResolverV2,
    AgentPoolInstanceNotFoundV2,
    AgentPoolPaginationInvalidV2,
    AgentPoolReadApplicationV2,
    AgentPoolScopeInvalidV2,
    AgentPoolScopeV2,
    AgentPoolUnavailableV2,
)
from src.infrastructure.plugins.v2.agent_pool_read_provider import (
    AgentPoolAvailabilitySnapshotV2,
    AgentPoolInstanceSnapshotV2,
    AgentPoolReadQueryProtocolV2,
    AgentPoolStatsSnapshotV2,
)

pytestmark = pytest.mark.unit


def _snapshot(
    instance_key: str,
    *,
    tenant_id: str = "tenant-a",
    tier: str = "hot",
    status: str = "ready",
    health_status: str = "healthy",
) -> AgentPoolInstanceSnapshotV2:
    return AgentPoolInstanceSnapshotV2(
        instance_key=instance_key,
        tenant_id=tenant_id,
        project_id="project-a",
        agent_mode="chat",
        tier=tier,
        status=status,
        created_at=None,
        last_request_at=None,
        active_requests=0,
        total_requests=0,
        memory_used_mb=0.0,
        health_status=health_status,
    )


def _stats(
    *,
    total_instances: int = 3,
    prewarm_l1_count: int = 1,
) -> AgentPoolStatsSnapshotV2:
    return AgentPoolStatsSnapshotV2(
        total_instances=total_instances,
        hot_instances=1,
        warm_instances=1,
        cold_instances=1,
        ready_instances=2,
        executing_instances=1,
        unhealthy_instances=0,
        total_memory_mb=1024.0,
        used_memory_mb=512.0,
        total_cpu_cores=8.0,
        used_cpu_cores=2.0,
        prewarm_l1_count=prewarm_l1_count,
        prewarm_l2_count=0,
        prewarm_l3_count=0,
    )


@dataclass
class _StubProvider:
    available: bool = True
    enabled: bool = True
    snapshots: tuple[AgentPoolInstanceSnapshotV2, ...] = ()
    by_key: dict[str, AgentPoolInstanceSnapshotV2] = field(default_factory=dict)
    stats_value: AgentPoolStatsSnapshotV2 = field(default_factory=_stats)
    stats_calls: int = 0

    async def availability(self) -> AgentPoolAvailabilitySnapshotV2:
        return AgentPoolAvailabilitySnapshotV2(
            available=self.available,
            enabled=self.enabled,
        )

    async def instances(self) -> tuple[AgentPoolInstanceSnapshotV2, ...]:
        return self.snapshots

    async def instance(self, instance_key: str) -> AgentPoolInstanceSnapshotV2 | None:
        return self.by_key.get(instance_key)

    async def stats(self) -> AgentPoolStatsSnapshotV2:
        self.stats_calls += 1
        return self.stats_value


def _application(provider: AgentPoolReadQueryProtocolV2) -> AgentPoolReadApplicationV2:
    return AgentPoolReadApplicationV2(provider=provider)


async def test_unavailable_global_status_keeps_disabled_zero_capacity() -> None:
    view = await _application(_StubProvider(available=False, enabled=False)).pool_status(
        scope=AgentPoolScopeV2.GLOBAL,
        tenant_id=None,
    )

    assert view.enabled is False
    assert view.status == "disabled"
    assert view.total_instances == 0
    assert view.prewarm_pool == {"l1": 0, "l2": 0, "l3": 0}
    assert view.resource_usage == {
        "total_memory_mb": 0,
        "used_memory_mb": 0,
        "total_cpu_cores": 0,
        "used_cpu_cores": 0,
    }
    assert view.reason_code is None


async def test_unavailable_tenant_status_reports_initializing_without_capacity() -> None:
    view = await _application(_StubProvider(available=False, enabled=True)).pool_status(
        scope=AgentPoolScopeV2.TENANT,
        tenant_id="tenant-a",
    )

    assert view.status == "initializing"
    assert view.prewarm_pool is None
    assert view.resource_usage is None
    assert view.reason_code == "global_pool_capacity_not_available_in_tenant_scope"


async def test_tenant_status_counts_only_the_authorized_tenant_without_global_stats() -> None:
    provider = _StubProvider(
        snapshots=(
            _snapshot("a-hot", tenant_id="tenant-a", tier="hot"),
            _snapshot("a-unhealthy", tenant_id="tenant-a", health_status="unhealthy"),
            _snapshot("b-cold", tenant_id="tenant-b", tier="cold"),
        )
    )

    view = await _application(provider).pool_status(
        scope=AgentPoolScopeV2.TENANT,
        tenant_id="tenant-a",
    )

    assert view.total_instances == 2
    assert view.hot_instances == 2
    assert view.cold_instances == 0
    assert view.unhealthy_instances == 1
    assert view.prewarm_pool is None
    assert view.resource_usage is None
    assert provider.stats_calls == 0


async def test_global_status_maps_global_stats_and_prewarm_capacity() -> None:
    provider = _StubProvider(stats_value=_stats(total_instances=4, prewarm_l1_count=2))

    view = await _application(provider).pool_status(
        scope=AgentPoolScopeV2.GLOBAL,
        tenant_id=None,
    )

    assert view.enabled is True
    assert view.status == "running"
    assert view.total_instances == 4
    assert view.prewarm_pool == {"l1": 2, "l2": 0, "l3": 0}
    assert view.tenant_id is None
    assert provider.stats_calls == 1


async def test_list_filters_tenant_tier_and_status_before_pagination() -> None:
    provider = _StubProvider(
        snapshots=(
            _snapshot("a-hot", tenant_id="tenant-a", tier="hot", status="ready"),
            _snapshot("a-cold", tenant_id="tenant-a", tier="cold", status="ready"),
            _snapshot("a-paused", tenant_id="tenant-a", tier="hot", status="paused"),
            _snapshot("b-hot", tenant_id="tenant-b", tier="hot", status="ready"),
        )
    )

    view = await _application(provider).list_instances(
        scope=AgentPoolScopeV2.TENANT,
        tenant_id="tenant-a",
        tier="hot",
        status="ready",
        page=1,
        page_size=10,
    )

    assert view.total == 1
    assert [item.instance_key for item in view.instances] == ["a-hot"]
    assert view.resolved_scope == "tenant"
    assert view.tenant_id == "tenant-a"


async def test_list_paginates_after_scope_filtering() -> None:
    provider = _StubProvider(snapshots=tuple(_snapshot(f"a-{index}") for index in range(3)))

    view = await _application(provider).list_instances(
        scope=AgentPoolScopeV2.TENANT,
        tenant_id="tenant-a",
        tier=None,
        status=None,
        page=2,
        page_size=2,
    )

    assert view.total == 3
    assert [item.instance_key for item in view.instances] == ["a-2"]


async def test_list_fails_closed_when_the_pool_manager_is_absent() -> None:
    with pytest.raises(AgentPoolUnavailableV2):
        await _application(_StubProvider(available=False)).list_instances(
            scope=AgentPoolScopeV2.GLOBAL,
            tenant_id=None,
            tier=None,
            status=None,
            page=1,
            page_size=20,
        )


async def test_instance_hides_cross_tenant_and_missing_instances() -> None:
    provider = _StubProvider(by_key={"cross": _snapshot("cross", tenant_id="tenant-b")})
    application = _application(provider)

    with pytest.raises(AgentPoolInstanceNotFoundV2):
        await application.instance(
            scope=AgentPoolScopeV2.TENANT,
            tenant_id="tenant-a",
            instance_key="cross",
        )
    with pytest.raises(AgentPoolInstanceNotFoundV2):
        await application.instance(
            scope=AgentPoolScopeV2.GLOBAL,
            tenant_id=None,
            instance_key="missing",
        )


async def test_reads_reject_inconsistent_scope_and_pagination() -> None:
    application = _application(_StubProvider())

    with pytest.raises(AgentPoolScopeInvalidV2):
        await application.pool_status(scope=AgentPoolScopeV2.GLOBAL, tenant_id="tenant-a")
    with pytest.raises(AgentPoolScopeInvalidV2):
        await application.list_instances(
            scope=AgentPoolScopeV2.TENANT,
            tenant_id=None,
            tier=None,
            status=None,
            page=1,
            page_size=20,
        )
    with pytest.raises(AgentPoolPaginationInvalidV2):
        await application.list_instances(
            scope=AgentPoolScopeV2.GLOBAL,
            tenant_id=None,
            tier=None,
            status=None,
            page=0,
            page_size=20,
        )


def test_resolver_binds_one_provider_query_per_operation() -> None:
    built: list[object] = []

    class _Factory:
        def build(self, operation: object) -> _StubProvider:
            built.append(operation)
            return _StubProvider()

    operation = SimpleNamespace()
    services = AgentPoolApplicationResolverV2(provider=_Factory()).resolve(operation)

    assert built == [operation]
    assert isinstance(services.read.provider, _StubProvider)
