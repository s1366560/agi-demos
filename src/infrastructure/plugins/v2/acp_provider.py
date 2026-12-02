"""Generation-owned read seam for tenant-scoped ACP configuration and runners."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Protocol, runtime_checkable

from sqlalchemy.ext.asyncio import AsyncSession

from src.infrastructure.acp.client import (
    ExternalACPAgentService,
    ExternalACPAgentSummary,
    ExternalACPOperationEvent,
    ExternalACPSessionSummary,
    get_external_agent_service,
)
from src.infrastructure.acp.tenant_config import runtime_config_from_row
from src.infrastructure.adapters.secondary.persistence.models import (
    ACPExternalAgentConfigModel,
    ACPRunnerInstanceModel,
    ACPRunnerPoolModel,
)
from src.infrastructure.adapters.secondary.persistence.sql_acp_external_agent_config_repository import (
    ACPExternalAgentConfigRepository,
)
from src.infrastructure.adapters.secondary.persistence.sql_acp_runner_repository import (
    ACPRunnerRepository,
)

from .runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

ACP_READ_PROVIDER_MODULE_V2 = "builtin://memstack/persistence/acp-read-provider"
ACP_READ_PROVIDER_SERVICE_V2 = "service:persistence.acp-read-provider"
ACP_READ_PROVIDER_INJECT_V2 = "provider"
_OPERATION_DB_SESSION_SERVICE_V2 = "service:operation.db-session"


@dataclass(frozen=True, kw_only=True)
class ACPAgentConfigViewV2:
    """Immutable tenant agent configuration projected away from the SQL row."""

    id: str
    agent_key: str
    name: str
    transport: str
    command: str | None
    args: tuple[str, ...]
    url: str | None
    env: Mapping[str, Any]
    headers: Mapping[str, Any]
    runner_pool_key: str | None
    required_labels: Mapping[str, str]
    cwd_policy: Mapping[str, Any]
    enabled: bool
    created_at: datetime | None
    updated_at: datetime | None


@dataclass(frozen=True, kw_only=True)
class ACPTenantAgentsViewV2:
    """Authoritative tenant agent rows plus the ACP runtime summary snapshot."""

    agents: tuple[ACPAgentConfigViewV2, ...]
    summaries: tuple[ExternalACPAgentSummary, ...]


@dataclass(frozen=True, kw_only=True)
class ACPRunnerPoolViewV2:
    """Immutable runner pool row projected for the application read model."""

    id: str
    tenant_id: str
    cluster_id: str
    pool_key: str
    name: str
    mode: str
    enabled: bool
    labels: Mapping[str, Any]
    capacity_policy: Mapping[str, Any]
    scheduling_policy: Mapping[str, Any]
    created_at: datetime | None
    updated_at: datetime | None


@dataclass(frozen=True, kw_only=True)
class ACPRunnerInstanceViewV2:
    """Immutable runner instance row projected for the application read model."""

    id: str
    tenant_id: str
    pool_id: str
    runner_id: str
    status: str
    version: str | None
    capabilities: Mapping[str, Any]
    current_sessions: int
    max_sessions: int
    last_heartbeat_at: datetime | None
    connection_id: str | None
    last_error: str | None


@runtime_checkable
class ACPReadProviderProtocolV2(Protocol):
    """Read-only ACP state exposed to the package application consumer."""

    async def get_agent_config(
        self,
        tenant_id: str,
        agent_key: str,
    ) -> ACPAgentConfigViewV2 | None: ...

    async def refresh_tenant_agents(self, tenant_id: str) -> ACPTenantAgentsViewV2: ...

    async def list_sessions(
        self,
        tenant_id: str,
    ) -> tuple[ExternalACPSessionSummary, ...]: ...

    async def list_recent_events(
        self,
        tenant_id: str,
    ) -> tuple[ExternalACPOperationEvent, ...]: ...

    async def list_runner_pools(self, tenant_id: str) -> tuple[ACPRunnerPoolViewV2, ...]: ...

    async def list_runner_instances(
        self,
        tenant_id: str,
    ) -> tuple[ACPRunnerInstanceViewV2, ...]: ...


@runtime_checkable
class ACPReadProviderFactoryProtocolV2(Protocol):
    """Build the read provider from one operation-owned DB session."""

    def build(self, operation: OperationContextV2) -> ACPReadProviderProtocolV2: ...


def acp_agent_config_view_v2(row: ACPExternalAgentConfigModel) -> ACPAgentConfigViewV2:
    """Project one SQL configuration row onto the provider-owned view."""
    return ACPAgentConfigViewV2(
        id=row.id,
        agent_key=row.agent_key,
        name=row.name,
        transport=row.transport,
        command=row.command,
        args=tuple(row.args or ()),
        url=row.url,
        env=dict(row.env or {}),
        headers=dict(row.headers or {}),
        runner_pool_key=getattr(row, "runner_pool_key", None),
        required_labels={
            str(key): str(value)
            for key, value in (getattr(row, "required_labels", {}) or {}).items()
        },
        cwd_policy=dict(getattr(row, "cwd_policy", {}) or {}),
        enabled=row.enabled,
        created_at=row.created_at,
        updated_at=row.updated_at,
    )


def acp_runner_pool_view_v2(pool: ACPRunnerPoolModel) -> ACPRunnerPoolViewV2:
    """Project one SQL runner-pool row onto the provider-owned view."""
    return ACPRunnerPoolViewV2(
        id=pool.id,
        tenant_id=pool.tenant_id,
        cluster_id=pool.cluster_id,
        pool_key=pool.pool_key,
        name=pool.name,
        mode=pool.mode,
        enabled=pool.enabled,
        labels=dict(pool.labels or {}),
        capacity_policy=dict(pool.capacity_policy or {}),
        scheduling_policy=dict(pool.scheduling_policy or {}),
        created_at=pool.created_at,
        updated_at=pool.updated_at,
    )


def acp_runner_instance_view_v2(instance: ACPRunnerInstanceModel) -> ACPRunnerInstanceViewV2:
    """Project one SQL runner-instance row onto the provider-owned view."""
    return ACPRunnerInstanceViewV2(
        id=instance.id,
        tenant_id=instance.tenant_id,
        pool_id=instance.pool_id,
        runner_id=instance.runner_id,
        status=instance.status,
        version=instance.version,
        capabilities=dict(instance.capabilities or {}),
        current_sessions=instance.current_sessions,
        max_sessions=instance.max_sessions,
        last_heartbeat_at=instance.last_heartbeat_at,
        connection_id=instance.connection_id,
        last_error=instance.last_error,
    )


async def refresh_tenant_agent_runtime_v2(
    *,
    agents: ACPExternalAgentConfigRepository,
    service: ExternalACPAgentService,
    tenant_id: str,
) -> tuple[list[ACPExternalAgentConfigModel], list[ExternalACPAgentSummary]]:
    """Reload tenant rows and republish their decrypted ACP runtime configurations."""
    rows = await agents.list_by_tenant(tenant_id)
    service.set_tenant_configs(
        tenant_id,
        [runtime_config_from_row(row) for row in rows],
    )
    return rows, service.list_agents(tenant_id=tenant_id)


@dataclass(frozen=True, kw_only=True)
class SqlACPReadProviderV2:
    """SQL and in-process ACP runtime reads bound to one operation session."""

    agents: ACPExternalAgentConfigRepository
    runners: ACPRunnerRepository
    service: ExternalACPAgentService

    async def get_agent_config(
        self,
        tenant_id: str,
        agent_key: str,
    ) -> ACPAgentConfigViewV2 | None:
        row = await self.agents.get_by_tenant_and_key(tenant_id, agent_key)
        return None if row is None else acp_agent_config_view_v2(row)

    async def refresh_tenant_agents(self, tenant_id: str) -> ACPTenantAgentsViewV2:
        rows, summaries = await refresh_tenant_agent_runtime_v2(
            agents=self.agents,
            service=self.service,
            tenant_id=tenant_id,
        )
        return ACPTenantAgentsViewV2(
            agents=tuple(acp_agent_config_view_v2(row) for row in rows),
            summaries=tuple(summaries),
        )

    async def list_sessions(
        self,
        tenant_id: str,
    ) -> tuple[ExternalACPSessionSummary, ...]:
        return tuple(self.service.list_sessions(tenant_id=tenant_id))

    async def list_recent_events(
        self,
        tenant_id: str,
    ) -> tuple[ExternalACPOperationEvent, ...]:
        return tuple(self.service.recent_events(tenant_id=tenant_id))

    async def list_runner_pools(self, tenant_id: str) -> tuple[ACPRunnerPoolViewV2, ...]:
        pools = await self.runners.list_pools_by_tenant(tenant_id)
        return tuple(acp_runner_pool_view_v2(pool) for pool in pools)

    async def list_runner_instances(
        self,
        tenant_id: str,
    ) -> tuple[ACPRunnerInstanceViewV2, ...]:
        instances = await self.runners.list_instances_by_tenant(tenant_id)
        return tuple(acp_runner_instance_view_v2(instance) for instance in instances)


@dataclass(frozen=True, kw_only=True)
class SqlACPReadProviderFactoryV2:
    """Trusted SQL provider selected only by the active Profile."""

    def build(self, operation: OperationContextV2) -> ACPReadProviderProtocolV2:
        db = operation.require(_OPERATION_DB_SESSION_SERVICE_V2)
        if not isinstance(db, AsyncSession):
            raise RuntimeV2Error(
                "invalid_operation_db_session",
                "ACP read services require an AsyncSession operation service",
            )
        return SqlACPReadProviderV2(
            agents=ACPExternalAgentConfigRepository(db),
            runners=ACPRunnerRepository(db),
            service=get_external_agent_service(),
        )


def _apply_acp_read_provider_v2(context: ContextV2, config: Mapping[str, Any]) -> None:
    if config.get("strategy") != "request-async-session":
        raise ValueError("ACP read provider requires strategy request-async-session")
    _ = context.provide(
        ACP_READ_PROVIDER_SERVICE_V2,
        SqlACPReadProviderFactoryV2(),
        label="acp-read-provider",
    )


def acp_read_provider_definition_v2() -> PluginDefinitionV2:
    """Return the ACP read persistence provider."""
    return PluginDefinitionV2(
        module_ref=ACP_READ_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(ACP_READ_PROVIDER_MODULE_V2),
        apply=_apply_acp_read_provider_v2,
    )


__all__ = [
    "ACP_READ_PROVIDER_INJECT_V2",
    "ACP_READ_PROVIDER_MODULE_V2",
    "ACP_READ_PROVIDER_SERVICE_V2",
    "ACPAgentConfigViewV2",
    "ACPReadProviderFactoryProtocolV2",
    "ACPReadProviderProtocolV2",
    "ACPRunnerInstanceViewV2",
    "ACPRunnerPoolViewV2",
    "ACPTenantAgentsViewV2",
    "SqlACPReadProviderFactoryV2",
    "SqlACPReadProviderV2",
    "acp_agent_config_view_v2",
    "acp_read_provider_definition_v2",
    "acp_runner_instance_view_v2",
    "acp_runner_pool_view_v2",
    "refresh_tenant_agent_runtime_v2",
]
