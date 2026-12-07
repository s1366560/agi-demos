"""Protect dependants of a project plugin's previously selected service contract."""

import asyncio

from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession

from src.infrastructure.adapters.secondary.persistence.project_plugin_installation import (
    ProjectPluginInstallation as Installation,
    ProjectPluginRelease as Release,
)
from src.infrastructure.plugins.v2.project_plugin_package import admit_package
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
    SignedPackageBytesV2,
)


async def check_service_replacement(
    db: AsyncSession,
    scope: ScopeBindingV2,
    keys: tuple[str, ...],
    previous: Release,
    candidate: SignedPackageBytesV2,
) -> None:
    # An independently withdrawn release can still describe the contract being replaced.
    try:
        original = await asyncio.to_thread(
            admit_package,
            previous.archive,
            keys,
            frozenset(previous.permissions),
            scope,
        )
    except (ValueError, OptionalBusinessError):
        # A release that no longer passes trust/ABI checks cannot supply a live service.
        return
    dropped = {(r.service, r.version) for r in original.services.provides} - {
        (r.service, r.version) for r in candidate.services.provides
    }
    if not dropped:
        return
    rows = await db.execute(
        select(Release.archive, Release.permissions)
        .join(
            Installation,
            (Installation.project_id == Release.project_id)
            & (Installation.plugin_id == Release.plugin_id)
            & (Installation.active == Release.version),
        )
        .where(
            Release.project_id == scope.project_id,
            Release.tenant_id == scope.tenant_id,
            Installation.enabled.is_(True),
            Release.plugin_id != candidate.plugin_id,
        )
        .execution_options(populate_existing=True)
    )
    for raw, permissions in rows:
        try:
            consumer = await asyncio.to_thread(
                admit_package, raw, keys, frozenset(permissions), scope
            )
        except (ValueError, OptionalBusinessError):
            continue
        if any((r.service, r.version) in dropped for r in consumer.services.requires):
            raise OptionalBusinessError(
                "conflict", "an enabled project package requires the previous service contract"
            )
