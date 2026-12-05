"""Immutable authorization for one business-guest invocation.

The command is checked when it is admitted. Every later data or HTTP call on the
host bridge checks this grant again, including the live release and permissions.
"""

from __future__ import annotations

import sys
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Protocol, cast

from src.host.operations.guest_catalog import TENANT_AGENT_COMMANDS
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

_TENANT = frozenset({"x-tenant-id"})
_MEMORY_REVISION = frozenset({"idempotency-key", "x-memory-expected-revision"})
_GUEST_MODULES = {
    "plugins.business.workspace.guest.commands": "memstack-workspace",
    "plugins.business.knowledge.guest.commands": "memstack-knowledge",
    "plugins.business.automation.guest.commands": "memstack-automation",
    "plugins.business.environments.guest.commands": "memstack-environments",
    "plugins.business.billing.guest.commands": "memstack-billing",
}


@dataclass(frozen=True, slots=True)
class HttpRule:
    method: str
    template: str
    headers: frozenset[str] = frozenset()


def _route(method: str, template: str, headers: frozenset[str] = frozenset()) -> HttpRule:
    return HttpRule(method.upper(), template, headers)


@dataclass(frozen=True, slots=True)
class CommandChannel:
    plugin_id: str
    data: frozenset[str]
    http: tuple[HttpRule, ...] = ()
    writes: frozenset[str] = frozenset()


def _channel(
    plugin_id: str, data: frozenset[str] = frozenset(), http: tuple[HttpRule, ...] = ()
) -> CommandChannel:
    return CommandChannel(plugin_id, data, http)


_WORKSPACE = "memstack-workspace"
_KNOWLEDGE = "memstack-knowledge"
_AUTOMATION = "memstack-automation"
_ENVIRONMENTS = "memstack-environments"
_BILLING = "memstack-billing"
_CORE = frozenset({"workspace.core"})

CHANNELS: dict[str, CommandChannel] = {
    "app.workspace.directory.read": _channel(_WORKSPACE, _CORE),
    "app.workspace.detail.read": _channel(_WORKSPACE, _CORE),
    "app.workspace.create": _channel(_WORKSPACE, _CORE),
    "app.workspace.settings.update": _channel(_WORKSPACE, _CORE),
    "app.workspace.members.read": _channel(_WORKSPACE, _CORE),
    "app.workspace.members.write": _channel(_WORKSPACE, _CORE),
    "app.workspace.posts.read": _channel(_WORKSPACE, _CORE),
    "app.workspace.posts.write": _channel(_WORKSPACE, _CORE),
    "app.workspace.tasks.read": _channel(_WORKSPACE, _CORE),
    "app.workspace.tasks.write": _channel(_WORKSPACE, _CORE),
    "app.workspace.chat.read": _channel(_WORKSPACE, _CORE),
    "app.workspace.chat.send": _channel(_WORKSPACE, _CORE),
    "app.workspace.blackboard.read": _channel(
        _WORKSPACE,
        frozenset({"workspace.core", "workspace.file.chunks"}),
        (
            _route("GET", "/api/v1/genes/", _TENANT),
            _route("GET", "/api/v1/agent/conversations", _TENANT),
        ),
    ),
    "app.workspace.blackboard.write": _channel(
        _WORKSPACE, frozenset({"workspace.core", "workspace.file.upload"})
    ),
    "app.workspace.overview.read": _channel(
        _WORKSPACE,
        http=(
            _route("GET", "/api/v1/projects/{project}"),
            _route("GET", "/api/v1/projects/{project}/stats"),
            _route("GET", "/api/v1/platform-plugins/v2/optional-business/"),
            _route(
                "POST",
                "/api/v1/platform-plugins/v2/optional-business/memstack-knowledge/commands",
            ),
        ),
    ),
    "app.knowledge.memories.read": _channel(
        _KNOWLEDGE,
        frozenset(
            {
                "knowledge.draft.read",
                "knowledge.memory.record",
                "knowledge.memories.rows",
                "knowledge.memory.commands",
            }
        ),
        (
            _route("GET", "/api/v1/memories/", _TENANT),
            _route("GET", "/api/v1/memories/{id}", _TENANT),
        ),
    ),
    "app.knowledge.memories.write": _channel(
        _KNOWLEDGE,
        frozenset({"knowledge.draft.write", "knowledge.memory.exists"}),
        (
            _route("POST", "/api/v1/memories/", _MEMORY_REVISION),
            _route("PATCH", "/api/v1/memories/{id}", _MEMORY_REVISION),
        ),
    ),
    "app.knowledge.entities.list": _channel(
        _KNOWLEDGE, http=(_route("GET", "/api/v1/graph/entities/"),)
    ),
    "app.knowledge.communities.list": _channel(
        _KNOWLEDGE, http=(_route("GET", "/api/v1/graph/communities/"),)
    ),
    "app.knowledge.entities.types": _channel(
        _KNOWLEDGE, http=(_route("GET", "/api/v1/graph/entities/types"),)
    ),
    "app.knowledge.entities.relationships": _channel(
        _KNOWLEDGE, http=(_route("GET", "/api/v1/graph/entities/{id}/relationships"),)
    ),
    "app.knowledge.memories.delete": _channel(
        _KNOWLEDGE, http=(_route("DELETE", "/api/v1/memories/{id}", _MEMORY_REVISION),)
    ),
    "app.knowledge.memories.reindex": _channel(
        _KNOWLEDGE,
        frozenset({"knowledge.memory.exists"}),
        (_route("POST", "/api/v1/memories/{id}/reprocess"),),
    ),
    "app.knowledge.memories.index_status": _channel(
        _KNOWLEDGE,
        frozenset({"knowledge.task.visible"}),
        (_route("GET", "/api/v1/tasks/{id}"),),
    ),
    "app.knowledge.memories.optimize": _channel(
        _KNOWLEDGE, http=(_route("POST", "/api/v1/ai/optimize", _TENANT),)
    ),
    "app.knowledge.graph.read": _channel(
        _KNOWLEDGE, http=(_route("GET", "/api/v1/graph/memory/graph"),)
    ),
    "app.knowledge.graph.subgraph": _channel(
        _KNOWLEDGE, http=(_route("POST", "/api/v1/graph/memory/graph/subgraph"),)
    ),
    "app.knowledge.search": _channel(
        _KNOWLEDGE, http=(_route("POST", "/api/v1/search-enhanced/{mode}"),)
    ),
    "app.automation.playbooks.read": _channel(_AUTOMATION, frozenset({"automation.playbooks"})),
    "app.automation.verdicts.read": _channel(_AUTOMATION, frozenset({"automation.verdicts"})),
    "app.automation.schedules.read": _channel(
        _AUTOMATION, frozenset({"automation.schedules.query"})
    ),
    "app.automation.schedules.write": _channel(
        _AUTOMATION, frozenset({"automation.schedules.save"})
    ),
    "app.automation.schedules.run": _channel(_AUTOMATION, frozenset({"automation.schedules.run"})),
    "app.automation.schedules.delete": _channel(
        _AUTOMATION, frozenset({"automation.schedules.delete"})
    ),
    "app.automation.patterns.read": _channel(_AUTOMATION, frozenset({"automation.patterns.list"})),
    "app.automation.patterns.delete": _channel(
        _AUTOMATION, frozenset({"automation.patterns.delete"})
    ),
    "app.automation.conversations.read": _channel(
        _AUTOMATION, frozenset({"automation.conversations.list"})
    ),
    "app.automation.events.read": _channel(_AUTOMATION, frozenset({"automation.events.read"})),
    "app.automation.events.types": _channel(_AUTOMATION, frozenset({"automation.events.types"})),
    "app.automation.webhooks.read": _channel(_AUTOMATION, frozenset({"automation.webhooks.read"})),
    "app.automation.webhooks.create": _channel(
        _AUTOMATION, frozenset({"automation.webhooks.create"})
    ),
    "app.automation.webhooks.update": _channel(
        _AUTOMATION, frozenset({"automation.webhooks.update"})
    ),
    "app.automation.webhooks.delete": _channel(
        _AUTOMATION, frozenset({"automation.webhooks.delete"})
    ),
    "app.environments.sandbox.read": _channel(
        _ENVIRONMENTS, frozenset({"environments.sandbox.exchange"})
    ),
    "app.environments.sandbox.prepare": _channel(
        _ENVIRONMENTS, frozenset({"environments.sandbox.exchange"})
    ),
    "app.environments.sandbox.restart": _channel(
        _ENVIRONMENTS, frozenset({"environments.sandbox.exchange"})
    ),
    "app.environments.sandbox.terminate": _channel(
        _ENVIRONMENTS, frozenset({"environments.sandbox.exchange"})
    ),
    "app.environments.terminal.authorize": _channel(
        _ENVIRONMENTS, frozenset({"environments.sandbox.exchange", "environments.terminal.open"})
    ),
    "app.environments.terminal.interact": _channel(
        _ENVIRONMENTS, frozenset({"environments.channel"})
    ),
    "app.environments.desktop.interact": _channel(
        _ENVIRONMENTS, frozenset({"environments.channel"})
    ),
    "app.environments.clusters.write": _channel(
        _ENVIRONMENTS, frozenset({"environments.clusters.write"})
    ),
    "app.environments.clusters.delete": _channel(
        _ENVIRONMENTS, frozenset({"environments.clusters.delete"})
    ),
    "app.environments.runners.read": _channel(
        _ENVIRONMENTS, frozenset({"environments.runners.list"})
    ),
    "app.environments.runners.create": _channel(
        _ENVIRONMENTS, frozenset({"environments.runners.create"})
    ),
    "app.environments.runners.register": _channel(
        _ENVIRONMENTS, frozenset({"environments.runners.token"})
    ),
    "app.environments.deploys.read": _channel(
        _ENVIRONMENTS, frozenset({"environments.deploys.read"})
    ),
    "app.environments.deploys.write": _channel(
        _ENVIRONMENTS, frozenset({"environments.deploys.write"})
    ),
    "app.environments.templates.read": _channel(
        _ENVIRONMENTS, frozenset({"environments.templates.read"})
    ),
    "app.environments.templates.write": _channel(
        _ENVIRONMENTS, frozenset({"environments.templates.write"})
    ),
    "app.environments.instances.create": _channel(
        _ENVIRONMENTS,
        frozenset(
            {
                "environments.instances.access",
                "environments.instances.cluster",
                "environments.instances.create",
            }
        ),
    ),
    "app.environments.inventory.read": _channel(
        _ENVIRONMENTS, frozenset({"environments.inventory.read"})
    ),
    "app.environments.pool.read": _channel(
        _ENVIRONMENTS,
        http=(
            _route("GET", "/api/v1/admin/pool/status"),
            _route("GET", "/api/v1/admin/pool/instances"),
            _route("GET", "/api/v1/admin/pool/metrics"),
        ),
    ),
    "app.environments.pool.control": _channel(
        _ENVIRONMENTS,
        http=(
            _route("DELETE", "/api/v1/admin/pool/instances/{key}"),
            _route("POST", "/api/v1/admin/pool/instances/{key}/{action}"),
        ),
    ),
    "app.environments.pool.tier": _channel(
        _ENVIRONMENTS, http=(_route("POST", "/api/v1/admin/pool/projects/{project_id}/tier"),)
    ),
    "app.billing.account.read": _channel(_BILLING, frozenset({"billing.account.parts"})),
    "app.billing.plan.write": _channel(_BILLING, frozenset({"billing.plan.apply"})),
}


class GrantWitness(Protocol):
    async def current(self) -> tuple[str, frozenset[str]]: ...


@dataclass(frozen=True, slots=True)
class SnapshotWitness:
    digest: str
    permissions: frozenset[str]

    async def current(self) -> tuple[str, frozenset[str]]:
        return self.digest, self.permissions


@dataclass(frozen=True, slots=True)
class GuestInvocationGrant:
    plugin_id: str
    release_digest: str
    command_id: str
    operation: str
    approved_permissions: frozenset[str]
    allowed_data: frozenset[str]
    allowed_http_routes: tuple[HttpRule, ...]
    allowed_writes: frozenset[str]


def _declared_channel(plugin_id: str, operation: str) -> CommandChannel | None:
    channel = CHANNELS.get(operation)
    if channel is not None:
        return channel
    # Agent routes travel with the package declaration. The host still checks them
    # against the permissions approved for this installation.
    if plugin_id != "memstack-agent":
        return None
    from src.host.operations.agent_package.channels import channel_for

    return channel_for(operation)


def issue_grant(
    *,
    plugin_id: str,
    release_digest: str,
    command_id: str,
    operation: str,
    approved_permissions: frozenset[str],
    tenant_scope: bool = False,
) -> GuestInvocationGrant:
    channel = _declared_channel(plugin_id, operation)
    approved = operation in approved_permissions
    if operation in TENANT_AGENT_COMMANDS:
        name, permission = TENANT_AGENT_COMMANDS[operation]
        approved = (
            tenant_scope and command_id == name and (approved or permission in approved_permissions)
        )
    if channel is None or channel.plugin_id != plugin_id or not approved:
        raise OptionalBusinessError("forbidden", "command is not granted to this guest")
    return GuestInvocationGrant(
        plugin_id=plugin_id,
        release_digest=release_digest,
        command_id=command_id,
        operation=operation,
        approved_permissions=frozenset(approved_permissions),
        allowed_data=channel.data,
        allowed_http_routes=channel.http,
        allowed_writes=channel.writes,
    )


def snapshot_witness(grant: GuestInvocationGrant) -> SnapshotWitness:
    return SnapshotWitness(grant.release_digest, grant.approved_permissions)


async def ensure_current(grant: GuestInvocationGrant, witness: GrantWitness) -> None:
    try:
        digest, permissions = await witness.current()
    except OptionalBusinessError as exc:
        raise OptionalBusinessError("forbidden", "guest grant is no longer valid") from exc
    if digest != grant.release_digest or not grant.approved_permissions <= frozenset(permissions):
        raise OptionalBusinessError("forbidden", "guest grant is no longer valid")


def ensure_data(grant: GuestInvocationGrant, name: str) -> None:
    if name not in grant.allowed_data:
        raise OptionalBusinessError("forbidden", "data capability is not granted")


def ensure_write(grant: GuestInvocationGrant, name: str) -> None:
    if name not in grant.allowed_writes:
        raise OptionalBusinessError("forbidden", "write capability is not granted")


_SCOPE_PARAMS = {
    "project_id": "project",
    "project": "project",
    "tenant_id": "tenant",
    "tenant": "tenant",
}


def _parts(path: str) -> tuple[str, ...] | None:
    if not path.startswith("/") or "?" in path or "\\" in path or "//" in path:
        return None
    parts = tuple(path[1:].split("/"))
    if any(part in {"", ".."} for part in parts[:-1]) or ".." in parts:
        return None
    return parts


def _matches(
    template: str,
    path: str,
    *,
    tenant_id: str | None,
    project_id: str | None,
) -> bool:
    expected = _parts(template)
    actual = _parts(path)
    if expected is None or actual is None or len(expected) != len(actual):
        return False
    bound = {"project": project_id, "tenant": tenant_id}
    for wanted, found in zip(expected, actual, strict=True):
        if wanted.startswith("{") and wanted.endswith("}") and len(wanted) > 2:
            kind = _SCOPE_PARAMS.get(wanted[1:-1])
            if kind is not None:
                admitted = bound[kind]
                if not admitted or found != admitted:
                    return False
                continue
            if found == "":
                return False
            continue
        if wanted != found:
            return False
    return True


def ensure_http(
    grant: GuestInvocationGrant,
    method: object,
    path: object,
    headers: object,
    *,
    tenant_id: str | None = None,
    project_id: str | None = None,
) -> None:
    if not isinstance(method, str) or not isinstance(path, str):
        raise OptionalBusinessError("forbidden", "http route is not granted")
    if headers is None:
        supplied: frozenset[str] = frozenset()
    elif isinstance(headers, Mapping):
        supplied = frozenset(str(key).lower() for key in headers)
    else:
        raise OptionalBusinessError("forbidden", "http route is not granted")
    verb = method.upper()
    for rule in grant.allowed_http_routes:
        if (
            rule.method == verb
            and _matches(rule.template, path, tenant_id=tenant_id, project_id=project_id)
            and supplied <= rule.headers
        ):
            return
    raise OptionalBusinessError("forbidden", "http route is not granted")


def identify_guest_handler(handler: object) -> tuple[str, str]:
    module_name = getattr(handler, "__module__", "")
    plugin_id = _GUEST_MODULES.get(str(module_name))
    module = sys.modules.get(str(module_name))
    operations = getattr(module, "OPERATIONS", None) if module is not None else None
    if plugin_id is None or not isinstance(operations, dict):
        raise OptionalBusinessError("forbidden", "unknown guest command")
    table = cast("dict[object, object]", operations)
    for operation, function in table.items():
        if function is handler and isinstance(operation, str):
            return plugin_id, operation
    raise OptionalBusinessError("forbidden", "unknown guest command")
