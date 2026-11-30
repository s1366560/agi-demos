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


async def read_current_admission(
    ctx: AdmissionContext, plugin_id: str
) -> tuple[str, frozenset[str]]:
    scope = ctx.scope
    project_id = getattr(scope, "project_id", None)
    if project_id:
        from src.infrastructure.adapters.secondary.persistence.project_plugin_installation import (
            ProjectPluginInstallation,
            ProjectPluginRelease,
        )

        state = await ctx.db.get(
            ProjectPluginInstallation, (project_id, plugin_id), populate_existing=True
        )
        model = ProjectPluginRelease
        identity = {
            "project_id": project_id,
            "tenant_id": scope.tenant_id,
            "plugin_id": plugin_id,
        }
    else:
        from src.infrastructure.adapters.secondary.persistence.tenant_plugin_installation import (
            TenantPluginInstallation,
            TenantPluginRelease,
        )

        state = await ctx.db.get(
            TenantPluginInstallation, (scope.tenant_id, plugin_id), populate_existing=True
        )
        model = TenantPluginRelease
        identity = {"tenant_id": scope.tenant_id, "plugin_id": plugin_id}
    version = None if state is None else state.active
    if state is None or not state.enabled or not version:
        raise OptionalBusinessError("forbidden", "guest grant is no longer valid")
    release = await ctx.db.scalar(
        select(model)
        .filter_by(**identity, version=version)
        .execution_options(populate_existing=True)
    )
    if release is None:
        raise OptionalBusinessError("forbidden", "guest grant is no longer valid")
    return str(release.digest), frozenset(release.permissions)


class LiveWitness:
    def __init__(self, ctx: AdmissionContext, plugin_id: str) -> None:
        self._ctx = ctx
        self._plugin_id = plugin_id

    async def current(self) -> tuple[str, frozenset[str]]:
        return await read_current_admission(self._ctx, self._plugin_id)


def live_witness(ctx: AdmissionContext, plugin_id: str) -> GrantWitness:
    return LiveWitness(ctx, plugin_id)
