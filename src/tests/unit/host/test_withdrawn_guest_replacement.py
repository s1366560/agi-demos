"""A withdrawn or signer-retired active guest may be replaced, but never called or re-enabled."""

import base64
import hashlib
from types import SimpleNamespace

import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from src.host.operations.capability_providers import SCOPE_READ
from src.host.operations.tenant_commands import TenantPackageContext, tenant_command
from src.host.packages.tenant_installation import TenantPackageService
from src.infrastructure.adapters.secondary.persistence.models import PlatformPluginPackageModel
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError
from src.tests.unit.host.test_signed_command_binding import BASE, PLUGIN, _release
from src.tests.unit.routers.test_optional_business_http_v2 import (
    http as _http,
    publisher as _publisher,
)

http = _http
publisher = _publisher
pytestmark = pytest.mark.unit
WITHDRAWALS = [(True, "passed", "revoked"), (False, "failed", "scan_failed")]


def _catalog(raw: bytes, version: str) -> PlatformPluginPackageModel:
    digest = hashlib.sha256(raw).hexdigest()
    return PlatformPluginPackageModel(
        plugin_id=PLUGIN,
        version=version,
        publisher="test",
        artifact_digest=digest,
        artifact_registry="registry.example.test",
        artifact_repository="fixture/notes",
        oci_manifest_digest=digest,
        security_scan_status="passed",
        revoked=False,
    )


def _rotated_trust() -> tuple[Ed25519PrivateKey, str]:
    key = Ed25519PrivateKey.generate()
    public = key.public_key().public_bytes(
        serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo
    )
    return key, public.decode()


@pytest.mark.parametrize("http", ["full", "package-kernel"], indirect=True)
async def test_project_can_replace_retired_key_release(
    http, publisher, db_session, tmp_path, monkeypatch
):
    client, keys = http
    headers = {"Authorization": f"Bearer {keys['owner']}"}

    async def post(path, **body):
        return await client.post(
            f"{BASE}/{path}",
            headers=headers,
            json={"tenant_id": "t", "project_id": "p", **body},
        )

    async def stage(raw):
        return await post(
            "install",
            archive_base64=base64.b64encode(raw).decode(),
            approved_permissions=[SCOPE_READ, "tools.execute", "ui.slot"],
        )

    old = _release(tmp_path, publisher[1].signer, "1.0.0")
    assert (await stage(old)).is_success
    assert (await post(f"{PLUGIN}/enable")).is_success
    assert (await post(f"{PLUGIN}/commands", command_id="read")).json()["build"] == "1.0.0"

    key, rotated = _rotated_trust()
    monkeypatch.setattr(
        client._transport.app.state, "plugin_marketplace_trusted_public_keys_v2", (rotated,)
    )
    new = _release(tmp_path, key, "2.0.0")
    assert (await stage(new)).is_success
    enabled = await post(f"{PLUGIN}/enable")
    assert enabled.is_success, enabled.text
    assert (await post(f"{PLUGIN}/commands", command_id="read")).json()["build"] == "2.0.0"


async def test_tenant_can_replace_retired_key_release(
    publisher, db_session, test_tenant_db, test_user, tmp_path
):
    public, release = publisher
    old = _release(tmp_path, release.signer, "1.0.0")
    first = TenantPackageService(db_session, test_tenant_db.id, (public,), test_user.id)
    package = await first.inspect(old)
    state = await first.state(PLUGIN)
    await first.record(
        old,
        package.approved_permissions,
        state.revision if state else 0,
        package.digest,
        identity=None,
        activate=True,
    )

    key, rotated = _rotated_trust()
    new = _release(tmp_path, key, "2.0.0")
    second = TenantPackageService(db_session, test_tenant_db.id, (rotated,), test_user.id)
    candidate = await second.inspect(new)
    state = await second.state(PLUGIN)
    await second.record(
        new,
        candidate.approved_permissions,
        state.revision,
        candidate.digest,
        identity=None,
        activate=True,
    )
    assert (await second.active(PLUGIN, candidate.digest)).version == "2.0.0"


@pytest.mark.parametrize(("revoked", "scan", "code"), WITHDRAWALS)
async def test_project_can_replace_withdrawn_guest(
    http, publisher, db_session, tmp_path, revoked, scan, code
):
    client, keys = http
    headers = {"Authorization": f"Bearer {keys['owner']}"}
    signer = publisher[1].signer

    async def post(path, **body):
        return await client.post(
            f"{BASE}/{path}",
            headers=headers,
            json={"tenant_id": "t", "project_id": "p", **body},
        )

    async def stage(raw):
        return await post(
            "install",
            archive_base64=base64.b64encode(raw).decode(),
            approved_permissions=[SCOPE_READ, "tools.execute", "ui.slot"],
        )

    old, blocked, good = (_release(tmp_path, signer, f"{i}.0.0") for i in (1, 2, 3))
    old_row, blocked_row = _catalog(old, "1.0.0"), _catalog(blocked, "2.0.0")
    db_session.add_all([old_row, blocked_row])
    await db_session.commit()
    assert (await stage(old)).is_success
    assert (await post(f"{PLUGIN}/enable")).is_success
    assert (await stage(blocked)).is_success
    old_row.revoked = blocked_row.revoked = revoked
    old_row.security_scan_status = blocked_row.security_scan_status = scan
    await db_session.commit()

    assert (await post(f"{PLUGIN}/commands", command_id="read")).status_code == 403
    rejected = await post(f"{PLUGIN}/enable")
    assert rejected.status_code == 409, rejected.text
    reason = "revoked" if code == "revoked" else "security scan"
    assert reason in rejected.text
    assert (await stage(good)).is_success
    replacement = await post(f"{PLUGIN}/enable")
    assert replacement.is_success, replacement.text
    result = await post(f"{PLUGIN}/commands", command_id="read")
    assert result.is_success and result.json()["build"] == "3.0.0"


@pytest.mark.parametrize(("revoked", "scan", "code"), WITHDRAWALS)
async def test_tenant_can_replace_withdrawn_guest(
    publisher, db_session, test_tenant_db, test_user, tmp_path, revoked, scan, code
):
    public, release = publisher
    service = TenantPackageService(db_session, test_tenant_db.id, (public,), test_user.id)

    async def stage(raw, *, activate=False):
        package = await service.inspect(raw)
        current = await service.state(PLUGIN)
        return await service.record(
            raw,
            package.approved_permissions,
            current.revision if current else 0,
            package.digest,
            identity=None,
            activate=activate,
        )

    old, blocked, good = (_release(tmp_path, release.signer, f"{i}.0.0") for i in (1, 2, 3))
    old_row, blocked_row = _catalog(old, "1.0.0"), _catalog(blocked, "2.0.0")
    db_session.add_all([old_row, blocked_row])
    await db_session.commit()
    first = await stage(old, activate=True)
    await stage(blocked)
    old_row.revoked = blocked_row.revoked = revoked
    old_row.security_scan_status = blocked_row.security_scan_status = scan
    await db_session.commit()

    with pytest.raises(OptionalBusinessError) as old_error:
        await service.active(PLUGIN, first.digest)
    assert old_error.value.code == code
    state = await service.state(PLUGIN)
    with pytest.raises(OptionalBusinessError) as new_error:
        await service.mutate(PLUGIN, "enable", state.revision)
    assert new_error.value.code == code

    candidate = await stage(good)
    state = await service.state(PLUGIN)
    await service.mutate(PLUGIN, "enable", state.revision)
    active = await service.active(PLUGIN, candidate.digest)
    ctx = TenantPackageContext(
        request=SimpleNamespace(), db=db_session, user=test_user, scope=service.scope
    )
    assert (await tenant_command(ctx, active, "read", {}))["build"] == "3.0.0"
