"""The package kernel executes signed commands on the application runtime."""

from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING

from src.host.operations.guest_binding import current_guest_binding
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

if TYPE_CHECKING:
    from src.host.operations.command_binding import CommandBinding
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
        SignedPackageBytesV2,
        TenantBindingV2,
    )


@dataclass(frozen=True, slots=True)
class GuestExecutionTarget:
    """Deployment routes available for signed application commands."""

    origin: str | None = None
    kernel: bool = False
    device_operations: frozenset[str] = frozenset()

    @classmethod
    def from_state(cls, state: object) -> GuestExecutionTarget:
        origin = getattr(state, "package_application_runtime_origin", None)
        kernel = bool(getattr(state, "package_kernel_requires_application_runtime", False))
        if isinstance(origin, str) and origin:
            return cls(origin=origin, kernel=kernel)
        registered = getattr(state, "package_operations_v1", {})
        if kernel and registered:
            from src.host.operations.device_conversations import DEVICE_HISTORY_OPERATIONS

            return cls(
                kernel=True,
                device_operations=frozenset(
                    name
                    for name, handler in DEVICE_HISTORY_OPERATIONS.items()
                    if registered.get(name) is handler
                ),
            )
        return cls(kernel=kernel)

    def application_origin(self) -> str | None:
        from src.host.operations.guest_lookup import in_process_guest_available

        if self.origin:
            return self.origin
        if self.kernel or not in_process_guest_available():
            raise OptionalBusinessError(
                "runtime_unavailable", "application runtime is not configured"
            )
        return None

    def bind_for_activation(
        self,
        package: SignedPackageBytesV2,
        scope: TenantBindingV2,
        active: SignedPackageBytesV2 | None = None,
    ) -> tuple[CommandBinding, ...]:
        from src.host.operations.command_binding import bind_command
        from src.host.operations.guest_catalog import catalog_operation

        commands = package.contribution.commands
        bindings = tuple(
            bind_command(package.plugin_id, package.contribution.schema_id, command)
            for command in commands
        )
        if self.origin or (not self.kernel and current_guest_binding() is not None):
            return bindings

        local_agent = self.device_operations if isinstance(scope, ScopeBindingV2) else frozenset()
        unavailable = [
            (command, binding.operation)
            for command, binding in zip(commands, bindings, strict=True)
            if binding.executor in {"agent", "business"}
            and not (binding.executor == "agent" and binding.operation in local_agent)
        ]
        # Published multi-command packages can still serve their local commands offline.
        # Their legacy guest tools already report an unavailable runtime on invocation.
        has_local = any(
            binding.uses_package_executable
            or (binding.executor == "agent" and binding.operation in local_agent)
            for binding in bindings
        )
        served_before = (
            _locally_served_commands(active, local_agent) if active is not None else frozenset()
        )
        for command, operation in unavailable:
            # A command id the active release already serves locally must stay served:
            # a candidate reusing a legacy tool name for it would replace a working
            # command with one whose only execution end is unavailable.
            if (
                self.kernel
                and has_local
                and command.command_id not in served_before
                and catalog_operation(package.plugin_id, command.tool, command.host_operation)
                == operation
            ):
                continue
            raise OptionalBusinessError(
                "provider_unavailable", f"No application runtime or local provider for {operation}"
            )
        return bindings


def configured_application_runtime(request: object) -> str | None:
    """Return the application runtime origin, or None when this process may run guests.

    The kernel does not treat an in-process package context as that runtime. A missing
    origin there is an explicit unavailable runtime, including when the image has no
    plugin tree to import.
    """
    state = getattr(getattr(request, "app", None), "state", None)
    return GuestExecutionTarget.from_state(state).application_origin()


def _locally_served_commands(
    active: SignedPackageBytesV2, local_agent: frozenset[str]
) -> frozenset[str]:
    """Command ids the active release keeps executable without an application runtime."""
    from src.host.operations.command_binding import bind_command

    served: list[str] = []
    for command in active.contribution.commands:
        try:
            binding = bind_command(active.plugin_id, active.contribution.schema_id, command)
        except OptionalBusinessError:
            continue
        if binding.uses_package_executable or (
            binding.executor == "agent" and binding.operation in local_agent
        ):
            served.append(command.command_id)
    return frozenset(served)
