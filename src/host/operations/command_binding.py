"""Bind a signed command to its package executable or an existing host adapter."""

from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Literal

from src.host.operations.capability_providers import PROVIDERS, CapabilityProvider
from src.host.operations.guest_catalog import TENANT_AGENT_COMMANDS, catalog_operation
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    TenantBindingV2,
)

if TYPE_CHECKING:
    from memstack_plugin_sdk.contract import CommandContribution


@dataclass(frozen=True, slots=True)
class CommandBinding:
    executor: Literal["tool", "package_guest", "business", "agent", "legacy_application"]
    operation: str | None = None
    providers: tuple[tuple[str, CapabilityProvider], ...] = ()

    @property
    def uses_package_executable(self) -> bool:
        return self.executor in {"tool", "package_guest"}

    def tool_input(self, payload: dict[str, Any], scope: TenantBindingV2) -> dict[str, Any]:
        if self.executor != "package_guest":
            return payload
        # Only the host supplies this envelope. User-controlled data stays under input.
        return {
            "schema": "memstack.guest-input/1",
            "input": payload,
            "capabilities": {name: provide(scope) for name, provide in self.providers},
        }


def _admits_official_adapter(command: CommandContribution, operation: str) -> bool:
    if operation not in TENANT_AGENT_COMMANDS:
        return bool(command.host_capabilities == frozenset({operation}))
    name, permission = TENANT_AGENT_COMMANDS[operation]
    return bool(
        command.scope == "tenant"
        and command.command_id == name
        and command.tool == "agent." + name
        and command.host_capabilities in (frozenset({permission}), frozenset({operation}))
    )


def bind_command(plugin: str, schema: str, command: CommandContribution) -> CommandBinding:
    from memstack_plugin_sdk.contract import CONTRIBUTION_SCHEMA, CONTRIBUTION_SCHEMA_V2

    if schema == CONTRIBUTION_SCHEMA:
        operation = catalog_operation(plugin, command.tool, command.host_operation)
        if operation:
            return CommandBinding("agent" if plugin == "memstack-agent" else "business", operation)
        if command.host_operation:
            return CommandBinding("legacy_application", command.host_operation)
        return CommandBinding("tool")
    if schema != CONTRIBUTION_SCHEMA_V2 or command.host_operation:
        raise OptionalBusinessError("invalid_package", "command schema is not admitted")
    if command.kind == "tool" and not command.host_capabilities:
        return CommandBinding("tool")
    if command.kind != "guest":
        raise OptionalBusinessError("invalid_package", "command kind is not admitted")
    capabilities = command.host_capabilities
    if capabilities and capabilities <= PROVIDERS.keys():
        return CommandBinding(
            "package_guest",
            providers=tuple((name, PROVIDERS[name]) for name in sorted(capabilities)),
        )
    # The six existing signed packages retain their exact pre-existing guest adapters.
    operation = catalog_operation(plugin, command.tool, None)
    if operation is not None and _admits_official_adapter(command, operation):
        return CommandBinding("agent" if plugin == "memstack-agent" else "business", operation)
    raise OptionalBusinessError(
        "provider_unavailable",
        f"no trusted provider for command {command.command_id}: "
        + ", ".join(sorted(capabilities - PROVIDERS.keys())),
    )
