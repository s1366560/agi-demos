"""Load the Agent guest channel declaration and check it against host powers.

The declaration is package data, shaped so it can move into the signed manifest.
It cannot approve a route or write the host does not already recognize, and
``issue_grant`` still requires the operation to be an installation-approved permission.
"""

from __future__ import annotations

from collections.abc import Mapping
from typing import Any

from src.host.operations.business_guest.grant import CommandChannel, HttpRule
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

_PLUGIN = "memstack-agent"
_METHODS = frozenset({"GET", "POST", "PUT", "PATCH", "DELETE"})
_HEADERS = frozenset({"x-tenant-id", "idempotency-key", "x-memory-expected-revision"})
_DATA = {
    "app.agent.execution_status.read": ["agent.execution-status"],
    "app.agent.event_replay.read": ["agent.event-replay"],
}
_WRITES = frozenset(
    {
        "stream",
        "device.create",
        "actor",
        "welcome",
        "attachment",
        "dashboard.configure",
        "tenant_sessions.create",
        "voice",
    }
)
_NAMESPACES = (
    "/api/v1/agent/",
    "/api/v1/projects/{project_id}/",
    "/api/v1/tenants/{tenant_id}/projects/{project_id}/pool/",
    "/api/v1/skills/",
    "/api/v1/artifacts",
    "/api/v1/subagents/",
)


def _namespace(template: str) -> bool:
    for prefix in _NAMESPACES:
        if template == prefix.rstrip("/"):
            return True
        base = prefix if prefix.endswith("/") else prefix + "/"
        if template.startswith(base):
            return True
    return False


def _rule(raw: object) -> HttpRule:
    if not isinstance(raw, Mapping):
        raise OptionalBusinessError("invalid_package", "agent channel route is not an object")
    method = raw.get("method")
    path = raw.get("path")
    headers = raw.get("headers", [])
    if not isinstance(method, str) or method.upper() not in _METHODS:
        raise OptionalBusinessError("invalid_package", "agent channel method is not allowed")
    if not isinstance(path, str) or not _namespace(path):
        raise OptionalBusinessError("invalid_package", "agent channel route is not allowed")
    if not isinstance(headers, list) or any(not isinstance(item, str) for item in headers):
        raise OptionalBusinessError("invalid_package", "agent channel headers are not allowed")
    named = frozenset(item.lower() for item in headers)
    if not named <= _HEADERS:
        raise OptionalBusinessError("invalid_package", "agent channel headers are not allowed")
    return HttpRule(method.upper(), path, named)


def _writes(raw: object) -> frozenset[str]:
    if raw is None:
        return frozenset()
    if not isinstance(raw, list) or any(not isinstance(item, str) for item in raw):
        raise OptionalBusinessError("invalid_package", "agent channel write is not allowed")
    names = frozenset(raw)
    if not names <= _WRITES:
        raise OptionalBusinessError("invalid_package", "agent channel write is not allowed")
    return names


def channels_from_document(document: Mapping[str, Any]) -> dict[str, CommandChannel]:
    """Turn a manifest-shaped declaration into channels the host is willing to grant."""
    if (
        document.get("schema") != "memstack.guest.channels/1"
        or document.get("plugin_id") != _PLUGIN
    ):
        raise OptionalBusinessError("invalid_package", "agent channel declaration is invalid")
    operations = document.get("operations")
    if not isinstance(operations, Mapping) or not operations:
        raise OptionalBusinessError("invalid_package", "agent channel declaration is invalid")
    channels: dict[str, CommandChannel] = {}
    for operation, raw in operations.items():
        if not isinstance(operation, str) or not operation.startswith("app.agent."):
            raise OptionalBusinessError("invalid_package", "agent channel operation is invalid")
        if not isinstance(raw, Mapping):
            raise OptionalBusinessError("invalid_package", "agent channel operation is invalid")
        http = raw.get("http", [])
        if not isinstance(http, list):
            raise OptionalBusinessError("invalid_package", "agent channel route is not allowed")
        data = raw.get("data", [])
        if data != [] and data != _DATA.get(operation, []):
            raise OptionalBusinessError("invalid_package", "agent channel read is not allowed")
        channels[operation] = CommandChannel(
            _PLUGIN,
            frozenset(data),
            tuple(_rule(item) for item in http),
            _writes(raw.get("writes")),
        )
    return channels


def agent_channels() -> dict[str, CommandChannel]:
    from src.host.operations.guest_binding import require_guest_binding

    document = require_guest_binding().agent_channel_document()
    if not isinstance(document, dict):
        raise OptionalBusinessError("invalid_package", "agent channel declaration is invalid")
    return channels_from_document(document)


def channel_for(operation: str) -> CommandChannel | None:
    return agent_channels().get(operation)
