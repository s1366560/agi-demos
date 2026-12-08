"""Reflection application reads served from the Agent package (T1e-1)."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Any, Protocol, runtime_checkable

from src.infrastructure.plugins.v2.reflection_provider import (
    REFLECTION_PROVIDER_INJECT_V2,
    ReflectionApplicationServicesV2,
    ReflectionServiceFactoryProtocolV2,
)
from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

REFLECTION_APPLICATION_MODULE_V2 = "builtin://memstack/application/reflection-services"
REFLECTION_APPLICATION_SERVICE_V2 = "service:application.reflection-services"


@runtime_checkable
class ReflectionApplicationResolverProtocolV2(Protocol):
    """Application-facing resolver injected through a declared service alias."""

    def resolve(self, operation: OperationContextV2) -> ReflectionApplicationServicesV2: ...


class ReflectionApplicationResolverV2:
    """Resolve operation-owned services without exposing the Provider implementation."""

    def __init__(self, provider: ReflectionServiceFactoryProtocolV2) -> None:
        self.provider = provider

    def resolve(self, operation: OperationContextV2) -> ReflectionApplicationServicesV2:
        return self.provider.build(operation)


def _apply_reflection_application_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    strategy = config.get("strategy")
    if strategy != "operation-scoped-provider":
        raise ValueError(
            "reflection application resolver requires strategy operation-scoped-provider"
        )
    provider = context.require(REFLECTION_PROVIDER_INJECT_V2)
    if not isinstance(provider, ReflectionServiceFactoryProtocolV2):
        raise RuntimeV2Error(
            "invalid_reflection_provider",
            "reflection provider inject does not implement the factory contract",
        )
    _ = context.provide(
        REFLECTION_APPLICATION_SERVICE_V2,
        ReflectionApplicationResolverV2(provider=provider),
        label="reflection-application",
    )


async def playbooks_payload(
    services: ReflectionApplicationServicesV2,
    *,
    project_id: str,
    limit: int,
) -> list[dict[str, Any]]:
    """Project one project's stored playbooks into the HTTP response payload."""
    playbooks = await services.playbooks.find_by_project(project_id, limit=limit)
    return [
        {
            "id": playbook.id,
            "project_id": playbook.project_id,
            "name": playbook.name,
            "status": playbook.status.value,
            "trigger": {
                "description": playbook.trigger.description,
                "friction_kinds": list(playbook.trigger.friction_kinds),
                "lane_transitions": [list(pair) for pair in playbook.trigger.lane_transitions],
            },
            "steps": [
                {
                    "order": step.order,
                    "instruction": step.instruction,
                    "rationale": step.rationale,
                }
                for step in playbook.steps
            ],
            "hit_count": playbook.hit_count,
            "last_used_at": playbook.last_used_at.isoformat()
            if playbook.last_used_at
            else None,
            "created_at": playbook.created_at.isoformat(),
            "updated_at": playbook.updated_at.isoformat(),
        }
        for playbook in playbooks
    ]


async def verdicts_payload(
    services: ReflectionApplicationServicesV2,
    *,
    project_id: str,
    limit: int,
) -> list[dict[str, Any]]:
    """Project one project's stored reflection verdicts into the HTTP response payload."""
    rows = await services.verdicts.list_for_project(project_id, limit=limit)
    return [
        {
            "id": row.id,
            "project_id": row.project_id,
            "action": row.verdict.action.value,
            "playbook_id": row.verdict.playbook_id,
            "rationale": row.verdict.rationale,
            "proposed_payload": (
                dict(row.verdict.proposed_playbook)
                if row.verdict.proposed_playbook is not None
                else None
            ),
            "created_at": row.created_at.isoformat(),
        }
        for row in rows
    ]


def reflection_application_definition_v2() -> PluginDefinitionV2:
    return PluginDefinitionV2(
        module_ref=REFLECTION_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(REFLECTION_APPLICATION_MODULE_V2),
        apply=_apply_reflection_application_v2,
    )


__all__ = [
    "REFLECTION_APPLICATION_MODULE_V2",
    "REFLECTION_APPLICATION_SERVICE_V2",
    "ReflectionApplicationResolverProtocolV2",
    "ReflectionApplicationResolverV2",
    "playbooks_payload",
    "reflection_application_definition_v2",
    "verdicts_payload",
]
