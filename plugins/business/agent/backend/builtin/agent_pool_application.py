"""Package-owned application seam for read-only Agent Pool projections."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from enum import Enum
from typing import Any, Protocol, runtime_checkable

from src.infrastructure.plugins.v2.agent_pool_read_provider import (
    AGENT_POOL_READ_PROVIDER_INJECT_V2,
    AgentPoolInstanceSnapshotV2,
    AgentPoolReadQueryFactoryProtocolV2,
    AgentPoolReadQueryProtocolV2,
    AgentPoolStatsSnapshotV2,
)
from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

AGENT_POOL_APPLICATION_MODULE_V2 = "builtin://memstack/application/agent-pool-read-services"
AGENT_POOL_APPLICATION_SERVICE_V2 = "service:application.agent-pool-read-services"

_TENANT_CAPACITY_REASON_V2 = "global_pool_capacity_not_available_in_tenant_scope"
_EMPTY_PREWARM_V2: Mapping[str, int] = {"l1": 0, "l2": 0, "l3": 0}
_EMPTY_RESOURCE_V2: Mapping[str, Any] = {
    "total_memory_mb": 0,
    "used_memory_mb": 0,
    "total_cpu_cores": 0,
    "used_cpu_cores": 0,
}


class AgentPoolApplicationErrorV2(RuntimeError):
    """Base failure for the Agent Pool read application seam."""


class AgentPoolUnavailableV2(AgentPoolApplicationErrorV2):
    """The pinned generation does not expose an Agent Pool manager."""


class AgentPoolInstanceNotFoundV2(AgentPoolApplicationErrorV2):
    """The requested instance is missing or outside the resolved scope."""


class AgentPoolScopeInvalidV2(AgentPoolApplicationErrorV2):
    """The resolved administrative scope and tenant binding disagree."""


class AgentPoolPaginationInvalidV2(AgentPoolApplicationErrorV2):
    """The requested page is outside the public pagination contract."""


class AgentPoolScopeV2(str, Enum):
    """Disclosure boundary accepted from the resolved HTTP authority."""

    GLOBAL = "global"
    TENANT = "tenant"


@dataclass(frozen=True, kw_only=True)
class AgentPoolInstanceViewV2:
    """Instance projection with exactly the public field set."""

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
class AgentPoolStatusViewV2:
    """Pool status projection with exactly the public field set."""

    enabled: bool
    status: str
    total_instances: int
    hot_instances: int
    warm_instances: int
    cold_instances: int
    ready_instances: int
    executing_instances: int
    unhealthy_instances: int
    prewarm_pool: Mapping[str, int] | None
    resource_usage: Mapping[str, Any] | None
    resolved_scope: str
    tenant_id: str | None
    reason_code: str | None


@dataclass(frozen=True, kw_only=True)
class AgentPoolInstanceListViewV2:
    """Paged instance list projection with the resolved disclosure boundary."""

    instances: tuple[AgentPoolInstanceViewV2, ...]
    total: int
    page: int
    page_size: int
    resolved_scope: str
    tenant_id: str | None


@dataclass(frozen=True, kw_only=True)
class AgentPoolReadApplicationV2:
    """Map host-owned pool snapshots onto the stable public read projections."""

    provider: AgentPoolReadQueryProtocolV2

    async def pool_status(
        self,
        *,
        scope: AgentPoolScopeV2,
        tenant_id: str | None,
    ) -> AgentPoolStatusViewV2:
        _require_scope_v2(scope=scope, tenant_id=tenant_id)
        availability = await self.provider.availability()
        if not availability.available:
            return _empty_status_v2(
                enabled=availability.enabled,
                scope=scope,
                tenant_id=tenant_id,
            )
        if scope is AgentPoolScopeV2.TENANT:
            instances = _scoped_instances_v2(
                await self.provider.instances(),
                tenant_id=tenant_id,
            )
            return AgentPoolStatusViewV2(
                enabled=True,
                status="running",
                total_instances=len(instances),
                hot_instances=sum(item.tier == "hot" for item in instances),
                warm_instances=sum(item.tier == "warm" for item in instances),
                cold_instances=sum(item.tier == "cold" for item in instances),
                ready_instances=sum(item.status == "ready" for item in instances),
                executing_instances=sum(item.status == "executing" for item in instances),
                unhealthy_instances=sum(item.health_status == "unhealthy" for item in instances),
                prewarm_pool=None,
                resource_usage=None,
                resolved_scope=scope.value,
                tenant_id=tenant_id,
                reason_code=_TENANT_CAPACITY_REASON_V2,
            )
        stats = await self.provider.stats()
        return _global_status_v2(stats)

    async def list_instances(
        self,
        *,
        scope: AgentPoolScopeV2,
        tenant_id: str | None,
        tier: str | None,
        status: str | None,
        page: int,
        page_size: int,
    ) -> AgentPoolInstanceListViewV2:
        _require_scope_v2(scope=scope, tenant_id=tenant_id)
        _require_pagination_v2(page=page, page_size=page_size)
        await self._require_available_v2()
        instances = _scoped_instances_v2(
            await self.provider.instances(),
            tenant_id=tenant_id if scope is AgentPoolScopeV2.TENANT else None,
        )
        filtered = tuple(
            item
            for item in instances
            if (tier is None or item.tier == tier) and (status is None or item.status == status)
        )
        total = len(filtered)
        start = (page - 1) * page_size
        return AgentPoolInstanceListViewV2(
            instances=tuple(
                _instance_view_v2(item) for item in filtered[start : start + page_size]
            ),
            total=total,
            page=page,
            page_size=page_size,
            resolved_scope=scope.value,
            tenant_id=tenant_id,
        )

    async def instance(
        self,
        *,
        scope: AgentPoolScopeV2,
        tenant_id: str | None,
        instance_key: str,
    ) -> AgentPoolInstanceViewV2:
        _require_scope_v2(scope=scope, tenant_id=tenant_id)
        await self._require_available_v2()
        snapshot = await self.provider.instance(instance_key)
        if snapshot is None or not _matches_scope_v2(
            snapshot,
            scope=scope,
            tenant_id=tenant_id,
        ):
            raise AgentPoolInstanceNotFoundV2()
        return _instance_view_v2(snapshot)

    async def _require_available_v2(self) -> None:
        availability = await self.provider.availability()
        if not availability.available:
            raise AgentPoolUnavailableV2()


@dataclass(frozen=True, kw_only=True)
class AgentPoolApplicationServicesV2:
    """Operation-owned read application consumed by the HTTP authority."""

    read: AgentPoolReadApplicationV2


@runtime_checkable
class AgentPoolApplicationResolverProtocolV2(Protocol):
    """Resolve Agent Pool application services through declared aliases."""

    def resolve(self, operation: OperationContextV2) -> AgentPoolApplicationServicesV2: ...


@dataclass(frozen=True, kw_only=True)
class AgentPoolApplicationResolverV2:
    """Consumer that never imports or selects the concrete read Provider."""

    provider: AgentPoolReadQueryFactoryProtocolV2

    def resolve(self, operation: OperationContextV2) -> AgentPoolApplicationServicesV2:
        return AgentPoolApplicationServicesV2(
            read=AgentPoolReadApplicationV2(provider=self.provider.build(operation))
        )


def _empty_status_v2(
    *,
    enabled: bool,
    scope: AgentPoolScopeV2,
    tenant_id: str | None,
) -> AgentPoolStatusViewV2:
    tenant_scoped = scope is AgentPoolScopeV2.TENANT
    return AgentPoolStatusViewV2(
        enabled=enabled,
        status="initializing" if enabled else "disabled",
        total_instances=0,
        hot_instances=0,
        warm_instances=0,
        cold_instances=0,
        ready_instances=0,
        executing_instances=0,
        unhealthy_instances=0,
        prewarm_pool=None if tenant_scoped else dict(_EMPTY_PREWARM_V2),
        resource_usage=None if tenant_scoped else dict(_EMPTY_RESOURCE_V2),
        resolved_scope=scope.value,
        tenant_id=tenant_id,
        reason_code=_TENANT_CAPACITY_REASON_V2 if tenant_scoped else None,
    )


def _global_status_v2(stats: AgentPoolStatsSnapshotV2) -> AgentPoolStatusViewV2:
    return AgentPoolStatusViewV2(
        enabled=True,
        status="running",
        total_instances=stats.total_instances,
        hot_instances=stats.hot_instances,
        warm_instances=stats.warm_instances,
        cold_instances=stats.cold_instances,
        ready_instances=stats.ready_instances,
        executing_instances=stats.executing_instances,
        unhealthy_instances=stats.unhealthy_instances,
        prewarm_pool={
            "l1": stats.prewarm_l1_count,
            "l2": stats.prewarm_l2_count,
            "l3": stats.prewarm_l3_count,
        },
        resource_usage={
            "total_memory_mb": stats.total_memory_mb,
            "used_memory_mb": stats.used_memory_mb,
            "total_cpu_cores": stats.total_cpu_cores,
            "used_cpu_cores": stats.used_cpu_cores,
        },
        resolved_scope=AgentPoolScopeV2.GLOBAL.value,
        tenant_id=None,
        reason_code=None,
    )


def _instance_view_v2(snapshot: AgentPoolInstanceSnapshotV2) -> AgentPoolInstanceViewV2:
    return AgentPoolInstanceViewV2(
        instance_key=snapshot.instance_key,
        tenant_id=snapshot.tenant_id,
        project_id=snapshot.project_id,
        agent_mode=snapshot.agent_mode,
        tier=snapshot.tier,
        status=snapshot.status,
        created_at=snapshot.created_at,
        last_request_at=snapshot.last_request_at,
        active_requests=snapshot.active_requests,
        total_requests=snapshot.total_requests,
        memory_used_mb=snapshot.memory_used_mb,
        health_status=snapshot.health_status,
    )


def _scoped_instances_v2(
    instances: tuple[AgentPoolInstanceSnapshotV2, ...],
    *,
    tenant_id: str | None,
) -> tuple[AgentPoolInstanceSnapshotV2, ...]:
    if tenant_id is None:
        return instances
    return tuple(item for item in instances if item.tenant_id == tenant_id)


def _matches_scope_v2(
    snapshot: AgentPoolInstanceSnapshotV2,
    *,
    scope: AgentPoolScopeV2,
    tenant_id: str | None,
) -> bool:
    if scope is AgentPoolScopeV2.GLOBAL:
        return True
    return snapshot.tenant_id == tenant_id


def _require_scope_v2(
    *,
    scope: AgentPoolScopeV2,
    tenant_id: str | None,
) -> None:
    if scope is AgentPoolScopeV2.GLOBAL:
        if tenant_id is not None:
            raise AgentPoolScopeInvalidV2()
        return
    if not tenant_id:
        raise AgentPoolScopeInvalidV2()


def _require_pagination_v2(*, page: int, page_size: int) -> None:
    if page < 1 or page_size < 1 or page_size > 100:
        raise AgentPoolPaginationInvalidV2()


def _apply_agent_pool_application_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    if config.get("strategy") != "operation-scoped-provider":
        raise ValueError(
            "agent-pool application resolver requires strategy operation-scoped-provider"
        )
    provider = context.require(AGENT_POOL_READ_PROVIDER_INJECT_V2)
    if not isinstance(provider, AgentPoolReadQueryFactoryProtocolV2):
        raise RuntimeV2Error(
            "invalid_agent_pool_read_provider",
            "agent-pool read provider inject does not implement the factory contract",
        )
    _ = context.provide(
        AGENT_POOL_APPLICATION_SERVICE_V2,
        AgentPoolApplicationResolverV2(provider=provider),
        label="agent-pool-read-application",
    )


def agent_pool_application_definition_v2() -> PluginDefinitionV2:
    """Return the Agent Pool read application Consumer."""
    return PluginDefinitionV2(
        module_ref=AGENT_POOL_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(AGENT_POOL_APPLICATION_MODULE_V2),
        apply=_apply_agent_pool_application_v2,
    )


__all__ = [
    "AGENT_POOL_APPLICATION_MODULE_V2",
    "AGENT_POOL_APPLICATION_SERVICE_V2",
    "AgentPoolApplicationErrorV2",
    "AgentPoolApplicationResolverProtocolV2",
    "AgentPoolApplicationResolverV2",
    "AgentPoolApplicationServicesV2",
    "AgentPoolInstanceListViewV2",
    "AgentPoolInstanceNotFoundV2",
    "AgentPoolInstanceViewV2",
    "AgentPoolPaginationInvalidV2",
    "AgentPoolReadApplicationV2",
    "AgentPoolScopeInvalidV2",
    "AgentPoolScopeV2",
    "AgentPoolStatusViewV2",
    "AgentPoolUnavailableV2",
    "agent_pool_application_definition_v2",
]
