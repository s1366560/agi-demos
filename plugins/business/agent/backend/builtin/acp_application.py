"""Package-owned application seam for tenant-scoped ACP read models."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Protocol, runtime_checkable

from src.application.schemas.acp_runner_schemas import (
    ACPRunnerInstanceResponse,
    ACPRunnerPoolResponse,
)
from src.configuration.config import get_settings
from src.infrastructure.acp.client import (
    ExternalACPAgentSummary,
    ExternalACPOperationEvent,
    ExternalACPSessionSummary,
)
from src.infrastructure.plugins.v2.acp_provider import (
    ACP_READ_PROVIDER_INJECT_V2,
    ACPAgentConfigViewV2,
    ACPReadProviderFactoryProtocolV2,
    ACPReadProviderProtocolV2,
    ACPRunnerInstanceViewV2,
    ACPRunnerPoolViewV2,
)
from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

ACP_READ_APPLICATION_MODULE_V2 = "builtin://memstack/application/acp-read-services"
ACP_READ_APPLICATION_SERVICE_V2 = "service:application.acp-read-services"

ACP_SECRET_UNCHANGED_SENTINEL_V2 = "__MEMSTACK_SECRET_UNCHANGED__"


class ACPReadApplicationErrorV2(RuntimeError):
    """Base failure for the tenant ACP read application seam."""


class ACPAgentNotFoundV2(ACPReadApplicationErrorV2):
    """The requested external ACP agent is absent from the tenant authority."""


@dataclass(frozen=True, kw_only=True)
class ACPStoredConfigValueV2:
    """One masked env/header entry projected onto the public response shape."""

    type: str
    value: str | None
    has_value: bool


@dataclass(frozen=True, kw_only=True)
class ACPAgentReadViewV2:
    """One tenant external ACP agent merged with its runtime summary."""

    id: str
    agent_key: str
    name: str
    transport: str
    command: str | None
    args: tuple[str, ...]
    url: str | None
    env: Mapping[str, ACPStoredConfigValueV2]
    headers: Mapping[str, ACPStoredConfigValueV2]
    runner_pool_key: str | None
    required_labels: Mapping[str, str]
    cwd_policy: Mapping[str, Any]
    enabled: bool
    source: str
    available: bool
    missing_env: tuple[str, ...]
    active_sessions: int
    total_sessions: int
    prompt_count: int
    update_count: int
    last_latency_ms: int | None
    last_error: str | None
    last_activity: datetime | None
    created_at: datetime | None
    updated_at: datetime | None


@dataclass(frozen=True, kw_only=True)
class ACPSettingsViewV2:
    """Process-level ACP settings captured when the generation is applied."""

    enabled: bool
    websocket_enabled: bool
    http_base_url: str
    external_agents_config_path: str | None


@dataclass(frozen=True, kw_only=True)
class ACPTenantStatusReadViewV2:
    """Tenant ACP status projection shared by the status endpoint."""

    enabled: bool
    websocket_enabled: bool
    http_base_url: str
    external_agents_config_path: str | None
    agent_count: int
    available_count: int
    missing_env_count: int
    active_session_count: int
    agents: tuple[ACPAgentReadViewV2, ...]
    sessions: tuple[ExternalACPSessionSummary, ...]
    recent_events: tuple[ExternalACPOperationEvent, ...]


def stored_config_values_for_response_v2(
    raw_values: Mapping[str, Any],
) -> dict[str, ACPStoredConfigValueV2]:
    """Mask stored env/header values without decrypting secrets for display."""
    result: dict[str, ACPStoredConfigValueV2] = {}
    for name, raw_value in raw_values.items():
        if not isinstance(raw_value, dict):
            continue
        value_type = str(raw_value.get("type") or "")
        stored_value = raw_value.get("value")
        if value_type == "env_ref":
            result[name] = ACPStoredConfigValueV2(
                type="env_ref",
                value=stored_value if isinstance(stored_value, str) else "",
                has_value=bool(stored_value),
            )
        elif value_type == "secret":
            result[name] = ACPStoredConfigValueV2(
                type="secret",
                value=ACP_SECRET_UNCHANGED_SENTINEL_V2 if stored_value else None,
                has_value=bool(stored_value),
            )
    return result


def acp_agent_read_view_v2(
    config: ACPAgentConfigViewV2,
    summary: ExternalACPAgentSummary | None,
) -> ACPAgentReadViewV2:
    """Merge one agent configuration with its current runtime summary."""
    return ACPAgentReadViewV2(
        id=config.id,
        agent_key=config.agent_key,
        name=config.name,
        transport=config.transport,
        command=config.command,
        args=config.args,
        url=config.url,
        env=stored_config_values_for_response_v2(config.env),
        headers=stored_config_values_for_response_v2(config.headers),
        runner_pool_key=config.runner_pool_key,
        required_labels=dict(config.required_labels),
        cwd_policy=dict(config.cwd_policy),
        enabled=config.enabled,
        source=summary.source if summary is not None else "tenant",
        available=summary.available if summary is not None else config.enabled,
        missing_env=tuple(summary.missing_env) if summary is not None else (),
        active_sessions=summary.active_sessions if summary is not None else 0,
        total_sessions=summary.total_sessions if summary is not None else 0,
        prompt_count=summary.prompt_count if summary is not None else 0,
        update_count=summary.update_count if summary is not None else 0,
        last_latency_ms=summary.last_latency_ms if summary is not None else None,
        last_error=summary.last_error if summary is not None else None,
        last_activity=summary.last_activity if summary is not None else None,
        created_at=config.created_at,
        updated_at=config.updated_at,
    )


def _summary_for_agent_v2(
    summaries: tuple[ExternalACPAgentSummary, ...],
    agent_key: str,
) -> ExternalACPAgentSummary | None:
    return next((summary for summary in summaries if summary.id == agent_key), None)


def _agent_read_views_v2(
    configs: tuple[ACPAgentConfigViewV2, ...],
    summaries: tuple[ExternalACPAgentSummary, ...],
) -> tuple[ACPAgentReadViewV2, ...]:
    return tuple(
        acp_agent_read_view_v2(config, _summary_for_agent_v2(summaries, config.agent_key))
        for config in configs
    )


def _runner_pool_response_v2(
    pool: ACPRunnerPoolViewV2,
    instances: tuple[ACPRunnerInstanceViewV2, ...],
) -> ACPRunnerPoolResponse:
    pool_instances = [instance for instance in instances if instance.pool_id == pool.id]
    ready = [instance for instance in pool_instances if instance.status == "ready"]
    return ACPRunnerPoolResponse(
        id=pool.id,
        tenantId=pool.tenant_id,
        clusterId=pool.cluster_id,
        poolKey=pool.pool_key,
        name=pool.name,
        mode=pool.mode,
        enabled=pool.enabled,
        labels=dict(pool.labels),
        capacityPolicy=dict(pool.capacity_policy),
        schedulingPolicy=dict(pool.scheduling_policy),
        runnerCount=len(pool_instances),
        readyRunnerCount=len(ready),
        activeSessionCount=sum(int(instance.current_sessions or 0) for instance in pool_instances),
        createdAt=pool.created_at,
        updatedAt=pool.updated_at,
    )


def _runner_instance_response_v2(instance: ACPRunnerInstanceViewV2) -> ACPRunnerInstanceResponse:
    return ACPRunnerInstanceResponse(
        id=instance.id,
        tenantId=instance.tenant_id,
        poolId=instance.pool_id,
        runnerId=instance.runner_id,
        status=instance.status,
        version=instance.version,
        capabilities=dict(instance.capabilities),
        currentSessions=instance.current_sessions,
        maxSessions=instance.max_sessions,
        lastHeartbeatAt=instance.last_heartbeat_at,
        connectionId=instance.connection_id,
        lastError=instance.last_error,
    )


@dataclass(frozen=True, kw_only=True)
class ACPReadApplicationServicesV2:
    """Tenant-scoped ACP read orchestration for one pinned HTTP operation."""

    provider: ACPReadProviderProtocolV2
    settings: ACPSettingsViewV2

    async def tenant_status(self, tenant_id: str) -> ACPTenantStatusReadViewV2:
        agents_snapshot = await self.provider.refresh_tenant_agents(tenant_id)
        agents = _agent_read_views_v2(agents_snapshot.agents, agents_snapshot.summaries)
        sessions = await self.provider.list_sessions(tenant_id)
        events = await self.provider.list_recent_events(tenant_id)
        return ACPTenantStatusReadViewV2(
            enabled=self.settings.enabled,
            websocket_enabled=self.settings.websocket_enabled,
            http_base_url=self.settings.http_base_url,
            external_agents_config_path=self.settings.external_agents_config_path,
            agent_count=len(agents),
            available_count=sum(1 for agent in agents if agent.available),
            missing_env_count=sum(len(agent.missing_env) for agent in agents),
            active_session_count=sum(agent.active_sessions for agent in agents),
            agents=agents,
            sessions=sessions,
            recent_events=events,
        )

    async def tenant_agents(self, tenant_id: str) -> tuple[ACPAgentReadViewV2, ...]:
        agents_snapshot = await self.provider.refresh_tenant_agents(tenant_id)
        return _agent_read_views_v2(agents_snapshot.agents, agents_snapshot.summaries)

    async def tenant_agent(self, tenant_id: str, agent_key: str) -> ACPAgentReadViewV2:
        config = await self.provider.get_agent_config(tenant_id, agent_key)
        if config is None:
            raise ACPAgentNotFoundV2
        agents_snapshot = await self.provider.refresh_tenant_agents(tenant_id)
        summary = _summary_for_agent_v2(agents_snapshot.summaries, agent_key)
        return acp_agent_read_view_v2(config, summary)

    async def tenant_sessions(
        self,
        tenant_id: str,
    ) -> tuple[ExternalACPSessionSummary, ...]:
        _ = await self.provider.refresh_tenant_agents(tenant_id)
        return await self.provider.list_sessions(tenant_id)

    async def tenant_runner_pools(self, tenant_id: str) -> tuple[ACPRunnerPoolResponse, ...]:
        pools = await self.provider.list_runner_pools(tenant_id)
        instances = await self.provider.list_runner_instances(tenant_id)
        return tuple(_runner_pool_response_v2(pool, instances) for pool in pools)

    async def tenant_runner_instances(
        self,
        tenant_id: str,
    ) -> tuple[ACPRunnerInstanceResponse, ...]:
        instances = await self.provider.list_runner_instances(tenant_id)
        return tuple(_runner_instance_response_v2(instance) for instance in instances)


@runtime_checkable
class ACPReadApplicationResolverProtocolV2(Protocol):
    """Resolve request-owned ACP read services through a declared provider alias."""

    def resolve(self, operation: OperationContextV2) -> ACPReadApplicationServicesV2: ...


@dataclass(frozen=True, kw_only=True)
class ACPReadApplicationResolverV2:
    """Consumer that never imports or selects a concrete ACP provider."""

    provider: ACPReadProviderFactoryProtocolV2
    settings: ACPSettingsViewV2

    def resolve(self, operation: OperationContextV2) -> ACPReadApplicationServicesV2:
        return ACPReadApplicationServicesV2(
            provider=self.provider.build(operation),
            settings=self.settings,
        )


def _acp_settings_view_v2() -> ACPSettingsViewV2:
    settings = get_settings()
    return ACPSettingsViewV2(
        enabled=settings.acp_enabled,
        websocket_enabled=settings.acp_websocket_enabled,
        http_base_url=settings.acp_http_base_url,
        external_agents_config_path=settings.acp_external_agents_config_path,
    )


def _apply_acp_read_application_v2(context: ContextV2, config: Mapping[str, Any]) -> None:
    if config.get("strategy") != "operation-scoped-provider":
        raise ValueError(
            "ACP read application resolver requires strategy operation-scoped-provider"
        )
    provider = context.require(ACP_READ_PROVIDER_INJECT_V2)
    if not isinstance(provider, ACPReadProviderFactoryProtocolV2):
        raise RuntimeV2Error(
            "invalid_acp_read_provider",
            "ACP read provider inject does not implement the factory contract",
        )
    _ = context.provide(
        ACP_READ_APPLICATION_SERVICE_V2,
        ACPReadApplicationResolverV2(
            provider=provider,
            settings=_acp_settings_view_v2(),
        ),
        label="acp-read-application",
    )


def acp_read_application_definition_v2() -> PluginDefinitionV2:
    """Return the tenant ACP read application consumer."""
    return PluginDefinitionV2(
        module_ref=ACP_READ_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(ACP_READ_APPLICATION_MODULE_V2),
        apply=_apply_acp_read_application_v2,
    )


__all__ = [
    "ACP_READ_APPLICATION_MODULE_V2",
    "ACP_READ_APPLICATION_SERVICE_V2",
    "ACP_SECRET_UNCHANGED_SENTINEL_V2",
    "ACPAgentNotFoundV2",
    "ACPAgentReadViewV2",
    "ACPReadApplicationErrorV2",
    "ACPReadApplicationResolverProtocolV2",
    "ACPReadApplicationResolverV2",
    "ACPReadApplicationServicesV2",
    "ACPSettingsViewV2",
    "ACPStoredConfigValueV2",
    "ACPTenantStatusReadViewV2",
    "acp_agent_read_view_v2",
    "acp_read_application_definition_v2",
    "stored_config_values_for_response_v2",
]
