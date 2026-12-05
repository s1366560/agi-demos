"""Package-owned application seam for skill version history reads."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Protocol, runtime_checkable

from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)
from src.infrastructure.plugins.v2.skill_version_read_provider import (
    SKILL_VERSION_READ_PROVIDER_INJECT_V2,
    SkillVersionReadQueryFactoryProtocolV2,
    SkillVersionReadQueryProtocolV2,
    SkillVersionSnapshotV2,
    SkillVersionSummarySnapshotV2,
)

SKILL_VERSION_APPLICATION_MODULE_V2 = "builtin://memstack/application/skill-version-read-services"
SKILL_VERSION_APPLICATION_SERVICE_V2 = "service:application.skill-version-read-services"


class SkillVersionApplicationErrorV2(RuntimeError):
    """Base failure for the skill version read application seam."""


class SkillVersionNotFoundV2(SkillVersionApplicationErrorV2):
    """The requested skill version is absent from the authoritative history."""


class SkillVersionPaginationInvalidV2(SkillVersionApplicationErrorV2):
    """The requested page is outside the public pagination contract."""


@dataclass(frozen=True, kw_only=True)
class SkillVersionViewV2:
    """Version summary projection with exactly the public field set."""

    id: str
    skill_id: str
    version_number: int
    version_label: str | None
    change_summary: str | None
    created_by: str
    created_at: str


@dataclass(frozen=True, kw_only=True)
class SkillVersionDetailViewV2:
    """Version detail projection with exactly the public field set."""

    id: str
    skill_id: str
    version_number: int
    version_label: str | None
    skill_md_content: str
    resource_files: Mapping[str, str]
    change_summary: str | None
    created_by: str
    created_at: str


@dataclass(frozen=True, kw_only=True)
class SkillVersionPageViewV2:
    """Paged version history projection limited to one skill."""

    versions: tuple[SkillVersionViewV2, ...]
    total: int


@dataclass(frozen=True, kw_only=True)
class SkillVersionReadApplicationV2:
    """Map host-owned version snapshots onto the stable public read projections."""

    provider: SkillVersionReadQueryProtocolV2

    async def list_versions(
        self,
        *,
        skill_id: str,
        limit: int,
        offset: int,
    ) -> SkillVersionPageViewV2:
        _require_pagination_v2(limit=limit, offset=offset)
        page = await self.provider.list_versions(skill_id, limit=limit, offset=offset)
        return SkillVersionPageViewV2(
            versions=tuple(_version_view_v2(item) for item in page.versions),
            total=page.total,
        )

    async def version(
        self,
        *,
        skill_id: str,
        version_number: int,
    ) -> SkillVersionDetailViewV2:
        snapshot = await self.provider.version(skill_id, version_number)
        if snapshot is None:
            raise SkillVersionNotFoundV2()
        return _version_detail_view_v2(snapshot)


@dataclass(frozen=True, kw_only=True)
class SkillVersionApplicationServicesV2:
    """Operation-owned version read application consumed by the HTTP authority."""

    read: SkillVersionReadApplicationV2


@runtime_checkable
class SkillVersionApplicationResolverProtocolV2(Protocol):
    """Resolve skill version services through a declared Provider alias."""

    def resolve(self, operation: OperationContextV2) -> SkillVersionApplicationServicesV2: ...


@dataclass(frozen=True, kw_only=True)
class SkillVersionApplicationResolverV2:
    """Consumer that never imports or selects the concrete read Provider."""

    provider: SkillVersionReadQueryFactoryProtocolV2

    def resolve(self, operation: OperationContextV2) -> SkillVersionApplicationServicesV2:
        return SkillVersionApplicationServicesV2(
            read=SkillVersionReadApplicationV2(provider=self.provider.build(operation))
        )


def _version_view_v2(snapshot: SkillVersionSummarySnapshotV2) -> SkillVersionViewV2:
    return SkillVersionViewV2(
        id=snapshot.id,
        skill_id=snapshot.skill_id,
        version_number=snapshot.version_number,
        version_label=snapshot.version_label,
        change_summary=snapshot.change_summary,
        created_by=snapshot.created_by,
        created_at=snapshot.created_at.isoformat(),
    )


def _version_detail_view_v2(snapshot: SkillVersionSnapshotV2) -> SkillVersionDetailViewV2:
    return SkillVersionDetailViewV2(
        id=snapshot.id,
        skill_id=snapshot.skill_id,
        version_number=snapshot.version_number,
        version_label=snapshot.version_label,
        skill_md_content=snapshot.skill_md_content,
        resource_files=dict(snapshot.resource_files),
        change_summary=snapshot.change_summary,
        created_by=snapshot.created_by,
        created_at=snapshot.created_at.isoformat(),
    )


def _require_pagination_v2(*, limit: int, offset: int) -> None:
    if limit < 1 or limit > 100 or offset < 0:
        raise SkillVersionPaginationInvalidV2()


def _apply_skill_version_application_v2(
    context: ContextV2,
    config: Mapping[str, object],
) -> None:
    if config.get("strategy") != "operation-scoped-provider":
        raise ValueError(
            "skill version application resolver requires strategy operation-scoped-provider"
        )
    provider = context.require(SKILL_VERSION_READ_PROVIDER_INJECT_V2)
    if not isinstance(provider, SkillVersionReadQueryFactoryProtocolV2):
        raise RuntimeV2Error(
            "invalid_skill_version_read_provider",
            "skill version read provider inject does not implement the factory contract",
        )
    _ = context.provide(
        SKILL_VERSION_APPLICATION_SERVICE_V2,
        SkillVersionApplicationResolverV2(provider=provider),
        label="skill-version-read-application",
    )


def skill_version_application_definition_v2() -> PluginDefinitionV2:
    """Return the skill version read application Consumer."""
    return PluginDefinitionV2(
        module_ref=SKILL_VERSION_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(SKILL_VERSION_APPLICATION_MODULE_V2),
        apply=_apply_skill_version_application_v2,
    )


__all__ = [
    "SKILL_VERSION_APPLICATION_MODULE_V2",
    "SKILL_VERSION_APPLICATION_SERVICE_V2",
    "SkillVersionApplicationErrorV2",
    "SkillVersionApplicationResolverProtocolV2",
    "SkillVersionApplicationResolverV2",
    "SkillVersionApplicationServicesV2",
    "SkillVersionDetailViewV2",
    "SkillVersionNotFoundV2",
    "SkillVersionPageViewV2",
    "SkillVersionPaginationInvalidV2",
    "SkillVersionReadApplicationV2",
    "SkillVersionViewV2",
    "skill_version_application_definition_v2",
]
