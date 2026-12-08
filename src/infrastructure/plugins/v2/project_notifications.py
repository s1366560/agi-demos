"""One-way notifications delivered over a project's admitted command stream."""

from collections.abc import Awaitable, Callable
from typing import TYPE_CHECKING, Any

from jsonschema import Draft202012Validator
from jsonschema.exceptions import ValidationError

from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
    SignedPackageBytesV2,
)

if TYPE_CHECKING:
    from memstack_plugin_sdk.contract import ContributionDocument


def validate_subscription_commands(
    plugin: str, contribution: "ContributionDocument", *, worker: bool
) -> None:
    from src.host.operations.agent_package.project_notifications import supports_project_events
    from src.host.operations.command_binding import bind_command

    emitted = {contract.event for contract in contribution.event_emits}
    for command in contribution.commands:
        if not command.subscribes:
            continue
        accepts = Draft202012Validator(command.input_schema)
        if (
            command.scope == "tenant"
            or not command.accepts_input
            or any(
                name not in emitted
                or not accepts.is_valid({"action": "subscribe_event", "event": name})
                for name in command.subscribes
            )
        ):
            raise OptionalBusinessError(
                "invalid_package", "invalid project event subscription command"
            )
        try:
            binding = bind_command(plugin, contribution.schema_id, command)
        except OptionalBusinessError as error:
            if error.code == "provider_unavailable":
                # Staging remains possible before this deployment installs the provider.
                # Activation binds every command and fails until the provider is present.
                continue
            raise
        if binding.uses_package_executable and worker:
            continue
        if (
            binding.executor == "agent"
            and binding.operation == "app.agent.chat.socket"
            and supports_project_events(command.subscribes)
        ):
            continue
        raise OptionalBusinessError(
            "invalid_package", "command executor cannot stream the declared events"
        )


NOTIFICATION = "package.event"
type Progress = Callable[[dict[str, Any]], Awaitable[None]]


def notification_delivery(
    package: SignedPackageBytesV2,
    scope: ScopeBindingV2,
    deliver: Progress | None,
    *,
    subscription: dict[str, Any] | None = None,
) -> Progress | None:
    requested = None if subscription is None else subscription.get("event")
    if subscription is not None:
        if not isinstance(requested, str) or not any(
            row.event == requested for row in package.contribution.event_emits
        ):
            raise OptionalBusinessError("forbidden", "undeclared project notification")
        if deliver is None:
            raise OptionalBusinessError("input_schema", "event subscription requires a stream")
    if deliver is None:
        return None
    schemas = {
        row.event: Draft202012Validator(row.payload_schema)
        for row in package.contribution.event_emits
    }

    async def checked(frame: dict[str, Any]) -> None:
        if frame.get("type") != NOTIFICATION:
            if requested is None or (
                frame.get("type") == "package.event.ready" and frame.get("event") == requested
            ):
                await deliver(frame)
            return
        name = frame.get("event")
        if not isinstance(name, str) or name not in schemas or "payload" not in frame:
            raise OptionalBusinessError("forbidden", "undeclared project notification")
        if requested is not None and name != requested:
            return
        try:
            schemas[name].validate(frame["payload"])
        except ValidationError as error:
            raise OptionalBusinessError(
                "output_schema", "event payload violates its schema"
            ) from error
        await deliver(
            {
                "type": NOTIFICATION,
                "event": name,
                "payload": frame["payload"],
                "tenant_id": scope.tenant_id,
                "project_id": scope.project_id,
                "plugin_id": package.plugin_id,
                "release_digest": package.digest,
            }
        )

    return checked
