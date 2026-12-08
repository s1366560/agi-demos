"""Generation-owned read seam for Agent Pool HTTP projections."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Protocol, runtime_checkable

from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

if TYPE_CHECKING:
    from src.infrastructure.agent.pool.manager import AgentPoolManager
    from src.infrastructure.agent.pool.types import PoolStats

AGENT_POOL_READ_PROVIDER_MODULE_V2 = "builtin://memstack/persistence/agent-pool-read-provider"
AGENT_POOL_READ_PROVIDER_SERVICE_V2 = "service:persistence.agent-pool-read-provider"
AGENT_POOL_READ_PROVIDER_INJECT_V2 = "provider"


@dataclass(frozen=True, kw_only=True)
class AgentPoolAvailabilitySnapshotV2:
    """Whether the pinned generation currently publishes an Agent Pool manager."""

    available: bool
    enabled: bool


@dataclass(frozen=True, kw_only=True)
class AgentPoolInstanceSnapshotV2:
    """Immutable host projection of one live pool instance."""

    instance_key: str
    tenant_id: str
    project_id: str
    agent_mode: str
    tier: str
    status: str
    created_at: str | None
    last_request_at: str | None
    active_requests: int
    total_requests: int
    memory_used_mb: float
    health_status: str


@dataclass(frozen=True, kw_only=True)
class AgentPoolStatsSnapshotV2:
    """Immutable host projection of the global pool statistics."""

    total_instances: int
    hot_instances: int
    warm_instances: int
    cold_instances: int
    ready_instances: int
    executing_instances: int
    unhealthy_instances: int
    total_memory_mb: float
    used_memory_mb: float
    total_cpu_cores: float
    used_cpu_cores: float
    prewarm_l1_count: int
    prewarm_l2_count: int
    prewarm_l3_count: int


@runtime_checkable
class AgentPoolReadQueryProtocolV2(Protocol):
    """Read-only manager projections exposed to the application Consumer."""

    async def availability(self) -> AgentPoolAvailabilitySnapshotV2: ...

    async def instances(self) -> tuple[AgentPoolInstanceSnapshotV2, ...]: ...

    async def instance(self, instance_key: str) -> AgentPoolInstanceSnapshotV2 | None: ...

    async def stats(self) -> AgentPoolStatsSnapshotV2: ...


@runtime_checkable
class AgentPoolReadQueryFactoryProtocolV2(Protocol):
    """Provider contract hiding manager ownership from the application."""

    def build(self, operation: OperationContextV2) -> AgentPoolReadQueryProtocolV2: ...


def agent_pool_instance_snapshot_v2(
    instance_key: str,
    instance: Any,  # noqa: ANN401 - manager-owned live object, not a stable protocol
) -> AgentPoolInstanceSnapshotV2:
    """Project one manager-owned instance without exposing its mutable state."""
    metrics = getattr(instance, "_metrics", None)
    health_check = getattr(instance, "_last_health_check", None)
    health_status = getattr(health_check, "status", None)
    return AgentPoolInstanceSnapshotV2(
        instance_key=instance_key,
        tenant_id=str(instance.config.tenant_id),
        project_id=str(instance.config.project_id),
        agent_mode=str(instance.config.agent_mode),
        tier=str(instance.config.tier.value),
        status=str(instance.status.value),
        created_at=instance.created_at.isoformat() if instance.created_at else None,
        last_request_at=(
            instance.last_request_at.isoformat() if instance.last_request_at else None
        ),
        active_requests=int(metrics.active_requests) if metrics is not None else 0,
        total_requests=int(metrics.total_requests) if metrics is not None else 0,
        memory_used_mb=float(metrics.memory_used_mb) if metrics is not None else 0.0,
        health_status=str(getattr(health_status, "value", "unknown")),
    )


def agent_pool_stats_snapshot_v2(stats: PoolStats) -> AgentPoolStatsSnapshotV2:
    """Project one global PoolStats value without exposing manager internals."""
    return AgentPoolStatsSnapshotV2(
        total_instances=stats.total_instances,
        hot_instances=stats.hot_instances,
        warm_instances=stats.warm_instances,
        cold_instances=stats.cold_instances,
        ready_instances=stats.ready_instances,
        executing_instances=stats.executing_instances,
        unhealthy_instances=stats.unhealthy_instances,
        total_memory_mb=stats.total_memory_mb,
        used_memory_mb=stats.used_memory_mb,
        total_cpu_cores=stats.total_cpu_cores,
        used_cpu_cores=stats.used_cpu_cores,
        prewarm_l1_count=stats.prewarm_l1_count,
        prewarm_l2_count=stats.prewarm_l2_count,
        prewarm_l3_count=stats.prewarm_l3_count,
    )


async def agent_pool_manager_optional_v2() -> AgentPoolManager | None:
    """Resolve the generation-owned manager, preserving the disabled-entry contract."""
    from src.infrastructure.agent.pool.runtime_resolver import (
        agent_pool_manager_v2_from_current_generation,
    )

    try:
        return agent_pool_manager_v2_from_current_generation()
    except RuntimeV2Error as exc:
        if exc.code == "missing_service":
            # Disabled pool entries do not publish a service in this generation.
            # Keep that absence authoritative instead of using the legacy adapter.
            return None
        if exc.code != "generation_not_pinned":
            raise

    # Isolated unit tests and legacy callers without a generation boundary may
    # temporarily retain the process-global adapter. Production requests are
    # pinned and therefore never reach this compatibility branch.
    from src.configuration.config import get_settings

    if not get_settings().agent_pool_enabled:
        return None
    try:
        from src.infrastructure.agent.pool.integration.session_adapter import (
            get_global_adapter,
        )

        adapter = await get_global_adapter()
        return adapter.pool_manager
    except Exception:
        pass

    return None


class GenerationAgentPoolReadQueryV2:
    """Operation-scoped read query that resolves the pinned manager exactly once."""

    def __init__(self) -> None:
        self._resolved = False
        self._manager: AgentPoolManager | None = None

    async def _manager_v2(self) -> AgentPoolManager | None:
        if not self._resolved:
            self._manager = await agent_pool_manager_optional_v2()
            self._resolved = True
        return self._manager

    async def availability(self) -> AgentPoolAvailabilitySnapshotV2:
        manager = await self._manager_v2()
        if manager is not None:
            return AgentPoolAvailabilitySnapshotV2(available=True, enabled=True)
        from src.configuration.config import get_settings

        return AgentPoolAvailabilitySnapshotV2(
            available=False,
            enabled=bool(get_settings().agent_pool_enabled),
        )

    async def instances(self) -> tuple[AgentPoolInstanceSnapshotV2, ...]:
        manager = await self._manager_v2()
        if manager is None:
            return ()
        return tuple(
            agent_pool_instance_snapshot_v2(instance_key, instance)
            for instance_key, instance in manager._instances.items()
        )

    async def instance(self, instance_key: str) -> AgentPoolInstanceSnapshotV2 | None:
        manager = await self._manager_v2()
        if manager is None:
            return None
        instance = manager._instances.get(instance_key)
        if instance is None:
            return None
        return agent_pool_instance_snapshot_v2(instance_key, instance)

    async def stats(self) -> AgentPoolStatsSnapshotV2:
        from src.infrastructure.agent.pool.types import PoolStats

        manager = await self._manager_v2()
        if manager is None:
            return agent_pool_stats_snapshot_v2(PoolStats())
        return agent_pool_stats_snapshot_v2(manager.get_stats())


@dataclass(frozen=True, kw_only=True)
class AgentPoolReadQueryFactoryV2:
    """Build one operation-owned read query without selecting a manager."""

    strategy: str

    def build(self, operation: OperationContextV2) -> AgentPoolReadQueryProtocolV2:
        _ = operation
        return GenerationAgentPoolReadQueryV2()


def _apply_agent_pool_read_provider_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    strategy = config.get("strategy")
    if strategy != "operation-scoped":
        raise ValueError("agent-pool read provider requires strategy operation-scoped")
    _ = context.provide(
        AGENT_POOL_READ_PROVIDER_SERVICE_V2,
        AgentPoolReadQueryFactoryV2(strategy=strategy),
        label="agent-pool-read-provider",
    )


def agent_pool_read_provider_definition_v2() -> PluginDefinitionV2:
    """Return the Agent Pool read Provider definition."""
    return PluginDefinitionV2(
        module_ref=AGENT_POOL_READ_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(AGENT_POOL_READ_PROVIDER_MODULE_V2),
        apply=_apply_agent_pool_read_provider_v2,
    )


__all__ = [
    "AGENT_POOL_READ_PROVIDER_INJECT_V2",
    "AGENT_POOL_READ_PROVIDER_MODULE_V2",
    "AGENT_POOL_READ_PROVIDER_SERVICE_V2",
    "AgentPoolAvailabilitySnapshotV2",
    "AgentPoolInstanceSnapshotV2",
    "AgentPoolReadQueryFactoryProtocolV2",
    "AgentPoolReadQueryFactoryV2",
    "AgentPoolReadQueryProtocolV2",
    "AgentPoolStatsSnapshotV2",
    "GenerationAgentPoolReadQueryV2",
    "agent_pool_instance_snapshot_v2",
    "agent_pool_manager_optional_v2",
    "agent_pool_read_provider_definition_v2",
    "agent_pool_stats_snapshot_v2",
]
