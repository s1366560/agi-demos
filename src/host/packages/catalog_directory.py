"""Project signed installation metadata without loading executable bytes on every catalog read."""

import asyncio
import hashlib
import json
from collections import OrderedDict
from collections.abc import Awaitable, Callable
from dataclasses import asdict
from functools import partial
from typing import Any
from weakref import WeakValueDictionary

from fastapi import Request
from sqlalchemy import ColumnElement, or_, select
from sqlalchemy.ext.asyncio import AsyncSession

from src.host.packages.project_installation_view import (
    ReleaseMetadata,
    installation_metadata_view,
    market_installation,
)
from src.host.packages.release_governance import require_catalog_state
from src.infrastructure.adapters.secondary.persistence.models import PlatformPluginPackageModel
from src.infrastructure.adapters.secondary.persistence.project_plugin_installation import (
    ProjectPluginInstallation,
    ProjectPluginRelease,
)
from src.infrastructure.adapters.secondary.persistence.tenant_plugin_installation import (
    TenantPluginInstallation,
    TenantPluginRelease,
)
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    SignedPackageBytesV2,
)


def _digest(value: object) -> str:
    return hashlib.sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


class DirectoryCache:
    """Only renderer metadata is cached. Execution and authorization use the live release."""

    def __init__(self) -> None:
        self._views: OrderedDict[str, str] = OrderedDict()
        self._entries: OrderedDict[str, tuple[ReleaseMetadata, int]] = OrderedDict()
        self._bytes = 0
        self._limit = 8 * 1024 * 1024
        self._locks: WeakValueDictionary[str, asyncio.Lock] = WeakValueDictionary()

    def has_revision(self, selection: str, known_revision: str | None) -> bool:
        if known_revision is None or self._views.get(selection) != known_revision:
            return False
        self._views.move_to_end(selection)
        return True

    def remember_revision(self, selection: str, revision: str) -> None:
        self._views[selection] = revision
        self._views.move_to_end(selection)
        if len(self._views) > 512:
            self._views.popitem(last=False)

    async def get(
        self, key: str, load: Callable[[], Awaitable[ReleaseMetadata]]
    ) -> ReleaseMetadata:
        async with self._locks.setdefault(key, asyncio.Lock()):
            if key in self._entries:
                self._entries.move_to_end(key)
                return self._entries[key][0]
            metadata = await load()
            size = len(json.dumps(asdict(metadata)).encode()) + len(key)
            if size <= self._limit:
                while self._bytes + size > self._limit:
                    _, (_, evicted) = self._entries.popitem(last=False)
                    self._bytes -= evicted
                self._entries[key] = (metadata, size)
                self._bytes += size
            return metadata


def _directory_cache(request: Request) -> DirectoryCache:
    cache: DirectoryCache | None = getattr(request.app.state, "package_directory_cache", None)
    if cache is None:
        cache = request.app.state.package_directory_cache = DirectoryCache()
    return cache


async def installed_directory(
    request: Request,
    db: AsyncSession,
    *,
    tenant: str,
    project: str | None,
    principal: str,
    keys: tuple[str, ...],
    verify: Callable[[str, str], Awaitable[SignedPackageBytesV2]],
    known_revision: str | None,
) -> dict[str, Any]:
    cache = _directory_cache(request)
    kind = "project" if project is not None else "tenant"
    state_model = ProjectPluginInstallation if project is not None else TenantPluginInstallation
    release_model = ProjectPluginRelease if project is not None else TenantPluginRelease
    catalog = PlatformPluginPackageModel
    release_scope: ColumnElement[bool]
    if project is not None:
        scope_filter = ProjectPluginInstallation.project_id == project
        release_scope = (ProjectPluginRelease.project_id == project) & (
            ProjectPluginRelease.tenant_id == tenant
        )
    else:
        scope_filter = TenantPluginInstallation.tenant_id == tenant
        release_scope = TenantPluginRelease.tenant_id == tenant
    # Read the installation and both selected versions in a single database snapshot.
    rows = await db.execute(
        select(
            state_model,
            release_model.version,
            release_model.digest,
            release_model.permissions,
            catalog.artifact_digest,
            catalog.revoked,
            catalog.security_scan_status,
        )
        .outerjoin(
            release_model,
            release_scope
            & (release_model.plugin_id == state_model.plugin_id)
            & or_(
                release_model.version == state_model.active,
                release_model.version == state_model.desired,
            ),
        )
        .outerjoin(
            catalog,
            (catalog.plugin_id == release_model.plugin_id)
            & (catalog.version == release_model.version),
        )
        .where(scope_filter, state_model.desired.is_not(None))
        .order_by(state_model.plugin_id, release_model.version)
        .execution_options(populate_existing=True)
    )
    selections: dict[str, ProjectPluginInstallation | TenantPluginInstallation] = {}
    digests: dict[str, dict[str, str]] = {}
    fingerprints: dict[tuple[str, str], str] = {}
    governance: dict[tuple[str, str], tuple[bool, str]] = {}
    trust = _digest(sorted(keys))
    for state, version, digest, grants, artifact, revoked, scan in rows:
        plugin = state.plugin_id
        selections[plugin] = state
        if version is not None:
            digests.setdefault(plugin, {})[version] = digest
            governance[plugin, version] = bool(revoked), str(scan)
            fingerprints[plugin, version] = _digest(
                [
                    tenant,
                    project,
                    plugin,
                    version,
                    digest,
                    sorted(grants),
                    trust,
                    artifact,
                    revoked,
                    scan,
                ]
            )

    # A warm conditional read needs only installation state and immutable release identities.
    # Membership was checked by the caller, and the current trust policy is in the selection.
    selection = _digest(
        [
            principal,
            tenant,
            project,
            trust,
            [
                [
                    p,
                    s.desired,
                    s.active,
                    s.enabled,
                    s.previous,
                    s.revision,
                    s.generation,
                    s.failure,
                    s.retention,
                ]
                for p, s in selections.items()
            ],
            list(fingerprints.values()),
        ]
    )
    if cache.has_revision(selection, known_revision):
        return {"revision": known_revision, "principal_id": principal, "unchanged": True}

    expected = {
        (plugin, version)
        for plugin, state in selections.items()
        for version in (state.active, state.desired)
        if version is not None
    }
    verified = set()

    async def describe(plugin: str, version: str) -> ReleaseMetadata:
        key = fingerprints.get((plugin, version))
        if key is None:
            raise OptionalBusinessError("not_recorded", "package version is unavailable")

        async def load() -> ReleaseMetadata:
            package = await verify(plugin, version)
            if (package.plugin_id, package.version, package.digest) != (
                plugin,
                version,
                digests[plugin][version],
            ):
                raise OptionalBusinessError(
                    "conflict", "release differs from the catalog selection"
                )
            return ReleaseMetadata.from_package(package, kind)

        require_catalog_state(*governance[plugin, version])
        metadata = await cache.get(key, load)
        verified.add((plugin, version))
        return metadata

    items = []
    for plugin, installation in selections.items():
        view = await installation_metadata_view(
            plugin, installation, digests.get(plugin, {}), partial(describe, plugin)
        )
        items.append(market_installation(plugin, view, kind))
    revision = _digest([principal, tenant, project, trust, items])
    if verified == expected:
        cache.remember_revision(selection, revision)
    result: dict[str, Any] = {"revision": revision, "principal_id": principal}
    if revision == known_revision:
        return {**result, "unchanged": True}
    return {**result, "items": items}
