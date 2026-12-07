"""Stdio command guest. The parent process is the only host port."""

from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable
from typing import TYPE_CHECKING, Any

from fastapi import HTTPException
from pydantic import ValidationError

from plugins.business.guest_runtime.binding import (
    RPC_LINE_LIMIT,
    CommandError,
    Progress,
    bind,
    reset,
)
from plugins.business.guest_runtime.channel import GuestChannel, serve
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

if TYPE_CHECKING:
    from collections.abc import Mapping


Handler = Callable[[Any, dict[str, Any], Progress | None], Awaitable[dict[str, Any]]]


class RpcPort:
    def __init__(
        self, channel: GuestChannel, user_id: str, tenant_id: str, project_id: str | None
    ) -> None:
        self.channel = channel
        self.user_id = user_id
        self.tenant_id = tenant_id
        self.project_id = project_id

    async def _call(
        self,
        method: str,
        params: dict[str, Any],
        progress: Progress | None = None,
    ) -> object:
        message = await self.channel.call(method, params, progress)
        if not message.get("ok", False):
            raise CommandError(
                str(message.get("code") or "runtime_unavailable"),
                str(message.get("message") or "host call failed"),
            )
        return message.get("output")

    async def call(self, name: str, payload: dict[str, Any]) -> dict[str, Any]:
        output = await self._call("call", {"name": name, "payload": payload})
        if not isinstance(output, dict):
            raise CommandError("runtime_unavailable", "host capability returned no object")
        return output

    async def http(
        self,
        method: str,
        path: str,
        *,
        body: dict[str, Any] | None = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        output = await self._call(
            "http",
            {"method": method, "path": path, "body": body, "query": query, "headers": headers},
        )
        if not isinstance(output, dict):
            raise CommandError("runtime_unavailable", "host route returned no object")
        return output

    async def data(
        self,
        name: str,
        params: dict[str, Any],
        progress: Progress | None = None,
    ) -> dict[str, Any]:
        output = await self._call("data", {"name": name, "params": params}, progress)
        if not isinstance(output, dict):
            raise CommandError("runtime_unavailable", "host data returned no object")
        return output


def _failure(exc: Exception) -> tuple[str, str]:
    if isinstance(exc, CommandError | OptionalBusinessError):
        return exc.code, str(exc)
    if isinstance(exc, HTTPException):
        code = {
            400: "invalid_input",
            401: "forbidden",
            403: "forbidden",
            404: "page_not_found",
            409: "conflict",
            422: "invalid_input",
        }.get(exc.status_code, "runtime_unavailable")
        detail = exc.detail if isinstance(exc.detail, str) else "invalid command input"
        return code, detail
    if isinstance(exc, ValidationError):
        return "invalid_input", "invalid command input"
    return "runtime_unavailable", str(exc)


async def _run(
    start: dict[str, Any], channel: GuestChannel, operations: Mapping[str, Handler]
) -> None:
    allowed = {"operation", "payload", "user_id", "tenant_id", "project_id"}
    if channel.request_id is None and not set(start) <= allowed:
        channel.write(
            {
                "type": "result",
                "ok": False,
                "code": "forbidden",
                "message": "unexpected guest input",
            }
        )
        return
    handler = operations.get(str(start.get("operation") or ""))
    if handler is None:
        channel.write(
            {"type": "result", "ok": False, "code": "forbidden", "message": "unknown command"}
        )
        return
    port = RpcPort(
        channel,
        user_id=str(start["user_id"]),
        tenant_id=str(start["tenant_id"]),
        project_id=start.get("project_id"),
    )

    scope = type(
        "Scope",
        (),
        {"tenant_id": port.tenant_id, "project_id": port.project_id, "user_id": port.user_id},
    )()
    ctx = type("Ctx", (), {"scope": scope, "user": scope})()
    token = bind(port)

    try:
        output = await channel.run(handler(ctx, start.get("payload") or {}, channel.publish))
    except Exception as exc:
        code, message = _failure(exc)
        channel.write({"type": "result", "ok": False, "code": code, "message": message})
    else:
        channel.write({"type": "result", "ok": True, "output": output})
    finally:
        reset(token)


def main(operations: Mapping[str, Handler], *, negotiate: bool = False) -> None:
    async def dispatch(start: dict[str, Any], channel: GuestChannel) -> None:
        await _run(start, channel, operations)

    asyncio.run(serve(dispatch, RPC_LINE_LIMIT, negotiate=negotiate))
