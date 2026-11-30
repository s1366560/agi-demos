"""Run a guest shaper in-process against the admitted host port.

Unit tests and direct operation calls use the same projection as the child process.
"""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from typing import TYPE_CHECKING, Any

from plugins.business.guest_runtime.binding import CommandError, Progress, bind, bound, reset
from plugins.business.guest_runtime.host_data import invoke_data
from src.host.operations.admitted_loopback import AdmittedCall, admitted_client
from src.host.operations.business_guest.grant import (
    GrantWitness,
    GuestInvocationGrant,
    ensure_current,
    ensure_data,
    ensure_http,
    identify_guest_handler,
    issue_grant,
    snapshot_witness,
)

if TYPE_CHECKING:
    import httpx

Handler = Callable[..., Awaitable[dict[str, Any]]]


def _decode(response: httpx.Response) -> object:
    if not response.content:
        return None
    try:
        return response.json()
    except ValueError:
        return {"detail": response.text}


class LoopbackPort:
    def __init__(
        self, ctx: AdmittedCall, grant: GuestInvocationGrant, witness: GrantWitness
    ) -> None:
        self.ctx = ctx
        self.grant = grant
        self.witness = witness
        user = getattr(ctx, "user", None)
        self.user_id = "" if user is None else str(getattr(user, "id", ""))
        self.tenant_id = str(ctx.scope.tenant_id)
        self.project_id = getattr(ctx.scope, "project_id", None)

    async def call(self, name: str, payload: dict[str, Any]) -> dict[str, Any]:
        del name, payload
        raise CommandError("forbidden", "operation bodies stay in the guest")

    async def http(
        self,
        method: str,
        path: str,
        *,
        body: dict[str, Any] | None = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        await ensure_current(self.grant, self.witness)
        ensure_http(
            self.grant,
            method,
            path,
            headers,
            tenant_id=self.tenant_id if isinstance(self.tenant_id, str) else None,
            project_id=self.project_id if isinstance(self.project_id, str) else None,
        )
        async with admitted_client(self.ctx) as client:
            response = await client.request(method, path, json=body, params=query, headers=headers)
        return {
            "status": response.status_code,
            "body": _decode(response),
            "headers": {key: value for key, value in response.headers.items()},
        }

    async def data(
        self,
        name: str,
        params: dict[str, Any],
        progress: Progress | None = None,
    ) -> dict[str, Any]:
        await ensure_current(self.grant, self.witness)
        ensure_data(self.grant, name)
        return await invoke_data(self.ctx, self.grant.plugin_id, name, params, progress)


async def call_in_guest(
    ctx: AdmittedCall,
    handler: Handler,
    payload: dict[str, Any],
    progress: Progress | None,
) -> dict[str, Any]:
    if bound():
        return await handler(ctx, payload, progress)
    plugin_id, operation = identify_guest_handler(handler)
    grant = issue_grant(
        plugin_id=plugin_id,
        release_digest="in-process",
        command_id=operation,
        operation=operation,
        approved_permissions=frozenset({operation}),
    )
    token = bind(LoopbackPort(ctx, grant, snapshot_witness(grant)))
    try:
        return await handler(ctx, payload, progress)
    finally:
        reset(token)
