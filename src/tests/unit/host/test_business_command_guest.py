"""Workspace, Knowledge, Automation, Environments, and Billing leave the host process."""

import json
from pathlib import Path
from types import SimpleNamespace

import pytest

from src.host.operations.business_guest.runtime import run_business_command

pytestmark = pytest.mark.unit
ROOT = Path(__file__).resolve().parents[4]
CONTRIBUTIONS = (
    "plugins/business/workspace/contributions.json",
    "plugins/business/knowledge/workers/graph_projection/contributions.json",
    "plugins/business/automation/contributions.json",
    "plugins/business/environments/contributions.json",
    "plugins/business/billing/contributions.json",
)


def test_business_contributions_have_no_host_operation() -> None:
    from types import SimpleNamespace

    from src.host.operations.business_guest.capabilities import CAPABILITIES
    from src.host.operations.business_guest.runtime import guest_operation

    prefixes = {
        "workspace": "memstack-workspace",
        "knowledge": "memstack-knowledge",
        "automation": "memstack-automation",
        "environments": "memstack-environments",
        "billing": "memstack-billing",
    }
    for relative in CONTRIBUTIONS:
        document = json.loads((ROOT / relative).read_text())
        assert document["commands"]
        assert all("host_operation" not in command for command in document["commands"])
        tools = {tool["name"]: tool for tool in document["tools"]}
        for command in document["commands"]:
            prefix = command["tool"].split(".", 1)[0]
            if prefix not in prefixes:
                continue
            operation = guest_operation(
                prefixes[prefix], SimpleNamespace(tool=command["tool"], host_operation=None)
            )
            assert operation in CAPABILITIES
            assert "tools.execute" in tools[command["tool"]]["permissions"]


def _application():  # type: ignore[no-untyped-def]
    from types import SimpleNamespace

    return SimpleNamespace(
        request=SimpleNamespace(app=None),
        db=None,
        user=SimpleNamespace(id="u"),
        scope=SimpleNamespace(tenant_id="t", project_id="p"),
    )


def _grant(plugin: str, operation: str):  # type: ignore[no-untyped-def]
    from src.host.operations.business_guest.grant import issue_grant

    return issue_grant(
        plugin_id=plugin,
        release_digest="sha256:" + "a" * 64,
        command_id=operation,
        operation=operation,
        approved_permissions=frozenset({operation}),
    )


async def test_guest_process_reads_a_directory_without_a_bearer_or_database_url(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("DATABASE_URL", "postgres://secret")
    monkeypatch.setenv("AUTHORIZATION", "Bearer secret")
    captured: dict[str, object] = {}

    async def data(self, name, params, progress=None):  # type: ignore[no-untyped-def]
        del self, progress
        captured["name"] = name
        captured["params"] = params
        return {
            "status": 200,
            "body": [
                {
                    "tenant_id": "t",
                    "project_id": "p",
                    "id": "w",
                    "name": "Guest",
                    "office_status": "open",
                    "is_archived": False,
                    "secret": "hidden",
                }
            ],
            "headers": {},
        }

    from src.host.operations.business_guest import bridge as bridge_module

    original = bridge_module.HostBridge.data
    bridge_module.HostBridge.data = data  # type: ignore[method-assign]
    real_spawn = __import__("asyncio").create_subprocess_exec

    async def spy(*args, **kwargs):  # type: ignore[no-untyped-def]
        captured["env"] = kwargs.get("env")
        return await real_spawn(*args, **kwargs)

    monkeypatch.setattr(
        "src.host.operations.business_guest.runtime.asyncio.create_subprocess_exec", spy
    )
    try:
        result = await run_business_command(
            _application(),
            "memstack-workspace",
            "app.workspace.directory.read",
            {},
            None,
            grant=_grant("memstack-workspace", "app.workspace.directory.read"),
        )
    finally:
        bridge_module.HostBridge.data = original  # type: ignore[method-assign]
    assert result["rows"][0] == {
        "id": "w",
        "name": "Guest",
        "office_status": "open",
        "is_archived": False,
    }
    assert "secret" not in result["rows"][0]
    assert captured["name"] == "workspace.core"
    env = captured["env"]
    assert isinstance(env, dict)
    assert "DATABASE_URL" not in env
    assert "AUTHORIZATION" not in env
    assert "secret" not in json.dumps(env)


async def test_guest_process_returns_a_page_larger_than_the_default_pipe_limit() -> None:
    title = "话" * 40_000

    async def data(self, name, params, progress=None):  # type: ignore[no-untyped-def]
        del self, params, progress
        assert name == "knowledge.memories.rows"
        return {
            "rows": [
                {
                    "id": "m",
                    "title": title,
                    "content": "x" * 400,
                    "content_type": "text",
                    "project_id": "p",
                }
            ]
        }

    from src.host.operations.business_guest import bridge as bridge_module

    original = bridge_module.HostBridge.data
    bridge_module.HostBridge.data = data  # type: ignore[method-assign]
    try:
        result = await run_business_command(
            _application(),
            "memstack-knowledge",
            "app.knowledge.memories.read",
            {"search": "guest"},
            None,
            grant=_grant("memstack-knowledge", "app.knowledge.memories.read"),
        )
    finally:
        bridge_module.HostBridge.data = original  # type: ignore[method-assign]
    assert result["items"][0]["title"] == title
    assert set(result["items"][0]) == {"id", "title", "excerpt", "content_type"}
    assert result["items"][0]["excerpt"] == "x" * 320


async def test_missing_plugin_tree_forwards_without_importing_the_guest_runtime(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import builtins
    from types import SimpleNamespace

    from src.infrastructure.plugins.v2.project_package_execution import dispatch_project_command
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2

    monkeypatch.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: False)
    real_import = builtins.__import__

    def blocked(name: str, *args: object, **kwargs: object) -> object:
        if name == "src.host.operations.business_guest.runtime":
            raise AssertionError("guest runtime imported on an image without plugins")
        return real_import(name, *args, **kwargs)

    monkeypatch.setattr(builtins, "__import__", blocked)
    forwarded: list[tuple[str, str]] = []

    async def fake_forward(origin: str, ctx: object, **kwargs: object) -> dict[str, list[object]]:
        del ctx
        forwarded.append((origin, str(kwargs["command"])))
        return {"items": []}

    scope = ScopeBindingV2(tenant_id="t", project_id="p")
    command = SimpleNamespace(
        command_id="list-memories",
        permissions=frozenset({"app.knowledge.memories.read"}),
        accepts_input=True,
        payload={},
        input_schema={"type": "object"},
        output_schema={"type": "object"},
        tool="knowledge.list-memories",
        host_operation=None,
    )
    package = SimpleNamespace(
        plugin_id="memstack-knowledge",
        digest="sha256:" + "c" * 64,
        approved_permissions=frozenset({"app.knowledge.memories.read"}),
        contribution=SimpleNamespace(
            commands=(command,), schema_id="memstack.plugin.contributions/1"
        ),
    )
    application = SimpleNamespace(
        request=SimpleNamespace(
            app=SimpleNamespace(
                state=SimpleNamespace(package_application_runtime_origin="http://127.0.0.1:9")
            ),
            headers={},
        ),
        scope=scope,
    )
    import src.host.operations.remote_application_commands as remote

    monkeypatch.setattr(remote, "forward_command", fake_forward)
    assert await dispatch_project_command(
        package, scope, "list-memories", {}, application=application
    ) == {"items": []}
    assert forwarded == [("http://127.0.0.1:9", "list-memories")]


def _memory_command() -> tuple[object, object]:
    from types import SimpleNamespace

    command = SimpleNamespace(
        command_id="list-memories",
        permissions=frozenset({"app.knowledge.memories.read"}),
        accepts_input=True,
        payload={},
        input_schema={"type": "object"},
        output_schema={"type": "object"},
        tool="knowledge.list-memories",
        host_operation=None,
    )
    package = SimpleNamespace(
        plugin_id="memstack-knowledge",
        digest="sha256:" + "c" * 64,
        approved_permissions=frozenset({"app.knowledge.memories.read"}),
        contribution=SimpleNamespace(
            commands=(command,), schema_id="memstack.plugin.contributions/1"
        ),
    )
    return command, package


async def test_kernel_image_without_application_runtime_does_not_import_the_guest(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import builtins

    from src.infrastructure.adapters.primary.web.routers.optional_business_http_v2 import _http
    from src.infrastructure.plugins.v2.project_package_execution import dispatch_project_command
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
        OptionalBusinessError,
        ScopeBindingV2,
    )

    monkeypatch.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: False)
    real_import = builtins.__import__

    def blocked(name: str, *args: object, **kwargs: object) -> object:
        if name == "src.host.operations.business_guest.runtime":
            raise AssertionError("guest runtime imported on an image without plugins")
        return real_import(name, *args, **kwargs)

    monkeypatch.setattr(builtins, "__import__", blocked)
    _command, package = _memory_command()
    scope = ScopeBindingV2(tenant_id="t", project_id="p")
    application = SimpleNamespace(
        request=SimpleNamespace(app=SimpleNamespace(state=SimpleNamespace()), headers={}),
        scope=scope,
    )
    with pytest.raises(
        OptionalBusinessError, match="application runtime is not configured"
    ) as denied:
        await dispatch_project_command(package, scope, "list-memories", {}, application=application)  # type: ignore[arg-type]
    assert denied.value.code == "runtime_unavailable"
    assert _http(denied.value).status_code == 503


async def test_kernel_does_not_run_an_in_process_guest_when_the_runtime_is_missing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from src.infrastructure.plugins.v2.project_package_execution import dispatch_project_command
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
        OptionalBusinessError,
        ScopeBindingV2,
    )

    async def local(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("in-process package context ran the guest")

    monkeypatch.setattr("src.host.operations.business_guest.runtime.run_business_command", local)
    _command, package = _memory_command()
    scope = ScopeBindingV2(tenant_id="t", project_id="p")
    application = SimpleNamespace(
        request=SimpleNamespace(
            app=SimpleNamespace(
                state=SimpleNamespace(package_kernel_requires_application_runtime=True)
            ),
            headers={},
        ),
        scope=scope,
    )
    with pytest.raises(OptionalBusinessError, match="application runtime is not configured"):
        await dispatch_project_command(package, scope, "list-memories", {}, application=application)  # type: ignore[arg-type]


async def test_standalone_kernel_forwards_business_commands_without_a_local_guest(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from types import SimpleNamespace

    from src.infrastructure.plugins.v2.project_package_execution import dispatch_project_command
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2

    forwarded = []

    async def fake_forward(origin, ctx, **kwargs):  # type: ignore[no-untyped-def]
        del ctx
        forwarded.append((origin, kwargs["command"]))
        return {"items": []}

    async def fail_local(*_args, **_kwargs):  # type: ignore[no-untyped-def]
        raise AssertionError("local guest started")

    monkeypatch.setattr(
        "src.host.operations.business_guest.runtime.run_business_command", fail_local
    )
    scope = ScopeBindingV2(tenant_id="t", project_id="p")
    command = SimpleNamespace(
        command_id="list-directory",
        permissions=frozenset({"app.workspace.directory.read"}),
        accepts_input=True,
        payload={},
        input_schema={"type": "object"},
        output_schema={"type": "object"},
        tool="workspace.list-directory",
        host_operation=None,
    )
    package = SimpleNamespace(
        plugin_id="memstack-workspace",
        digest="sha256:" + "a" * 64,
        approved_permissions=frozenset({"app.workspace.directory.read"}),
        contribution=SimpleNamespace(
            commands=(command,), schema_id="memstack.plugin.contributions/1"
        ),
    )
    application = SimpleNamespace(
        request=SimpleNamespace(
            app=SimpleNamespace(
                state=SimpleNamespace(package_application_runtime_origin="http://127.0.0.1:9")
            ),
            headers={},
        ),
        scope=scope,
    )
    import src.host.operations.remote_application_commands as remote

    monkeypatch.setattr(remote, "forward_command", fake_forward)
    assert await dispatch_project_command(
        package, scope, "list-directory", {}, application=application
    ) == {"items": []}
    assert forwarded == [("http://127.0.0.1:9", "list-directory")]


async def test_tenant_dispatch_forwards_billing_before_starting_a_guest(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from types import SimpleNamespace

    from src.host.operations.tenant_commands import tenant_command
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import TenantBindingV2

    forwarded = []

    async def fake_forward(origin, ctx, **kwargs):  # type: ignore[no-untyped-def]
        del ctx
        forwarded.append((origin, kwargs["command"]))
        return {"plan": "free"}

    async def fail_local(*_args, **_kwargs):  # type: ignore[no-untyped-def]
        raise AssertionError("local guest started")

    monkeypatch.setattr(
        "src.host.operations.business_guest.runtime.run_business_command", fail_local
    )
    command = SimpleNamespace(
        command_id="tenant-account",
        permissions=frozenset({"app.billing.account.read"}),
        accepts_input=False,
        payload={},
        input_schema={"type": "object"},
        output_schema={"type": "object"},
        tool="billing.tenant-account",
        host_operation=None,
        scope="tenant",
    )
    package = SimpleNamespace(
        plugin_id="memstack-billing",
        digest="sha256:" + "b" * 64,
        approved_permissions=frozenset({"app.billing.account.read"}),
        contribution=SimpleNamespace(
            commands=(command,), schema_id="memstack.plugin.contributions/1"
        ),
    )
    ctx = SimpleNamespace(
        request=SimpleNamespace(
            app=SimpleNamespace(
                state=SimpleNamespace(package_application_runtime_origin="http://127.0.0.1:9")
            ),
            headers={},
        ),
        user=SimpleNamespace(id="u"),
        scope=TenantBindingV2(tenant_id="t"),
    )
    monkeypatch.setattr("src.host.operations.tenant_commands.forward_command", fake_forward)
    monkeypatch.setattr(
        "src.host.operations.tenant_commands.project_operation",
        lambda *args, **kwargs: _Audit(),
    )
    monkeypatch.setattr(
        "src.host.operations.tenant_commands.identify_signed_operation",
        lambda *args, **kwargs: None,
    )
    monkeypatch.setattr(
        "src.host.operations.tenant_commands.validate_command_document",
        lambda *args, **kwargs: None,
    )
    assert await tenant_command(ctx, package, "tenant-account", None) == {"plan": "free"}  # type: ignore[arg-type]
    assert forwarded == [("http://127.0.0.1:9", "tenant-account")]


async def test_guest_forwards_capability_progress_to_the_caller() -> None:
    from src.host.operations.business_guest import bridge as bridge_module

    events: list[dict[str, object]] = []

    async def publish(frame: dict[str, object]) -> None:
        events.append(frame)

    async def data(self, name, params, progress=None):  # type: ignore[no-untyped-def]
        del self, params
        assert name == "workspace.file.chunks"
        assert progress is not None
        await progress({"raw": "YQ=="})
        return {"size": 1, "mime": "text/plain"}

    original = bridge_module.HostBridge.data
    bridge_module.HostBridge.data = data  # type: ignore[method-assign]
    try:
        result = await run_business_command(
            _application(),
            "memstack-workspace",
            "app.workspace.blackboard.read",
            {
                "workspace_id": "w",
                "resource": "blackboard/files/:id/download",
                "ids": ["file"],
            },
            publish,
            grant=_grant("memstack-workspace", "app.workspace.blackboard.read"),
        )
    finally:
        bridge_module.HostBridge.data = original  # type: ignore[method-assign]
    assert result == {"size": 1, "mime": "text/plain"}
    assert events == [{"content": "YQ=="}]


def test_guest_validation_does_not_open_the_relational_store() -> None:
    import subprocess
    import sys

    script = """
import asyncio
import sys
from types import SimpleNamespace

from plugins.business.automation.guest.commands import schedules
from plugins.business.billing.guest.commands import read_account
from plugins.business.environments.guest.commands import write_cluster
from plugins.business.workspace.guest.commands import create_workspace, read_workspace

ctx = SimpleNamespace(
    scope=SimpleNamespace(tenant_id="t", project_id="p"),
    user=SimpleNamespace(id="u"),
)

async def main() -> None:
    for call in (
        schedules(ctx, {}, None),
        read_workspace(ctx, {"workspace_id": "w"}, None),
        create_workspace(ctx, {}, None),
        read_account(ctx, {}, None),
        write_cluster(ctx, {"action": "edit"}, None),
    ):
        try:
            await call
        except Exception:
            pass

asyncio.run(main())
assert "src.infrastructure.adapters.secondary.persistence.database" not in sys.modules
"""
    completed = subprocess.run(
        [sys.executable, "-c", script], check=False, capture_output=True, text=True
    )
    assert completed.returncode == 0, completed.stderr


class _Audit:
    executor = ""

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        return False

    def release(self, _pkg):
        return None
