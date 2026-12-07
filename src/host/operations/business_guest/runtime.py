"""Run one business command in a child process that cannot see the caller token."""

from __future__ import annotations

import os
from collections.abc import Awaitable, Callable
from functools import partial
from pathlib import Path
from typing import Any, Protocol

from fastapi import HTTPException

from src.host.operations import guest_transport
from src.host.operations.application_commands import PackageOperationContext
from src.host.operations.business_guest.bridge import HostBridge
from src.host.operations.business_guest.grant import (
    GrantWitness,
    GuestInvocationGrant,
    snapshot_witness,
)
from src.host.operations.guest_binding import require_guest_binding
from src.host.operations.guest_catalog import BUSINESS_TOOLS
from src.host.operations.tenant_commands import TenantPackageContext
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

type Progress = Callable[[dict[str, Any]], Awaitable[None]]

_ROOT = Path(__file__).resolve().parents[4]
RPC_LINE_LIMIT = 32 * 1024 * 1024
_MODULES = {
    "memstack-workspace": "plugins.business.workspace.guest.stdio",
    "memstack-knowledge": "plugins.business.knowledge.guest.stdio",
    "memstack-automation": "plugins.business.automation.guest.stdio",
    "memstack-environments": "plugins.business.environments.guest.stdio",
    "memstack-billing": "plugins.business.billing.guest.stdio",
}


class _Command(Protocol):
    @property
    def tool(self) -> str: ...

    @property
    def host_operation(self) -> str | None: ...


def guest_operation(plugin_id: str, command: _Command) -> str | None:
    """Return the operation when this command must leave the host process."""
    table = BUSINESS_TOOLS.get(plugin_id)
    if table is None:
        return None
    if command.tool in table:
        return table[command.tool]
    operation = command.host_operation
    if operation is not None and operation in set(table.values()):
        return operation
    return None


def is_business_guest_tool(name: str) -> bool:
    return any(name in table for table in BUSINESS_TOOLS.values())


def runs_outside_process(name: str) -> bool:
    return any(name in table.values() for table in BUSINESS_TOOLS.values())


def subprocess_env() -> dict[str, str]:
    """Environment for the guest. Secrets and the database URL are not copied."""
    return {
        "PATH": os.environ.get("PATH", ""),
        "PYTHONPATH": os.pathsep.join(
            [str(_ROOT), *os.environ.get("PYTHONPATH", "").split(os.pathsep)]
        ),
        "PYTHONNOUSERSITE": "1",
        "PYTHONDONTWRITEBYTECODE": "1",
        "LANG": os.environ.get("LANG", "C.UTF-8"),
    }


async def run_business_command(
    application: PackageOperationContext | TenantPackageContext,
    plugin_id: str,
    operation: str,
    payload: dict[str, Any],
    on_progress: Progress | None,
    *,
    grant: GuestInvocationGrant | None = None,
    witness: GrantWitness | None = None,
) -> dict[str, Any]:
    module = _MODULES.get(plugin_id)
    if module is None or operation not in require_guest_binding().capabilities:
        raise OptionalBusinessError("forbidden", "unknown business command")
    if grant is None:
        raise OptionalBusinessError("forbidden", "guest grant is required")
    if witness is None:
        witness = snapshot_witness(grant)
    bridge = HostBridge(application, grant, witness)
    start = {
        "operation": operation,
        "payload": payload,
        "user_id": bridge.user_id,
        "tenant_id": bridge.tenant_id,
        "project_id": bridge.project_id,
    }
    return await guest_transport.invoke_guest(
        module,
        start,
        partial(_serve, bridge),
        on_progress,
        root=_ROOT,
        env=subprocess_env(),
        line_limit=RPC_LINE_LIMIT,
        relay_events=True,
    )


async def _serve(
    bridge: HostBridge, message: dict[str, Any], on_progress: Progress | None
) -> tuple[Any, str | None, str | None]:
    method = message.get("method")
    params = message.get("params") or {}
    try:
        if method == "data":
            output: Any = await bridge.data(
                str(params.get("name") or ""), params.get("params") or {}, on_progress
            )
        elif method == "http":
            output = await bridge.http(
                str(params.get("method") or "GET"),
                str(params.get("path") or ""),
                body=params.get("body"),
                query=params.get("query"),
                headers=params.get("headers"),
            )
        else:
            raise OptionalBusinessError("forbidden", "unknown host capability")
    except OptionalBusinessError as exc:
        return None, exc.code, str(exc)
    except HTTPException as exc:
        code = {401: "forbidden", 403: "forbidden", 404: "page_not_found", 409: "conflict"}.get(
            exc.status_code, "runtime_unavailable"
        )
        return None, code, str(exc.detail)
    except Exception as exc:
        return None, "runtime_unavailable", str(exc)
    return output, None, None
