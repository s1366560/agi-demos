"""Generation-owned persistence seam for attachments."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, Protocol, runtime_checkable

from sqlalchemy import and_, select
from sqlalchemy.ext.asyncio import AsyncSession

from src.domain.ports.repositories.attachment_repository import AttachmentRepositoryPort
from src.infrastructure.adapters.secondary.common.base_repository import (
    refresh_select_statement,
)
from src.infrastructure.adapters.secondary.persistence.models import Project, UserProject
from src.infrastructure.adapters.secondary.persistence.sql_attachment_repository import (
    SqlAttachmentRepository,
)

from .runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

ATTACHMENT_PROVIDER_MODULE_V2 = "builtin://memstack/persistence/attachment-provider"
ATTACHMENT_PROVIDER_SERVICE_V2 = "service:persistence.attachment-provider"
ATTACHMENT_PROVIDER_INJECT_V2 = "provider"
ATTACHMENT_STORAGE_INJECT_V2 = "storage"
_OPERATION_DB_SESSION_SERVICE_V2 = "service:operation.db-session"


@runtime_checkable
class AttachmentProjectAccessProtocolV2(Protocol):
    """Resolve authoritative project tenants for one operation identity."""

    async def accessible_project_tenants(
        self,
        *,
        project_ids: frozenset[str],
        user_id: str,
        is_superuser: bool,
    ) -> dict[str, str]: ...


@dataclass(frozen=True, kw_only=True)
class SqlAttachmentProjectAccessV2:
    """SQL project-access queries bound to one operation-owned session."""

    _session: AsyncSession

    async def accessible_project_tenants(
        self,
        *,
        project_ids: frozenset[str],
        user_id: str,
        is_superuser: bool,
    ) -> dict[str, str]:
        if not project_ids:
            return {}

        if is_superuser:
            statement = select(Project.id, Project.tenant_id).where(Project.id.in_(project_ids))
        else:
            statement = (
                select(Project.id, Project.tenant_id)
                .join(UserProject, UserProject.project_id == Project.id)
                .where(
                    and_(
                        UserProject.user_id == user_id,
                        Project.id.in_(project_ids),
                    )
                )
            )
        result = await self._session.execute(refresh_select_statement(statement))
        return {str(project_id): str(tenant_id) for project_id, tenant_id in result.all()}


@dataclass(frozen=True, kw_only=True)
class AttachmentPersistenceServicesV2:
    """Persistence-neutral attachment resources for one operation."""

    attachments: AttachmentRepositoryPort
    access: AttachmentProjectAccessProtocolV2


@runtime_checkable
class AttachmentPersistenceFactoryProtocolV2(Protocol):
    """Build attachment persistence from an operation-owned DB session."""

    def build(self, operation: OperationContextV2) -> AttachmentPersistenceServicesV2: ...


@dataclass(frozen=True, kw_only=True)
class SqlAttachmentPersistenceFactoryV2:
    """Trusted SQL Provider selected only by the active Profile."""

    def build(self, operation: OperationContextV2) -> AttachmentPersistenceServicesV2:
        db = operation.require(_OPERATION_DB_SESSION_SERVICE_V2)
        if not isinstance(db, AsyncSession):
            raise RuntimeV2Error(
                "invalid_operation_db_session",
                "attachment services require an AsyncSession operation service",
            )
        return AttachmentPersistenceServicesV2(
            attachments=SqlAttachmentRepository(db),
            access=SqlAttachmentProjectAccessV2(_session=db),
        )


def attachment_persistence_provider_definition_v2() -> PluginDefinitionV2:
    """Publish the SQL Provider without exposing it to HTTP handlers."""

    def apply(context: ContextV2, config: Mapping[str, Any]) -> None:
        if config.get("strategy") != "operation-async-session":
            raise ValueError("attachment provider requires strategy operation-async-session")
        _ = context.provide(
            ATTACHMENT_PROVIDER_SERVICE_V2,
            SqlAttachmentPersistenceFactoryV2(),
            label="attachment-provider",
        )

    return PluginDefinitionV2(
        module_ref=ATTACHMENT_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(ATTACHMENT_PROVIDER_MODULE_V2),
        apply=apply,
    )


__all__ = [
    "ATTACHMENT_PROVIDER_INJECT_V2",
    "ATTACHMENT_PROVIDER_MODULE_V2",
    "ATTACHMENT_PROVIDER_SERVICE_V2",
    "ATTACHMENT_STORAGE_INJECT_V2",
    "AttachmentPersistenceFactoryProtocolV2",
    "AttachmentPersistenceServicesV2",
    "AttachmentProjectAccessProtocolV2",
    "SqlAttachmentPersistenceFactoryV2",
    "SqlAttachmentProjectAccessV2",
    "attachment_persistence_provider_definition_v2",
]
