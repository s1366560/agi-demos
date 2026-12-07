"""Provider readiness during upgrades and authorization on a forwarding kernel's receiver."""

import base64
import json
from dataclasses import replace
from types import SimpleNamespace

import httpx
import pytest

from plugins.business.guest_runtime import host_data
from src.host.operations import guest_binding, guest_transport
from src.host.operations.capability_providers import SCOPE_READ
from src.host.operations.guest_catalog import AGENT_TOOLS, host_capabilities
from src.infrastructure.plugins.v2.project_package_execution import dispatch_project_command
from src.infrastructure.plugins.v2.project_plugin_package import admit_package
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)
from src.tests.unit.host.test_signed_command_binding import BASE, _release
from src.tests.unit.routers import test_optional_business_http_v2 as fixtures

http = fixtures.http
publisher = fixtures.publisher

pytestmark = pytest.mark.unit


@pytest.fixture
def post(http):
    client, keys = http

    async def request(path, **data):
        return await client.post(
            f"{BASE}/{path}",
            json={"tenant_id": "t", "project_id": "p", **data},
            headers={"Authorization": f"Bearer {keys['owner']}"},
        )

    return request


async def _install(post, raw, capability):
    result = await post(
        "install",
        archive_base64=base64.b64encode(raw).decode(),
        approved_permissions=["tools.execute", "ui.slot", capability],
    )
    assert result.is_success, result.text


@pytest.mark.parametrize("http", ["full"], indirect=True)
@pytest.mark.parametrize("legacy_candidate", [False, True], ids=["v2", "v1"])
async def test_missing_directory_provider_preserves_active_release(
    post, publisher, tmp_path, monkeypatch, legacy_candidate
):
    plugin = "memstack-workspace"
    operation = "app.workspace.directory.read"
    _, publish = publisher
    active = _release(tmp_path, publish.signer, "1.0.0", SCOPE_READ, plugin_id=plugin)
    await _install(post, active, SCOPE_READ)
    assert (await post(f"{plugin}/enable")).is_success

    if legacy_candidate:
        body, _ = publish("2.0.0", plugin_id=plugin, application_command={"read": operation})
        candidate = base64.b64decode(body["archive_base64"])
    else:
        candidate = _release(tmp_path, publish.signer, "2.0.0", operation, plugin_id=plugin)
    await _install(post, candidate, operation)
    assert operation in host_capabilities()
    with monkeypatch.context() as missing:
        missing.delitem(host_data._DATA, (plugin, "workspace.core"))
        assert operation not in host_capabilities()
        failed = await post(f"{plugin}/enable")
        assert failed.status_code == 409
        assert operation in failed.json()["detail"]
        served = await post(f"{plugin}/commands", command_id="read")
        assert served.is_success, served.text
        assert served.json()["build"] == "1.0.0"
    retried = await post(f"{plugin}/enable")
    assert retried.is_success, retried.text


def _forwarding_kernel(http, receiver, scope, monkeypatch):
    # Send the kernel's real HTTP request through the application's ASGI router.
    client, keys = http
    origin = "https://application.example"
    state = SimpleNamespace(package_application_runtime_origin=origin)
    request = SimpleNamespace(
        app=SimpleNamespace(state=state), headers={"authorization": f"Bearer {keys['owner']}"}
    )
    kernel = SimpleNamespace(scope=scope, request=request)

    async def receive(request):
        assert request.url.host == "application.example"
        with monkeypatch.context() as application:
            application.setattr(guest_binding, "_binding", receiver)
            application.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: True)
            return await client.send(request)

    async_client = httpx.AsyncClient
    monkeypatch.setattr(
        httpx,
        "AsyncClient",
        lambda **kw: async_client(transport=httpx.MockTransport(receive), **kw),
    )
    monkeypatch.setattr(guest_binding, "_binding", None)
    monkeypatch.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: False)
    return kernel


@pytest.mark.parametrize("http", ["full"], indirect=True)
async def test_forwarded_new_agent_operation_uses_receiver_live_grant(
    post, http, publisher, tmp_path, monkeypatch
):
    plugin, operation = "memstack-agent", "app.agent.version.read"
    scope = ScopeBindingV2(tenant_id="t", project_id="p")
    assert operation not in AGENT_TOOLS.values()
    public, publish = publisher
    raw = _release(tmp_path, publish.signer, "1.0.0", operation, plugin_id=plugin)
    approved = frozenset({"tools.execute", "ui.slot", operation})
    package = admit_package(raw, (public,), approved, scope)

    live = guest_binding.require_guest_binding()
    doc = live.agent_channel_document()
    path = "/api/v1/agent/version"
    doc["operations"][operation] = {"http": [{"method": "GET", "path": path}]}
    receiver = replace(
        live,
        capabilities={**live.capabilities, operation: plugin},
        agent_channel_document=lambda: doc,
    )
    monkeypatch.setattr(guest_binding, "_binding", receiver)
    await _install(post, raw, operation)
    assert (await post(f"{plugin}/enable")).is_success

    read = {"method": "http", "params": {"method": "GET", "path": path, "absolute": True}}
    reads = []

    async def guest(module, start, serve, progress, **kwargs):
        assert start["operation"] == operation
        assert (start["tenant_id"], start["project_id"]) == ("t", "p")
        result, error, _ = await serve(read, None)
        assert error is None
        reads.append(result)
        if start["payload"].get("revoke"):
            disabled = await post(f"{plugin}/disable")
            assert disabled.is_success, disabled.text
            result, error, detail = await serve(read, None)
            assert result is None and error == "forbidden" and "no longer valid" in detail
            raise OptionalBusinessError(error, detail)
        return result

    async def version(app, **kwargs):
        assert kwargs["method"] == "GET" and kwargs["path"] == path
        return 200, {"version": "1.0.0"}

    monkeypatch.setattr(guest_transport, "invoke_guest", guest)
    monkeypatch.setattr("src.host.operations.agent_package.bridge.invoke_admitted_route", version)
    kernel = _forwarding_kernel(http, receiver, scope, monkeypatch)
    with monkeypatch.context() as missing:
        missing.delitem(doc["operations"], operation)
        with pytest.raises(OptionalBusinessError, match="Application runtime returned HTTP 403"):
            await dispatch_project_command(package, scope, "read", application=kernel)
        assert reads == []

    version_info = {"version": "1.0.0"}
    assert (
        await dispatch_project_command(package, scope, "read", application=kernel) == version_info
    )
    with pytest.raises(OptionalBusinessError, match="Application runtime returned HTTP 403"):
        await dispatch_project_command(package, scope, "read", {"revoke": True}, application=kernel)
    assert reads == [version_info, version_info]


@pytest.mark.parametrize("http", ["package-kernel"], indirect=True)
@pytest.mark.parametrize("with_local_command", [False, True], ids=["guest-only", "mixed"])
async def test_standalone_upgrade_requires_an_execution_target(
    http, post, publisher, tmp_path, monkeypatch, with_local_command
):
    from memstack_plugin_sdk.pack import build

    state = http[0]._transport.app.state
    assert state.package_kernel_requires_application_runtime
    monkeypatch.delattr(state, "package_application_runtime_origin", raising=False)
    monkeypatch.setattr(guest_binding, "_binding", None)
    monkeypatch.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: False)
    plugin, operation = "memstack-agent", "app.agent.version.read"
    _, publish = publisher

    active = _release(tmp_path, publish.signer, "1.0.0", SCOPE_READ, plugin_id=plugin)
    await _install(post, active, SCOPE_READ)
    assert (await post(f"{plugin}/enable")).is_success
    candidate = _release(tmp_path, publish.signer, "2.0.0", operation, plugin_id=plugin)
    if with_local_command:
        manifest = tmp_path / "contributions.json"
        doc = json.loads(manifest.read_bytes())
        local = {
            **doc["commands"][0],
            "id": "inspect-locally",
            "permissions": ["tools.execute"],
            "kind": "tool",
            "host_capabilities": [],
        }
        doc["commands"].append(local)
        manifest.write_text(json.dumps(doc))
        candidate = build(tmp_path / "package.json", publish.signer)
    await _install(post, candidate, operation)
    failed = await post(f"{plugin}/enable")
    assert failed.status_code == 409 and operation in failed.json()["detail"]
    served = await post(f"{plugin}/commands", command_id="read")
    assert served.status_code == 200 and served.json()["build"] == "1.0.0"

    monkeypatch.setattr(
        state, "package_application_runtime_origin", "https://application.example", raising=False
    )
    enabled = await post(f"{plugin}/enable")
    assert enabled.is_success, enabled.text


@pytest.mark.parametrize("http", ["package-kernel"], indirect=True)
@pytest.mark.parametrize(
    "tool", ["read-activity", "agent.activity-list"], ids=["renamed", "legacy-named"]
)
async def test_standalone_upgrade_with_renamed_read_preserves_active_release(
    http, post, publisher, tmp_path, monkeypatch, tool
):
    from memstack_plugin_sdk.pack import build

    state = http[0]._transport.app.state
    assert state.package_kernel_requires_application_runtime
    monkeypatch.delattr(state, "package_application_runtime_origin", raising=False)
    monkeypatch.setattr(guest_binding, "_binding", None)
    plugin, operation = "memstack-agent", "app.agent.activity.read"
    assert operation not in state.package_operations_v1
    signer = publisher[1].signer
    current = _release(tmp_path, signer, "1.0.0", SCOPE_READ, plugin_id=plugin)
    await _install(post, current, SCOPE_READ)
    assert (await post(f"{plugin}/enable")).status_code == 200
    assert (await post(f"{plugin}/commands", command_id="read")).json()["build"] == "1.0.0"

    _release(tmp_path, signer, "2.0.0", operation, plugin_id=plugin)
    manifest = tmp_path / "contributions.json"
    doc = json.loads(manifest.read_text())
    doc["tools"].append({**doc["tools"][0], "name": tool})
    read = doc["commands"][0]
    doc["commands"].append(
        {
            **read,
            "id": "inspect-locally",
            "kind": "tool",
            "permissions": ["tools.execute"],
            "host_capabilities": [],
        }
    )
    read["tool"] = tool
    manifest.write_text(json.dumps(doc))
    await _install(post, build(tmp_path / "package.json", signer), operation)
    enabled = await post(f"{plugin}/enable")
    served = await post(f"{plugin}/commands", command_id="read")
    assert (enabled.status_code, served.status_code, served.json().get("build")) == (
        409,
        200,
        "1.0.0",
    )


@pytest.mark.parametrize("http", ["package-kernel"], indirect=True)
async def test_only_registered_project_journal_can_run_without_an_application(
    http, post, publisher, tmp_path, monkeypatch
):
    from src.host.operations.application_runtime import GuestExecutionTarget
    from src.host.operations.device_conversations import DEVICE_HISTORY_OPERATIONS
    from src.host.packages.tenant_installation import tenant_package
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import TenantBindingV2

    state = http[0]._transport.app.state
    monkeypatch.delattr(state, "package_application_runtime_origin", raising=False)
    monkeypatch.setattr(guest_binding, "_binding", None)
    monkeypatch.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: False)
    plugin, operation = "memstack-agent", "app.agent.list"
    public, publish = publisher
    raw = _release(tmp_path, publish.signer, "1.0.0", operation, plugin_id=plugin)
    await _install(post, raw, operation)
    monkeypatch.setattr(state, "package_operations_v1", {operation: object()}, raising=False)
    assert (await post(f"{plugin}/enable")).status_code == 409
    monkeypatch.setattr(state, "package_operations_v1", DEVICE_HISTORY_OPERATIONS)
    assert (await post(f"{plugin}/enable")).is_success
    read = await post(f"{plugin}/commands", command_id="read")
    assert read.status_code == 200 and read.json() == {"items": []}

    tenant = TenantBindingV2(tenant_id="t")
    with pytest.raises(OptionalBusinessError, match=operation):
        GuestExecutionTarget.from_state(state).bind_for_activation(
            tenant_package(raw, (public,), tenant), tenant
        )
