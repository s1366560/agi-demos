"""Generation-owned persistence seam for SubAgent management."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, NoReturn, Protocol, cast, runtime_checkable

from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession

from src.domain.ports.repositories.subagent_repository import SubAgentRepositoryPort
from src.infrastructure.adapters.secondary.common.base_repository import refresh_select_statement
from src.infrastructure.adapters.secondary.persistence.models import Project, UserProject
from src.infrastructure.adapters.secondary.persistence.sql_subagent_repository import (
    SqlSubAgentRepository,
)

from .runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

SUBAGENT_REPOSITORY_PROVIDER_MODULE_V2 = (
    "builtin://memstack/persistence/subagent-repository-provider"
)
SUBAGENT_REPOSITORY_PROVIDER_SERVICE_V2 = "service:persistence.subagent-repository-provider"
SUBAGENT_MANAGEMENT_REPOSITORIES_INJECT_V2 = "repositories"

_OPERATION_DB_SESSION_SERVICE_V2 = "service:operation.db-session"


@dataclass(frozen=True, kw_only=True)
class SubAgentProjectGrantV2:
    """Exact project membership used by one SubAgent operation."""

    project_id: str
    tenant_id: str
    user_id: str


@runtime_checkable
class SubAgentProjectAccessProtocolV2(Protocol):
    async def require_access(
        self,
        *,
        project_id: str,
        tenant_id: str,
        user_id: str,
    ) -> SubAgentProjectGrantV2: ...

    async def accessible_project_ids(
        self,
        *,
        tenant_id: str,
        user_id: str,
    ) -> set[str]: ...


@dataclass(frozen=True, kw_only=True)
class SqlSubAgentProjectAccessV2:
    """Authorize project membership through the operation-owned SQL session."""

    db: AsyncSession

    async def require_access(
        self,
        *,
        project_id: str,
        tenant_id: str,
        user_id: str,
    ) -> SubAgentProjectGrantV2:
        _require_identifier(project_id, field_name="project_id")
        _require_identifier(tenant_id, field_name="tenant_id")
        _require_identifier(user_id, field_name="user_id")
        result = await self.db.execute(
            refresh_select_statement(
                select(Project.tenant_id)
                .select_from(UserProject)
                .join(Project, UserProject.project_id == Project.id)
                .where(
                    UserProject.user_id == user_id,
                    UserProject.project_id == project_id,
                    Project.tenant_id == tenant_id,
                )
            )
        )
        authorized_tenant_id = cast("str | None", result.scalar_one_or_none())
        if authorized_tenant_id is None:
            _raise_access_denied_v2(project_id)
        return SubAgentProjectGrantV2(
            project_id=project_id,
            tenant_id=authorized_tenant_id,
            user_id=user_id,
        )

    async def accessible_project_ids(
        self,
        *,
        tenant_id: str,
        user_id: str,
    ) -> set[str]:
        _require_identifier(tenant_id, field_name="tenant_id")
        _require_identifier(user_id, field_name="user_id")
        result = await self.db.execute(
            refresh_select_statement(
                select(Project.id)
                .select_from(UserProject)
                .join(Project, UserProject.project_id == Project.id)
                .where(
                    UserProject.user_id == user_id,
                    Project.tenant_id == tenant_id,
                )
            )
        )
        return {str(project_id) for project_id in result.scalars().all()}


@dataclass(frozen=True, kw_only=True)
class SubAgentManagementRepositoriesV2:
    """Operation-owned persistence ports used by SubAgent management."""

    db: AsyncSession
    subagents: SubAgentRepositoryPort
    project_access: SubAgentProjectAccessProtocolV2


@runtime_checkable
class SubAgentRepositoryFactoryProtocolV2(Protocol):
    def build(self, operation: OperationContextV2) -> SubAgentManagementRepositoriesV2: ...


@dataclass(frozen=True, kw_only=True)
class SqlSubAgentRepositoryFactoryV2:
    """Create SQL adapters without exposing implementations to Consumers."""

    strategy: str

    def build(self, operation: OperationContextV2) -> SubAgentManagementRepositoriesV2:
        db = operation.require(_OPERATION_DB_SESSION_SERVICE_V2)
        if not isinstance(db, AsyncSession):
            raise RuntimeV2Error(
                "invalid_operation_db_session",
                "SubAgent management requires an AsyncSession operation service",
            )
        return SubAgentManagementRepositoriesV2(
            db=db,
            subagents=SqlSubAgentRepository(db),
            project_access=SqlSubAgentProjectAccessV2(db=db),
        )


def _apply_subagent_repository_provider_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    strategy = config.get("strategy")
    if strategy != "request-async-session":
        raise ValueError("SubAgent repository Provider requires strategy request-async-session")
    _ = context.provide(
        SUBAGENT_REPOSITORY_PROVIDER_SERVICE_V2,
        SqlSubAgentRepositoryFactoryV2(strategy=strategy),
        label="subagent-repository-provider",
    )


def subagent_repository_provider_definition_v2() -> PluginDefinitionV2:
    """Return the SubAgent repository Provider definition."""
    return PluginDefinitionV2(
        module_ref=SUBAGENT_REPOSITORY_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(SUBAGENT_REPOSITORY_PROVIDER_MODULE_V2),
        apply=_apply_subagent_repository_provider_v2,
    )


def _require_identifier(value: str, *, field_name: str) -> None:
    if not value.strip():
        raise ValueError(f"{field_name} must be non-empty")


def _raise_access_denied_v2(project_id: str) -> NoReturn:
    """Raise the package-owned failure without a Provider/application import cycle."""
    from plugins.business.agent.backend.builtin.subagent_management_application import (
        SubAgentAccessDeniedV2,
    )

    raise SubAgentAccessDeniedV2(project_id)


__all__ = [
    "SUBAGENT_MANAGEMENT_REPOSITORIES_INJECT_V2",
    "SUBAGENT_REPOSITORY_PROVIDER_MODULE_V2",
    "SUBAGENT_REPOSITORY_PROVIDER_SERVICE_V2",
    "SqlSubAgentProjectAccessV2",
    "SqlSubAgentRepositoryFactoryV2",
    "SubAgentManagementRepositoriesV2",
    "SubAgentProjectAccessProtocolV2",
    "SubAgentProjectGrantV2",
    "SubAgentRepositoryFactoryProtocolV2",
    "subagent_repository_provider_definition_v2",
]
