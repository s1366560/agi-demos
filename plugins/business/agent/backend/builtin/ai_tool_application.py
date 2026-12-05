"""Package-owned application seam for lightweight AI tools."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, Protocol, runtime_checkable

from src.domain.llm_providers.llm_types import LLMClient
from src.infrastructure.plugins.v2.ai_tool_provider import (
    AI_TOOL_TENANT_PROVIDER_INJECT_V2,
    AiToolClientFactoryV2,
    AiToolTenantPersistenceProtocolV2,
    AiToolTenantServiceFactoryProtocolV2,
    create_ai_tool_client_v2,
)
from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

AI_TOOL_APPLICATION_MODULE_V2 = "builtin://memstack/application/ai-tool-services"
AI_TOOL_APPLICATION_SERVICE_V2 = "service:application.ai-tool-services"


class AiToolServiceErrorV2(Exception):
    """Base class for typed lightweight AI-tool failures."""


class AiToolClientUnavailableV2(AiToolServiceErrorV2):
    """The active tenant has no usable generation-owned LLM client."""


@dataclass(frozen=True, kw_only=True)
class AiToolApplicationServicesV2:
    """Resolve one tenant-bound LLM client without static router fallback."""

    persistence: AiToolTenantPersistenceProtocolV2
    client_factory: AiToolClientFactoryV2

    async def resolve_client(
        self,
        *,
        user_id: str,
        tenant_id: str | None,
    ) -> LLMClient:
        resolved_tenant_id = await self.persistence.resolve_tenant_id(
            user_id=user_id,
            declared_tenant_id=tenant_id,
        )
        client = await self.client_factory(resolved_tenant_id)
        if client is None:
            raise AiToolClientUnavailableV2
        return client


@runtime_checkable
class AiToolApplicationResolverProtocolV2(Protocol):
    """Resolve operation-owned AI-tool services through a declared alias."""

    def resolve(self, operation: OperationContextV2) -> AiToolApplicationServicesV2: ...


@dataclass(frozen=True, kw_only=True)
class AiToolApplicationResolverV2:
    """Resolve operation-owned AI-tool services without exposing the Provider."""

    provider: AiToolTenantServiceFactoryProtocolV2
    client_factory: AiToolClientFactoryV2

    def resolve(self, operation: OperationContextV2) -> AiToolApplicationServicesV2:
        return AiToolApplicationServicesV2(
            persistence=self.provider.build(operation),
            client_factory=self.client_factory,
        )


def _apply_ai_tool_application_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    if config.get("strategy") != "operation-scoped-provider":
        raise ValueError("ai-tool application resolver requires strategy operation-scoped-provider")
    provider = context.require(AI_TOOL_TENANT_PROVIDER_INJECT_V2)
    if not isinstance(provider, AiToolTenantServiceFactoryProtocolV2):
        raise RuntimeV2Error(
            "invalid_ai_tool_tenant_provider",
            "ai-tool tenant provider inject does not implement the factory contract",
        )
    _ = context.provide(
        AI_TOOL_APPLICATION_SERVICE_V2,
        AiToolApplicationResolverV2(
            provider=provider,
            client_factory=create_ai_tool_client_v2,
        ),
        label="ai-tool-application",
    )


def ai_tool_application_definition_v2() -> PluginDefinitionV2:
    """Return the AI-tool application Consumer."""
    return PluginDefinitionV2(
        module_ref=AI_TOOL_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(AI_TOOL_APPLICATION_MODULE_V2),
        apply=_apply_ai_tool_application_v2,
    )


__all__ = [
    "AI_TOOL_APPLICATION_MODULE_V2",
    "AI_TOOL_APPLICATION_SERVICE_V2",
    "AiToolApplicationResolverProtocolV2",
    "AiToolApplicationResolverV2",
    "AiToolApplicationServicesV2",
    "AiToolClientUnavailableV2",
    "AiToolServiceErrorV2",
    "ai_tool_application_definition_v2",
]
