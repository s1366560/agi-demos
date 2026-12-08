"""Check immutable publisher bytes against live platform revocations and scan results."""

import hashlib
from collections.abc import Awaitable, Callable

from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession

from src.infrastructure.adapters.secondary.persistence.models import PlatformPluginPackageModel
from src.infrastructure.plugins.v2.bundle_archive import BundleArchiveV2Error
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    SignedPackageBytesV2,
)


def require_catalog_state(revoked: bool, scan_status: str) -> None:
    if revoked:
        raise OptionalBusinessError("revoked", "this package version has been revoked")
    if scan_status == "failed":
        raise OptionalBusinessError("scan_failed", "this package version failed its security scan")


async def check_catalog_governance(db: AsyncSession, plugin: str, version: str) -> None:
    """Reject a withdrawn marketplace release without reading its archive."""
    governance = (
        await db.execute(
            select(
                PlatformPluginPackageModel.revoked,
                PlatformPluginPackageModel.security_scan_status,
            )
            .where(
                PlatformPluginPackageModel.plugin_id == plugin,
                PlatformPluginPackageModel.version == version,
            )
            .execution_options(populate_existing=True)
        )
    ).one_or_none()
    if governance is None:
        return
    require_catalog_state(bool(governance.revoked), str(governance.security_scan_status))


async def check_catalog_release(
    db: AsyncSession, plugin: str, version: str, archive: bytes
) -> None:
    governance = (
        await db.execute(
            select(
                PlatformPluginPackageModel.revoked,
                PlatformPluginPackageModel.security_scan_status,
                PlatformPluginPackageModel.artifact_digest,
            )
            .where(
                PlatformPluginPackageModel.plugin_id == plugin,
                PlatformPluginPackageModel.version == version,
            )
            .execution_options(populate_existing=True)
        )
    ).one_or_none()
    if governance is None:
        return
    require_catalog_state(bool(governance.revoked), str(governance.security_scan_status))
    if hashlib.sha256(archive).hexdigest() != governance.artifact_digest:
        raise OptionalBusinessError("conflict", "release bytes differ from the marketplace version")


async def activation_predecessor(
    reviewed_release: Callable[[str, str], Awaitable[SignedPackageBytesV2]],
    plugin: str,
    version: str | None,
) -> SignedPackageBytesV2 | None:
    """Consider only a still-eligible predecessor when preserving local commands."""
    if version is None:
        return None
    try:
        return await reviewed_release(plugin, version)
    except OptionalBusinessError as error:
        # A withdrawn predecessor cannot execute; do not block a separately reviewed
        # candidate on its account. Missing bytes and other integrity failures still fail.
        if error.code not in {"revoked", "scan_failed"}:
            raise
        return None
    except BundleArchiveV2Error as error:
        # Retired signer keys must not pin the active release: the trust
        # configuration moved on, so the predecessor can no longer be served and
        # cannot constrain a candidate that is still fully verified on its own.
        if error.code != "bundle_signature_invalid":
            raise
        return None
