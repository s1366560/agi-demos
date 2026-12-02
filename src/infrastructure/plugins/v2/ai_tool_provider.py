"""Generation-owned persistence and LLM-client seam for lightweight AI tools."""

from __future__ import annotations

from collections.abc import Awaitable, Callable, Mapping
from dataclasses import dataclass
from typing import Any, Protocol, cast, runtime_checkable

from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession

from src.configuration.factories import create_llm_client
from src.domain.llm_providers.llm_types import LLMClient
from src.infrastructure.adapters.secondary.common.base_repository import (
    refresh_select_statement,
)
from src.infrastructure.adapters.secondary.persistence.models import UserTenant

from .runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

AI_TOOL_TENANT_PROVIDER_MODULE_V2 = "builtin://memstack/persistence/ai-tool-tenant-provider"
AI_TOOL_TENANT_PROVIDER_SERVICE_V2 = "service:persistence.ai-tool-tenant-provider"
AI_TOOL_TENANT_PROVIDER_INJECT_V2 = "provider"
_OPERATION_DB_SESSION_SERVICE_V2 = "service:operation.db-session"

AiToolClientFactoryV2 = Callable[[str | None], Awaitable[LLMClient | None]]


@runtime_checkable
class AiToolTenantPersistenceProtocolV2(Protocol):
    """Resolve the tenant used by lightweight AI operations."""

    async def resolve_tenant_id(
        self,
        *,
        user_id: str,
        declared_tenant_id: str | None,
    ) -> str | None: ...


@dataclass(frozen=True, kw_only=True)
class SqlAiToolTenantPersistenceV2:
    """SQL tenant resolver bound to exactly one operation-owned session."""

    _session: AsyncSession

    async def resolve_tenant_id(
        self,
        *,
        user_id: str,
        declared_tenant_id: str | None,
    ) -> str | None:
        if declared_tenant_id is not None:
            normalized = declared_tenant_id.strip()
            if normalized:
                return normalized
        result = await self._session.execute(
            refresh_select_statement(
                select(UserTenant.tenant_id).where(UserTenant.user_id == user_id).limit(1)
            )
        )
        tenant_id = result.scalar_one_or_none()
        return tenant_id if isinstance(tenant_id, str) else None


@runtime_checkable
class AiToolTenantServiceFactoryProtocolV2(Protocol):
    """Provider contract hiding concrete tenant persistence construction."""

    def build(self, operation: OperationContextV2) -> AiToolTenantPersistenceProtocolV2: ...


@dataclass(frozen=True, kw_only=True)
class SqlAiToolTenantServiceFactoryV2:
    """Build tenant persistence from the operation's exact AsyncSession."""

    strategy: str

    def build(self, operation: OperationContextV2) -> AiToolTenantPersistenceProtocolV2:
        db = operation.require(_OPERATION_DB_SESSION_SERVICE_V2)
        if not isinstance(db, AsyncSession):
            raise RuntimeV2Error(
                "invalid_operation_db_session",
                "ai-tool services require an AsyncSession operation service",
            )
        return SqlAiToolTenantPersistenceV2(_session=db)


async def create_ai_tool_client_v2(tenant_id: str | None) -> LLMClient | None:
    """Create the tenant-bound LLM client in the host; credentials stay here."""
    return cast(LLMClient | None, await create_llm_client(tenant_id))


def _apply_ai_tool_tenant_provider_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    strategy = config.get("strategy")
    if strategy != "request-async-session":
        raise ValueError("ai-tool tenant provider requires strategy request-async-session")
    _ = context.provide(
        AI_TOOL_TENANT_PROVIDER_SERVICE_V2,
        SqlAiToolTenantServiceFactoryV2(strategy=strategy),
        label="ai-tool-tenant-provider",
    )


def ai_tool_tenant_provider_definition_v2() -> PluginDefinitionV2:
    """Return the AI-tool tenant persistence Provider."""
    return PluginDefinitionV2(
        module_ref=AI_TOOL_TENANT_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(AI_TOOL_TENANT_PROVIDER_MODULE_V2),
        apply=_apply_ai_tool_tenant_provider_v2,
    )


__all__ = [
    "AI_TOOL_TENANT_PROVIDER_INJECT_V2",
    "AI_TOOL_TENANT_PROVIDER_MODULE_V2",
    "AI_TOOL_TENANT_PROVIDER_SERVICE_V2",
    "AiToolClientFactoryV2",
    "AiToolTenantPersistenceProtocolV2",
    "AiToolTenantServiceFactoryProtocolV2",
    "SqlAiToolTenantPersistenceV2",
    "SqlAiToolTenantServiceFactoryV2",
    "ai_tool_tenant_provider_definition_v2",
    "create_ai_tool_client_v2",
]
