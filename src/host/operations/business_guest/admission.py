"""Re-read the admitted release before a guest asks for another host capability."""

from __future__ import annotations

from typing import Protocol

from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession

from src.host.operations.business_guest.grant import GrantWitness
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError


class _Scope(Protocol):
    @property
    def tenant_id(self) -> str: ...


class AdmissionContext(Protocol):
    @property
    def db(self) -> AsyncSession: ...

    @property
    def scope(self) -> _Scope: ...


async def _project_admission(
    ctx: AdmissionContext, plugin_id: str, project_id: str
) -> tuple[str, frozenset[str]]:
    from src.infrastructure.adapters.secondary.persistence.project_plugin_installation import (
        ProjectPluginInstallation,
        ProjectPluginRelease,
    )

    state = await ctx.db.get(
        ProjectPluginInstallation, (project_id, plugin_id), populate_existing=True
    )
    version = None if state is None else state.active
    if state is None or not state.enabled or not version:
        raise OptionalBusinessError("forbidden", "guest grant is no longer valid")
    release = await ctx.db.scalar(
        select(ProjectPluginRelease)
        .filter_by(
            project_id=project_id,
            tenant_id=ctx.scope.tenant_id,
            plugin_id=plugin_id,
            version=version,
        )
        .execution_options(populate_existing=True)
    )
    if release is None:
        raise OptionalBusinessError("forbidden", "guest grant is no longer valid")
    return str(release.digest), frozenset(release.permissions)


async def _tenant_admission(ctx: AdmissionContext, plugin_id: str) -> tuple[str, frozenset[str]]:
    from src.infrastructure.adapters.secondary.persistence.tenant_plugin_installation import (
        TenantPluginInstallation,
        TenantPluginRelease,
    )

    state = await ctx.db.get(
        TenantPluginInstallation, (ctx.scope.tenant_id, plugin_id), populate_existing=True
    )
    version = None if state is None else state.active
    if state is None or not state.enabled or not version:
        raise OptionalBusinessError("forbidden", "guest grant is no longer valid")
    release = await ctx.db.scalar(
        select(TenantPluginRelease)
        .filter_by(tenant_id=ctx.scope.tenant_id, plugin_id=plugin_id, version=version)
        .execution_options(populate_existing=True)
    )
    if release is None:
        raise OptionalBusinessError("forbidden", "guest grant is no longer valid")
    return str(release.digest), frozenset(release.permissions)


async def read_current_admission(
    ctx: AdmissionContext, plugin_id: str
) -> tuple[str, frozenset[str]]:
    project_id = getattr(ctx.scope, "project_id", None)
    if project_id:
        return await _project_admission(ctx, plugin_id, str(project_id))
    return await _tenant_admission(ctx, plugin_id)


class LiveWitness:
    def __init__(self, ctx: AdmissionContext, plugin_id: str) -> None:
        self._ctx = ctx
        self._plugin_id = plugin_id

    async def current(self) -> tuple[str, frozenset[str]]:
        return await read_current_admission(self._ctx, self._plugin_id)


def live_witness(ctx: AdmissionContext, plugin_id: str) -> GrantWitness:
    return LiveWitness(ctx, plugin_id)
