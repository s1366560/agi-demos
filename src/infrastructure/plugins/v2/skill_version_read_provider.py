"""Generation-owned read seam for Skill version history."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from datetime import datetime
from typing import Protocol, runtime_checkable

from sqlalchemy.ext.asyncio import AsyncSession

from src.domain.model.agent.skill.skill_version import SkillVersion
from src.domain.ports.repositories.skill_version_repository import (
    SkillVersionRepositoryPort,
)
from src.infrastructure.adapters.secondary.persistence.sql_skill_version_repository import (
    SqlSkillVersionRepository,
)

from .runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

SKILL_VERSION_READ_PROVIDER_MODULE_V2 = "builtin://memstack/persistence/skill-version-read-provider"
SKILL_VERSION_READ_PROVIDER_SERVICE_V2 = "service:persistence.skill-version-read-provider"
SKILL_VERSION_READ_PROVIDER_INJECT_V2 = "provider"
_OPERATION_DB_SESSION_SERVICE_V2 = "service:operation.db-session"


@dataclass(frozen=True, kw_only=True)
class SkillVersionSummarySnapshotV2:
    """Immutable version summary projected away from the persistence entity."""

    id: str
    skill_id: str
    version_number: int
    version_label: str | None
    change_summary: str | None
    created_by: str
    created_at: datetime


@dataclass(frozen=True, kw_only=True)
class SkillVersionSnapshotV2:
    """Immutable complete version snapshot including content and resources."""

    id: str
    skill_id: str
    version_number: int
    version_label: str | None
    skill_md_content: str
    resource_files: Mapping[str, str]
    change_summary: str | None
    created_by: str
    created_at: datetime


@dataclass(frozen=True, kw_only=True)
class SkillVersionPageSnapshotV2:
    """One ordered page of version summaries plus the authoritative total."""

    versions: tuple[SkillVersionSummarySnapshotV2, ...]
    total: int


@runtime_checkable
class SkillVersionReadQueryProtocolV2(Protocol):
    """Read-only version history exposed to the package application consumer."""

    async def list_versions(
        self,
        skill_id: str,
        *,
        limit: int,
        offset: int,
    ) -> SkillVersionPageSnapshotV2: ...

    async def version(
        self,
        skill_id: str,
        version_number: int,
    ) -> SkillVersionSnapshotV2 | None: ...


@runtime_checkable
class SkillVersionReadQueryFactoryProtocolV2(Protocol):
    """Build the read query from one operation-owned DB session."""

    def build(self, operation: OperationContextV2) -> SkillVersionReadQueryProtocolV2: ...


def skill_version_summary_snapshot_v2(
    version: SkillVersion,
) -> SkillVersionSummarySnapshotV2:
    """Project one version entity onto the summary read model."""
    return SkillVersionSummarySnapshotV2(
        id=version.id,
        skill_id=version.skill_id,
        version_number=version.version_number,
        version_label=version.version_label,
        change_summary=version.change_summary,
        created_by=version.created_by,
        created_at=version.created_at,
    )


def skill_version_snapshot_v2(version: SkillVersion) -> SkillVersionSnapshotV2:
    """Project one version entity onto the complete read model."""
    return SkillVersionSnapshotV2(
        id=version.id,
        skill_id=version.skill_id,
        version_number=version.version_number,
        version_label=version.version_label,
        skill_md_content=version.skill_md_content,
        resource_files=dict(version.resource_files),
        change_summary=version.change_summary,
        created_by=version.created_by,
        created_at=version.created_at,
    )


@dataclass(frozen=True, kw_only=True)
class SqlSkillVersionReadQueryV2:
    """SQL version history reads bound to one operation session."""

    versions: SkillVersionRepositoryPort

    async def list_versions(
        self,
        skill_id: str,
        *,
        limit: int,
        offset: int,
    ) -> SkillVersionPageSnapshotV2:
        rows = await self.versions.list_by_skill(skill_id, limit=limit, offset=offset)
        total = await self.versions.count_by_skill(skill_id)
        return SkillVersionPageSnapshotV2(
            versions=tuple(skill_version_summary_snapshot_v2(row) for row in rows),
            total=total,
        )

    async def version(
        self,
        skill_id: str,
        version_number: int,
    ) -> SkillVersionSnapshotV2 | None:
        row = await self.versions.get_by_version(skill_id, version_number)
        return None if row is None else skill_version_snapshot_v2(row)


@dataclass(frozen=True, kw_only=True)
class SqlSkillVersionReadQueryFactoryV2:
    """Trusted SQL provider selected only by the active Profile."""

    def build(self, operation: OperationContextV2) -> SkillVersionReadQueryProtocolV2:
        db = operation.require(_OPERATION_DB_SESSION_SERVICE_V2)
        if not isinstance(db, AsyncSession):
            raise RuntimeV2Error(
                "invalid_operation_db_session",
                "Skill version reads require an AsyncSession operation service",
            )
        return SqlSkillVersionReadQueryV2(versions=SqlSkillVersionRepository(db))


def _apply_skill_version_read_provider_v2(
    context: ContextV2,
    config: Mapping[str, object],
) -> None:
    if config.get("strategy") != "request-async-session":
        raise ValueError("Skill version read provider requires strategy request-async-session")
    _ = context.provide(
        SKILL_VERSION_READ_PROVIDER_SERVICE_V2,
        SqlSkillVersionReadQueryFactoryV2(),
        label="skill-version-read-provider",
    )


def skill_version_read_provider_definition_v2() -> PluginDefinitionV2:
    """Return the Skill version read persistence Provider."""
    return PluginDefinitionV2(
        module_ref=SKILL_VERSION_READ_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(SKILL_VERSION_READ_PROVIDER_MODULE_V2),
        apply=_apply_skill_version_read_provider_v2,
    )


__all__ = [
    "SKILL_VERSION_READ_PROVIDER_INJECT_V2",
    "SKILL_VERSION_READ_PROVIDER_MODULE_V2",
    "SKILL_VERSION_READ_PROVIDER_SERVICE_V2",
    "SkillVersionPageSnapshotV2",
    "SkillVersionReadQueryFactoryProtocolV2",
    "SkillVersionReadQueryProtocolV2",
    "SkillVersionSnapshotV2",
    "SkillVersionSummarySnapshotV2",
    "SqlSkillVersionReadQueryFactoryV2",
    "SqlSkillVersionReadQueryV2",
    "skill_version_read_provider_definition_v2",
    "skill_version_snapshot_v2",
    "skill_version_summary_snapshot_v2",
]
