"""An already-admitted release credential for one package invocation."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from src.host.operations.project_package_audit import PackageAudit
from src.host.packages.release_pin import AgentPackagePin
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    SignedPackageBytesV2,
)


@dataclass(frozen=True, slots=True)
class AdmissionTicket:
    """The release a caller already admitted. Frames present this, they do not re-sign it."""

    user_id: str
    tenant_id: str
    project_id: str
    plugin_id: str
    version: str
    digest: str
    authorization_epoch: int


class _CallAdmission(Protocol):
    async def pin_active_release(
        self, plugin: str, expected_digest: str | None, audit: PackageAudit | None = None
    ) -> tuple[AgentPackagePin, SignedPackageBytesV2]: ...

    async def pinned_package(self, pin: AgentPackagePin) -> SignedPackageBytesV2: ...


def _same_release(plugin: str, expected_digest: str | None, admitted: AgentPackagePin) -> None:
    if (plugin, expected_digest) != (admitted.plugin_id, admitted.digest):
        raise OptionalBusinessError("conflict", "invalid admitted release")


async def open_admitted_release(
    service: _CallAdmission,
    plugin: str,
    expected_digest: str | None,
    admitted: AgentPackagePin | None,
    admitted_package: SignedPackageBytesV2 | None,
    audit: PackageAudit | None,
) -> tuple[AgentPackagePin, SignedPackageBytesV2]:
    """Use an already admitted package, or verify the release when this is the first open."""
    if admitted_package is not None:
        if admitted is None or (admitted_package.plugin_id, admitted_package.digest) != (
            admitted.plugin_id,
            admitted.digest,
        ):
            raise OptionalBusinessError("conflict", "invalid admitted release")
        _same_release(plugin, expected_digest, admitted)
        return admitted, admitted_package
    if admitted is None:
        return await service.pin_active_release(plugin, expected_digest, audit)
    _same_release(plugin, expected_digest, admitted)
    return admitted, await service.pinned_package(admitted)


def issue_admission_ticket(*, user_id: str, pin: AgentPackagePin) -> AdmissionTicket:
    """Bind a ticket to the release pin produced by a full admission."""
    if not user_id or not pin.digest.startswith("sha256:") or not pin.version:
        raise OptionalBusinessError("conflict", "invalid admitted release")
    return AdmissionTicket(
        user_id=user_id,
        tenant_id=pin.tenant_id,
        project_id=pin.project_id,
        plugin_id=pin.plugin_id,
        version=pin.version,
        digest=pin.digest,
        authorization_epoch=pin.authorization_epoch,
    )
