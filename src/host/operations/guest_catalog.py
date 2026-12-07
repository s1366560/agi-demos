"""Resolve signed guest requests against the host channel and package implementation."""

from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING

from src.host.operations.guest_binding import current_guest_binding
from src.infrastructure.plugins.sdk_path import ensure_plugin_sdk_path

ensure_plugin_sdk_path()

from memstack_plugin_sdk import legacy_guest_tools  # noqa: E402

if TYPE_CHECKING:
    from memstack_plugin_sdk.contract import CommandContribution

    from src.host.operations.business_guest.grant import CommandChannel
    from src.host.operations.guest_binding import GuestBinding


# Preserve the SDK's string-to-string contract when its runtime path is outside mypy's search.
LEGACY_GUEST_TOOLS: Mapping[str, Mapping[str, str]] = legacy_guest_tools.LEGACY_GUEST_TOOLS
AGENT_TOOLS = LEGACY_GUEST_TOOLS["memstack-agent"]
BUSINESS_TOOLS = {
    plugin: tools for plugin, tools in LEGACY_GUEST_TOOLS.items() if plugin != "memstack-agent"
}


# The published tenant Agent commands use their original project-era permission names.
# Keep the public permission separate from the internal tenant-only channel.
TENANT_AGENT_COMMANDS = {
    "app.agent.tenant.list": ("tenant-session-list", "app.agent.list"),
    "app.agent.tenant.create": ("tenant-session-create", "app.agent.create"),
    "app.agent.tenant.open": ("tenant-session-open", "app.agent.history"),
}


def declared_guest_operation(plugin_id: str, command: CommandContribution) -> str | None:
    """A v2 adapter executes exactly one operation requested by the signed command."""
    if len(command.host_capabilities) != 1:
        return None
    requested: str = next(iter(command.host_capabilities))
    operation = _agent_operation(command, requested) if plugin_id == "memstack-agent" else requested
    if operation is not None and provides_guest_operation(plugin_id, operation):
        return operation
    return None


def _agent_operation(command: CommandContribution, requested: str) -> str | None:
    for channel, (name, permission) in TENANT_AGENT_COMMANDS.items():
        tool = "agent." + name
        if command.command_id == name or command.tool == tool or requested == channel:
            if (
                command.scope == "tenant"
                and command.command_id == name
                and command.tool == tool
                and requested in {permission, channel}
            ):
                return channel
            return None
    return requested


def _bound_channel_available(
    binding: GuestBinding, operation: str, channel: CommandChannel
) -> bool:
    from src.host.operations.business_guest.data_plane import data_registered

    if binding.capabilities.get(operation) != channel.plugin_id:
        return False
    # Agent data is validated by its own channel loader and served by its bridge.
    return channel.plugin_id == "memstack-agent" or all(
        data_registered(channel.plugin_id, name) for name in channel.data
    )


def provides_guest_operation(plugin_id: str, operation: str) -> bool:
    from src.host.operations.business_guest.grant import CHANNELS

    binding = current_guest_binding()
    if plugin_id == "memstack-agent":
        if binding is None:
            # Route a signed request to its Agent runtime. Only the receiver can
            # resolve the implementation and grant its reviewed channel.
            return operation.startswith("app.agent.")
        from src.host.operations.agent_package.channels import channel_for

        channel = channel_for(operation)
    else:
        channel = CHANNELS.get(operation)
    return (
        channel is not None
        and channel.plugin_id == plugin_id
        and (binding is None or _bound_channel_available(binding, operation, channel))
    )


def host_capabilities() -> frozenset[str]:
    from src.host.operations.business_guest.grant import CHANNELS
    from src.host.operations.capability_providers import PROVIDERS

    binding = current_guest_binding()
    if binding is None:
        return frozenset((*PROVIDERS, *CHANNELS, *AGENT_TOOLS.values()))
    from src.host.operations.agent_package.channels import agent_channels

    channels = CHANNELS | agent_channels()
    return frozenset(PROVIDERS) | {
        name
        for name, channel in channels.items()
        if _bound_channel_available(binding, name, channel)
    }


def catalog_operation(plugin_id: str, tool: str, host_operation: str | None) -> str | None:
    """Resolve the tool-only and explicit host operation forms of a legacy v1 command."""
    table = LEGACY_GUEST_TOOLS.get(plugin_id)
    if table is None:
        return None
    if tool in table:
        return table[tool]
    if host_operation is not None and host_operation in table.values():
        return host_operation
    return None
