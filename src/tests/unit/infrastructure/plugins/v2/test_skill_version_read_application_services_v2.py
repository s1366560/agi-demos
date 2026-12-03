"""Application-seam coverage for skill version history reads."""

from __future__ import annotations

from datetime import UTC, datetime
from pathlib import Path

import pytest
from sqlalchemy.ext.asyncio import AsyncSession

from plugins.business.agent.backend.builtin.skill_version_application import (
    SKILL_VERSION_APPLICATION_SERVICE_V2,
    SkillVersionNotFoundV2,
    SkillVersionPaginationInvalidV2,
    SkillVersionReadApplicationV2,
)
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.infrastructure.plugins.v2.boundary import OPERATION_DB_SESSION_SERVICE_V2
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.runtime import FiberPhaseV2, OperationContextV2, RuntimeV2Error
from src.infrastructure.plugins.v2.runtime_host import PlatformPluginRuntimeHostV2
from src.infrastructure.plugins.v2.skill_version_read_provider import (
    SkillVersionPageSnapshotV2,
    SkillVersionSnapshotV2,
    SkillVersionSummarySnapshotV2,
    SqlSkillVersionReadQueryV2,
)

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_PROFILE_PATH = _ROOT / "config/plugin-profiles/memstack-default.v2.yaml"
_MANIFEST_PATH = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_NOW = datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC)


def _summary(
    *,
    version_number: int = 2,
    version_label: str | None = "1.2.0",
) -> SkillVersionSummarySnapshotV2:
    return SkillVersionSummarySnapshotV2(
        id=f"version-{version_number}",
        skill_id="skill-1",
        version_number=version_number,
        version_label=version_label,
        change_summary="sync",
        created_by="agent",
        created_at=_NOW,
    )


def _detail() -> SkillVersionSnapshotV2:
    return SkillVersionSnapshotV2(
        id="version-2",
        skill_id="skill-1",
        version_number=2,
        version_label="1.2.0",
        skill_md_content="# Skill",
        resource_files={"env.sh": "export SKILL_ENV=1\n"},
        change_summary="sync",
        created_by="agent",
        created_at=_NOW,
    )


class _FakeReadProvider:
    def __init__(
        self,
        *,
        page: SkillVersionPageSnapshotV2 | None = None,
        detail: SkillVersionSnapshotV2 | None = None,
    ) -> None:
        self.page = page or SkillVersionPageSnapshotV2(versions=(), total=0)
        self.detail = detail
        self.list_calls: list[tuple[str, int, int]] = []
        self.version_calls: list[tuple[str, int]] = []

    async def list_versions(
        self,
        skill_id: str,
        *,
        limit: int,
        offset: int,
    ) -> SkillVersionPageSnapshotV2:
        self.list_calls.append((skill_id, limit, offset))
        return self.page

    async def version(
        self,
        skill_id: str,
        version_number: int,
    ) -> SkillVersionSnapshotV2 | None:
        self.version_calls.append((skill_id, version_number))
        return self.detail


async def test_list_versions_maps_summaries_and_formats_timestamps() -> None:
    provider = _FakeReadProvider(
        page=SkillVersionPageSnapshotV2(versions=(_summary(),), total=7),
    )
    application = SkillVersionReadApplicationV2(provider=provider)

    page = await application.list_versions(skill_id="skill-1", limit=20, offset=40)

    assert provider.list_calls == [("skill-1", 20, 40)]
    assert page.total == 7
    assert len(page.versions) == 1
    assert page.versions[0].id == "version-2"
    assert page.versions[0].skill_id == "skill-1"
    assert page.versions[0].version_number == 2
    assert page.versions[0].version_label == "1.2.0"
    assert page.versions[0].change_summary == "sync"
    assert page.versions[0].created_by == "agent"
    assert page.versions[0].created_at == "2026-01-02T03:04:05+00:00"


@pytest.mark.parametrize(
    ("limit", "offset"),
    [(0, 0), (101, 0), (50, -1)],
)
async def test_list_versions_rejects_pages_outside_the_public_contract(
    limit: int,
    offset: int,
) -> None:
    provider = _FakeReadProvider()
    application = SkillVersionReadApplicationV2(provider=provider)

    with pytest.raises(SkillVersionPaginationInvalidV2):
        await application.list_versions(skill_id="skill-1", limit=limit, offset=offset)

    assert provider.list_calls == []


async def test_version_maps_content_and_copies_resource_files() -> None:
    snapshot = _detail()
    provider = _FakeReadProvider(detail=snapshot)
    application = SkillVersionReadApplicationV2(provider=provider)

    view = await application.version(skill_id="skill-1", version_number=2)

    assert provider.version_calls == [("skill-1", 2)]
    assert view.id == "version-2"
    assert view.skill_md_content == "# Skill"
    assert view.resource_files == {"env.sh": "export SKILL_ENV=1\n"}
    assert view.resource_files is not snapshot.resource_files
    assert view.created_at == "2026-01-02T03:04:05+00:00"


async def test_version_reports_typed_not_found_without_leaking_input() -> None:
    provider = _FakeReadProvider()
    application = SkillVersionReadApplicationV2(provider=provider)

    with pytest.raises(SkillVersionNotFoundV2) as error:
        await application.version(skill_id="skill-secret", version_number=42)

    assert "skill-secret" not in str(error.value)
    assert "42" not in str(error.value)


async def test_resolver_builds_sql_read_query_from_operation_db_session() -> None:
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    publication = await host.bootstrap(
        profile_path=_PROFILE_PATH,
        manifest_paths=(_MANIFEST_PATH,),
        generation=71,
        version=71,
    )
    assert publication.accepted is True
    db = AsyncSession()
    try:
        async with (
            await host.acquire() as generation,
            OperationContextV2(
                generation=generation,
                operation_id="skill-version-read:tenant-a",
                scope=ScopeV2(kind=ScopeKindV2.TENANT, tenant_id="tenant-a"),
            ) as operation,
        ):
            _ = operation.provide(OPERATION_DB_SESSION_SERVICE_V2, db)
            resolver = operation.require(SKILL_VERSION_APPLICATION_SERVICE_V2)
            services = resolver.resolve(operation)

            provider = services.read.provider
            assert isinstance(provider, SqlSkillVersionReadQueryV2)
            assert provider.versions._session is db
            assert operation.phase is FiberPhaseV2.ACTIVE
    finally:
        await db.close()
        await host.close()


async def test_resolver_requires_operation_db_session() -> None:
    host = PlatformPluginRuntimeHostV2(builtin_runtime_definitions_v2())
    publication = await host.bootstrap(
        profile_path=_PROFILE_PATH,
        manifest_paths=(_MANIFEST_PATH,),
        generation=72,
        version=72,
    )
    assert publication.accepted is True
    try:
        async with (
            await host.acquire() as generation,
            OperationContextV2(
                generation=generation,
                operation_id="skill-version-read:no-db",
                scope=ScopeV2(kind=ScopeKindV2.TENANT, tenant_id="tenant-a"),
            ) as operation,
        ):
            _ = operation.provide(OPERATION_DB_SESSION_SERVICE_V2, object())
            resolver = operation.require(SKILL_VERSION_APPLICATION_SERVICE_V2)

            with pytest.raises(RuntimeV2Error) as error:
                resolver.resolve(operation)

            assert error.value.code == "invalid_operation_db_session"
    finally:
        await host.close()
