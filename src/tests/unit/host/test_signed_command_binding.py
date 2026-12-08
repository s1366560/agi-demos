"""An independent publisher's command executes the active release and its signed powers."""

import base64
import hashlib
import json
from pathlib import Path
from types import SimpleNamespace

import pytest
import wasmtime
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from src.host.operations.capability_providers import SCOPE_READ
from src.host.operations.tenant_commands import TenantPackageContext, tenant_command
from src.host.packages.tenant_installation import TenantPackageService, tenant_package
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    TenantBindingV2,
)
from src.tests.unit.routers.test_optional_business_http_v2 import (
    http as _http,
    publisher as _publisher,
)

http = _http
publisher = _publisher
pytestmark = pytest.mark.unit
BASE = "/api/v1/platform-plugins/v2/optional-business"
PLUGIN = "independent.notes"


def _release(
    root: Path,
    signer: Ed25519PrivateKey,
    version: str,
    capability: str = SCOPE_READ,
    *,
    plugin_id: str = PLUGIN,
) -> bytes:
    from memstack_plugin_sdk.pack import build

    # Prefix the actual input with a version-specific object member, then return it.
    prefix = json.dumps({"build": version})[:-1] + ',"call":'
    offset = 65536
    wasm = wasmtime.wat2wasm(
        f"""(module
          (memory (export "memory") 2)
          (data (i32.const {offset}) {json.dumps(prefix)})
          (func (export "invoke") (param $len i32) (result i32)
            (memory.copy (i32.const {offset + len(prefix)}) (i32.const 0) (local.get $len))
            (i32.store8 (i32.add (i32.const {offset + len(prefix)}) (local.get $len)) (i32.const 125))
            (i32.add (local.get $len) (i32.const {len(prefix) + 1}))))"""
    )
    (root / "module.wasm").write_bytes(wasm)
    page = b"export default () => {};"
    (root / "page.js").write_bytes(page)
    obj = {"type": "object"}
    tool = {
        "name": "inspect",
        "abi": "invoke",
        "input_schema": obj,
        "output_schema": obj,
        "permissions": ["tools.execute", capability],
    }
    command = {
        "id": "read",
        "kind": "guest",
        "scope": "shared",
        "tool": "inspect",
        "accepts_input": True,
        "permissions": [capability],
        "host_capabilities": [capability],
        "input_schema": obj,
        "output_schema": obj,
        "payload": {},
    }
    manifest = {
        "schema": "memstack.plugin.contributions/2",
        "generation": 1,
        "scope": {"kind": "shared"},
        "events": {"emits": [], "handles": []},
        "config_schema": obj,
        "tools": [tool],
        "commands": [command],
        "pages": [
            {
                "id": "notes",
                "scope": "tenant",
                "title": "Notes",
                "routes": ["/tenant/:tenantId/notes"],
                "targets": ["web"],
                "entry": {
                    "path": "page.js",
                    "digest": "sha256:" + hashlib.sha256(page).hexdigest(),
                },
                "commands": ["read"],
                "device_tools": [],
            }
        ],
    }
    (root / "contributions.json").write_text(json.dumps(manifest))
    spec = root / "package.json"
    spec.write_text(
        json.dumps(
            {
                "plugin_id": plugin_id,
                "version": version,
                "target": "python",
                "tool_name": "inspect",
                "wasm": "module.wasm",
                "contribution": "contributions.json",
            }
        )
    )
    return build(spec, signer)


async def test_independent_guest_uses_installed_bytes_on_upgrade_and_rollback(
    http, publisher, tmp_path
):
    client, keys = http
    scope = {"tenant_id": "t", "project_id": "p"}
    headers = {"Authorization": f"Bearer {keys['owner']}"}

    async def post(path: str, **data):
        return await client.post(BASE + "/" + path, json={**scope, **data}, headers=headers)

    for version in ("1.0.0", "2.0.0"):
        raw = _release(tmp_path, publisher[1].signer, version)
        body = {"archive_base64": base64.b64encode(raw).decode()}
        denied = await post("install", **body, approved_permissions=["tools.execute", "ui.slot"])
        assert not denied.is_success
        installed = await post(
            "install", **body, approved_permissions=[SCOPE_READ, "tools.execute", "ui.slot"]
        )
        assert installed.is_success, installed.text
        enabled = await post(PLUGIN + "/enable")
        assert enabled.is_success, enabled.text
        result = await post(
            PLUGIN + "/commands", command_id="read", payload={"project_id": "not-the-host"}
        )
        assert result.is_success, result.text
        assert result.json() == {
            "build": version,
            "call": {
                "schema": "memstack.guest-input/1",
                "capabilities": {SCOPE_READ: scope},
                "input": {"project_id": "not-the-host"},
            },
        }
    unusable = _release(tmp_path, publisher[1].signer, "3.0.0", "app.billing.plan.write")
    staged = await post(
        "install",
        archive_base64=base64.b64encode(unusable).decode(),
        approved_permissions=["app.billing.plan.write", "tools.execute", "ui.slot"],
    )
    assert staged.is_success, staged.text
    failed = await post(PLUGIN + "/enable")
    assert failed.status_code == 409 and "app.billing.plan.write" in failed.text
    assert (await post(PLUGIN + "/commands", command_id="read")).json()["build"] == "2.0.0"
    assert (await post(PLUGIN + "/rollback")).is_success
    assert (await post(PLUGIN + "/commands", command_id="read")).json()["build"] == "1.0.0"


async def test_tenant_guest_receives_only_bound_tenant_data(
    tmp_path, publisher, db_session, test_tenant_db, test_user
):
    public, release = publisher
    raw = _release(tmp_path, release.signer, "1.3.0")
    scope = TenantBindingV2(tenant_id=test_tenant_db.id)
    package = tenant_package(raw, (public,), scope)
    ctx = TenantPackageContext(
        request=SimpleNamespace(),
        db=SimpleNamespace(),
        user=SimpleNamespace(id="member"),
        scope=scope,
    )
    result = await tenant_command(ctx, package, "read", {"tenant_id": "some-other-tenant"})
    assert result["build"] == "1.3.0"
    assert result["call"]["capabilities"] == {
        SCOPE_READ: {"tenant_id": scope.tenant_id, "project_id": None}
    }
    assert result["call"]["input"] == {"tenant_id": "some-other-tenant"}
    service = TenantPackageService(db_session, scope.tenant_id, (public,), test_user.id)
    await service.record(
        raw, package.approved_permissions, 0, package.digest, identity=None, activate=True
    )
    unsupported = _release(tmp_path, release.signer, "1.4.0", "app.unknown.read")
    candidate = await service.inspect(unsupported)
    state = await service.state(PLUGIN)
    await service.record(
        unsupported,
        candidate.approved_permissions,
        state.revision,
        candidate.digest,
        identity=None,
        activate=False,
    )
    state = await service.state(PLUGIN)
    with pytest.raises(OptionalBusinessError, match="no trusted provider.*app.unknown.read"):
        await service.mutate(PLUGIN, "enable", state.revision)
    assert (await service.active(PLUGIN, package.digest)).version == "1.3.0"


def test_signed_kind_and_registered_capabilities_determine_binding(monkeypatch):
    from dataclasses import replace

    from memstack_plugin_sdk.contract import CONTRIBUTION_SCHEMA_V2, CommandContribution

    from src.host.operations import command_binding

    # A tool may use an existing business tool name without acquiring any host adapter.
    command = CommandContribution(
        command_id="read",
        kind="tool",
        tool="billing.tenant-account",
        payload={},
        permissions=frozenset({"tools.execute"}),
        input_schema={"type": "object"},
        output_schema={"type": "object"},
    )
    assert (
        command_binding.bind_command("memstack-billing", CONTRIBUTION_SCHEMA_V2, command).executor
        == "tool"
    )
    caps = frozenset({SCOPE_READ, "app.fixture.info"})
    monkeypatch.setattr(
        command_binding,
        "PROVIDERS",
        {**command_binding.PROVIDERS, "app.fixture.info": lambda _: {"version": 1}},
    )
    guest = replace(command, kind="guest", host_capabilities=caps, permissions=caps)
    binding = command_binding.bind_command(PLUGIN, CONTRIBUTION_SCHEMA_V2, guest)
    data = binding.tool_input({}, TenantBindingV2(tenant_id="selected"))
    assert data["capabilities"] == {
        SCOPE_READ: {"tenant_id": "selected", "project_id": None},
        "app.fixture.info": {"version": 1},
    }


async def test_official_tenant_agent_uses_reviewed_permissions_and_its_tenant_scope(
    publisher, db_session, test_user, test_tenant_db
):
    from dataclasses import replace

    from plugins.business.agent.release import build_release
    from src.host.operations.business_guest.grant import issue_grant
    from src.host.operations.command_binding import bind_command
    from src.infrastructure.adapters.secondary.persistence.models import (
        Project,
        Tenant,
        UserProject,
    )

    public, release = publisher
    scope = TenantBindingV2(tenant_id=test_tenant_db.id)
    service = TenantPackageService(db_session, scope.tenant_id, (public,), test_user.id)
    raw = build_release("localhost:5000/test@sha256:" + "a" * 64, "1.8.29", release.signer)
    pkg = await service.inspect(raw)
    await service.record(raw, pkg.approved_permissions, 0, pkg.digest, identity=None, activate=True)
    active = await service.active("memstack-agent", pkg.digest)
    ctx = TenantPackageContext(
        request=SimpleNamespace(), db=db_session, user=test_user, scope=scope
    )
    assert await tenant_command(ctx, active, "tenant-session-list", {}) == {"items": []}

    db_session.add(
        Tenant(id="other-tenant", name="Other", slug="other-tenant", owner_id=test_user.id)
    )
    await db_session.flush()
    db_session.add(
        Project(id="other-project", tenant_id="other-tenant", name="Other", owner_id=test_user.id)
    )
    await db_session.flush()
    db_session.add(UserProject(id="other-member", user_id=test_user.id, project_id="other-project"))
    await db_session.commit()
    with pytest.raises(OptionalBusinessError, match="project unavailable"):
        await tenant_command(
            ctx, active, "tenant-session-create", {"project_id": "other-project", "title": "test"}
        )

    command = next(c for c in active.contribution.commands if c.command_id == "tenant-session-open")
    with pytest.raises(OptionalBusinessError, match="no trusted provider"):
        bind_command(
            active.plugin_id, active.contribution.schema_id, replace(command, scope="project")
        )
    with pytest.raises(OptionalBusinessError, match="not granted"):
        issue_grant(
            plugin_id=active.plugin_id,
            command_id=command.command_id,
            release_digest=active.digest,
            operation="app.agent.tenant.open",
            approved_permissions=command.permissions,
        )


@pytest.mark.parametrize("http", ["full"], indirect=True)
@pytest.mark.parametrize("legacy", [False, True], ids=["declared-capability", "v1-host-operation"])
async def test_signed_workspace_command_uses_the_directory_guest(
    http, publisher, tmp_path, monkeypatch, legacy
):
    client, keys = http
    plugin = "memstack-workspace"
    operation = "app.workspace.directory.read"
    if legacy:
        release, _ = publisher[1](plugin_id=plugin, application_command={"read": operation})
        archive = release["archive_base64"]
    else:
        raw = _release(tmp_path, publisher[1].signer, "1.0.0", operation, plugin_id=plugin)
        archive = base64.b64encode(raw).decode()
    headers = {"Authorization": f"Bearer {keys['owner']}"}

    async def post(path, **data):
        return await client.post(
            f"{BASE}/{path}", json={"tenant_id": "t", "project_id": "p", **data}, headers=headers
        )

    calls = []

    async def read_directory(ctx, plugin_id, name, params, progress):
        calls.append((plugin_id, name, ctx.scope.tenant_id, ctx.scope.project_id))
        return {
            "status": 200,
            "body": [
                {
                    "id": "w",
                    "tenant_id": "t",
                    "project_id": "p",
                    "name": "Workspace",
                    "office_status": "open",
                    "is_archived": False,
                    "private": "hidden",
                }
            ],
        }

    monkeypatch.setattr("src.host.operations.business_guest.data_plane.invoke_data", read_directory)
    denied = await post(
        "install", archive_base64=archive, approved_permissions=["tools.execute", "ui.slot"]
    )
    assert not denied.is_success
    assert calls == []
    installed = await post(
        "install",
        archive_base64=archive,
        approved_permissions=["tools.execute", "ui.slot", operation],
    )
    assert installed.is_success, installed.text
    enabled = await post(f"{plugin}/enable")
    assert enabled.is_success, enabled.text
    result = await post(f"{plugin}/commands", command_id="read", payload={})
    assert result.is_success, result.text
    assert result.json() == {
        "rows": [{"id": "w", "name": "Workspace", "office_status": "open", "is_archived": False}]
    }
    assert calls == [(plugin, "workspace.core", "t", "p")]
    disabled = await post(f"{plugin}/disable")
    assert disabled.is_success, disabled.text
    assert not (await post(f"{plugin}/commands", command_id="read", payload={})).is_success
    assert len(calls) == 1
