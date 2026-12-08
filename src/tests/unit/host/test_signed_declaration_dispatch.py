"""Signed command declarations drive dispatch; the host keeps per-call authorization.

The operation of a guest command comes from its signed contribution. The host
admits it only when it provides that operation for the package, the installation
approved it, and the live release still carries the approval.
"""

from __future__ import annotations

import json
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from typing import TYPE_CHECKING

import pytest

from src.host.operations.business_guest.grant import (
    issue_grant,
)
from src.host.operations.command_binding import bind_command
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
)

if TYPE_CHECKING:
    from memstack_plugin_sdk.contract import CommandContribution

pytestmark = pytest.mark.unit
V2 = "memstack.plugin.contributions/2"
ROOT = Path(__file__).resolve().parents[4]
CONTRIBUTIONS = {
    "memstack-workspace": "plugins/business/workspace/contributions.json",
    "memstack-knowledge": "plugins/business/knowledge/workers/graph_projection/contributions.json",
    "memstack-automation": "plugins/business/automation/contributions.json",
    "memstack-environments": "plugins/business/environments/contributions.json",
    "memstack-billing": "plugins/business/billing/contributions.json",
    "memstack-agent": "plugins/business/agent/contributions.json",
}
_DIGEST = "sha256:" + "a" * 64


def _guest_command(
    plugin_id: str,
    command_id: str,
    operation: str,
) -> CommandContribution:
    from memstack_plugin_sdk.contract import CommandContribution

    return CommandContribution(
        command_id=command_id,
        kind="guest",
        scope="shared",
        tool=f"{plugin_id.removeprefix('memstack-')}.{command_id}",
        payload={},
        permissions=frozenset({operation}),
        host_capabilities=frozenset({operation}),
        input_schema={"type": "object"},
        output_schema={"type": "object"},
    )


@pytest.mark.parametrize("plugin_id", sorted(CONTRIBUTIONS))
def test_every_declared_guest_command_binds_to_its_declared_operation(plugin_id: str) -> None:
    from memstack_plugin_sdk.contract import parse_contribution

    from src.host.operations.guest_catalog import TENANT_AGENT_COMMANDS

    package = parse_contribution(json.loads((ROOT / CONTRIBUTIONS[plugin_id]).read_text()))
    tools = {tool.name: tool for tool in package.tools}
    commands = package.commands
    aliases = {name: operation for operation, (name, _p) in TENANT_AGENT_COMMANDS.items()}
    assert commands
    guests = 0
    for command in commands:
        assert command.host_operation is None
        assert "tools.execute" in tools[command.tool].permissions
        binding = bind_command(plugin_id, package.schema_id, command)
        if command.kind != "guest":
            assert binding.executor == "tool"
            continue
        guests += 1
        if binding.executor == "package_guest":
            assert {name for name, _ in binding.providers} == command.host_capabilities
            continue
        # The published tenant Agent commands keep their tenant channel operation.
        expected = aliases.get(command.command_id) or next(iter(command.host_capabilities))
        assert binding.operation == expected
        assert binding.executor == ("agent" if plugin_id == "memstack-agent" else "business")
        issue_grant(
            plugin_id=plugin_id,
            release_digest=_DIGEST,
            command_id=command.command_id,
            operation=str(binding.operation),
            approved_permissions=command.permissions,
            tenant_scope=command.scope == "tenant",
        )
    assert guests


def test_a_new_command_on_an_existing_operation_is_admitted() -> None:
    command = _guest_command("memstack-workspace", "directory-feed", "app.workspace.directory.read")
    binding = bind_command("memstack-workspace", V2, command)
    assert binding.executor == "business"
    assert binding.operation == "app.workspace.directory.read"
    grant = issue_grant(
        plugin_id="memstack-workspace",
        release_digest=_DIGEST,
        command_id="directory-feed",
        operation="app.workspace.directory.read",
        approved_permissions=frozenset({"app.workspace.directory.read"}),
    )
    # The host channel rules stay host-owned and minimal.
    assert grant.allowed_data == frozenset({"workspace.core"})
    assert grant.allowed_http_routes == ()
    assert grant.allowed_writes == frozenset()


def test_an_operation_the_host_does_not_provide_is_refused() -> None:
    unknown = _guest_command("memstack-workspace", "export-run", "app.workspace.export.run")
    with pytest.raises(
        OptionalBusinessError, match="no trusted provider.*app.workspace.export.run"
    ):
        bind_command("memstack-workspace", V2, unknown)


def test_a_business_operation_cannot_cross_to_another_package() -> None:
    stolen = _guest_command("independent.notes", "plan-write", "app.billing.plan.write")
    with pytest.raises(OptionalBusinessError, match="no trusted provider.*app.billing.plan.write"):
        bind_command("independent.notes", V2, stolen)
    agent_power = _guest_command("memstack-workspace", "chat-list", "app.agent.list")
    with pytest.raises(OptionalBusinessError, match="no trusted provider.*app.agent.list"):
        bind_command("memstack-workspace", V2, agent_power)


@pytest.mark.parametrize(
    "field,value",
    [
        ("scope", "project"),
        ("command_id", "custom"),
        ("tool", "agent.custom"),
        ("host_capabilities", frozenset({"app.agent.create"})),
    ],
)
def test_published_tenant_alias_requires_its_signed_identity(field, value):
    command = next(
        command
        for command in _package_contribution("memstack-agent").commands
        if command.command_id == "tenant-session-list"
    )
    with pytest.raises(OptionalBusinessError, match="no trusted provider"):
        bind_command("memstack-agent", V2, replace(command, **{field: value}))


def _package_contribution(plugin_id: str):
    from memstack_plugin_sdk.contract import parse_contribution

    return parse_contribution(json.loads((ROOT / CONTRIBUTIONS[plugin_id]).read_text()))


def test_configured_runtime_missing_the_workspace_implementation(monkeypatch):
    from src.host.operations import guest_binding

    registered = guest_binding.require_guest_binding()
    available = dict(registered.capabilities)
    del available["app.workspace.directory.read"]
    monkeypatch.setattr(guest_binding, "_binding", replace(registered, capabilities=available))
    command = _guest_command("memstack-workspace", "directory", "app.workspace.directory.read")
    with pytest.raises(OptionalBusinessError, match="no trusted provider"):
        bind_command("memstack-workspace", V2, command)


@pytest.mark.parametrize("operation", ["app.agent.list", "app.workspace.directory.read"])
async def test_kernel_forwards_a_declared_guest_without_importing_packages(operation, monkeypatch):
    import builtins

    from src.host.operations import guest_binding, remote_application_commands
    from src.infrastructure.plugins.v2.project_package_execution import dispatch_project_command
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2

    monkeypatch.setattr(guest_binding, "_binding", None)
    monkeypatch.setattr("src.host.operations.guest_lookup._plugins_shipped", lambda: False)
    real_import = builtins.__import__

    def check_import(name, *args, **kwargs):
        if name.startswith("plugins.business") or name.endswith("_guest.runtime"):
            pytest.fail(f"kernel imported {name}")
        return real_import(name, *args, **kwargs)

    monkeypatch.setattr(builtins, "__import__", check_import)
    plugin = "memstack-agent" if operation == "app.agent.list" else "memstack-workspace"
    command = _guest_command(plugin, "feed", operation)
    scope = ScopeBindingV2(tenant_id="t", project_id="p")
    package = SimpleNamespace(
        plugin_id=plugin,
        digest=_DIGEST,
        approved_permissions=command.permissions,
        contribution=SimpleNamespace(schema_id=V2, commands=(command,)),
    )
    state = SimpleNamespace()
    ctx = SimpleNamespace(scope=scope, request=SimpleNamespace(app=SimpleNamespace(state=state)))
    with pytest.raises(OptionalBusinessError, match="application runtime is not configured"):
        await dispatch_project_command(package, scope, "feed", application=ctx)

    state.package_application_runtime_origin = "http://application.example"

    async def forward(origin, application, **kwargs):
        assert origin == state.package_application_runtime_origin
        assert application is ctx
        assert (kwargs["plugin"], kwargs["command"], kwargs["digest"]) == (plugin, "feed", _DIGEST)
        return {"items": []}

    monkeypatch.setattr(remote_application_commands, "forward_command", forward)
    assert await dispatch_project_command(package, scope, "feed", application=ctx) == {"items": []}
