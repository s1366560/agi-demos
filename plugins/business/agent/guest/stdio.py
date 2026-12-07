"""Stdio command guest. The parent process is the only host port."""

from __future__ import annotations

import asyncio
from typing import Any

from plugins.business.agent.guest.binding import RPC_LINE_LIMIT, CommandError, Progress, bind, reset
from plugins.business.agent.guest.dispatch import OPERATIONS, TOOLS
from plugins.business.guest_runtime.channel import GuestChannel, serve


class RpcPort:
    def __init__(
        self, channel: GuestChannel, user_id: str, tenant_id: str, project_id: str | None
    ) -> None:
        self.channel = channel
        self.user_id = user_id
        self.tenant_id = tenant_id
        self.project_id = project_id

    async def _call(
        self, method: str, params: dict[str, Any], progress: Progress | None = None
    ) -> object:
        message = await self.channel.call(method, params, progress or self.channel.publish)
        if not message.get("ok", False):
            raise CommandError(
                str(message.get("code") or "runtime_unavailable"),
                str(message.get("message") or "host call failed"),
            )
        return message.get("output")

    async def http(self, method: str, path: str, **kwargs: object) -> dict[str, Any]:
        return await self._call("http", {"method": method, "path": path, **kwargs})

    async def own(self, conversation_id: str) -> None:
        await self._call("own", {"conversation_id": conversation_id})

    async def local_ids(self, ids: list[str]) -> list[str]:
        return list(await self._call("local_ids", {"ids": ids}))

    async def meta(self, conversation_id: str) -> dict[str, Any] | None:
        return await self._call("meta", {"conversation_id": conversation_id})

    async def placements(self, ids: list[str]) -> dict[str, str]:
        return dict(await self._call("placements", {"ids": ids}))

    async def run_cloud(self, run_id: str, conversation_id: str) -> bool:
        return bool(
            await self._call("run_cloud", {"run_id": run_id, "conversation_id": conversation_id})
        )

    async def run_conversation(self, run_id: str) -> str | None:
        return await self._call("run_conversation", {"run_id": run_id})

    async def run_fields(self, run_id: str, conversation_id: str) -> dict[str, Any]:
        return await self._call(
            "run_fields", {"run_id": run_id, "conversation_id": conversation_id}
        )

    async def device(self, op: str, payload: dict[str, Any]) -> dict[str, Any]:
        return await self._call("device", {"op": op, "payload": payload})

    async def stream(self, message: dict[str, Any], progress: Progress | None) -> dict[str, Any]:
        return await self._call("stream", {"message": message}, progress)

    async def follow(self, request: dict[str, Any], progress: Progress | None) -> dict[str, Any]:
        return await self._call("follow", {"request": request}, progress)

    async def project_notification(self, event: str, progress: Progress | None) -> dict[str, Any]:
        return await self._call("project_notification", {"event": event}, progress)

    async def http_bytes(self, path: str, query: dict[str, Any] | None = None) -> dict[str, Any]:
        return await self._call("http_bytes", {"path": path, "query": query or {}})

    async def actor(self, action: str) -> str:
        return str(await self._call("actor", {"action": action}))

    async def voice(self, conversation_id: str) -> dict[str, str]:
        return await self._call("voice", {"conversation_id": conversation_id})

    async def welcome(self, complete: bool | None) -> dict[str, Any]:
        return await self._call("welcome", {"complete": complete})

    async def model_routes(self) -> dict[str, Any]:
        return await self._call("model_routes", {})

    async def lifecycle_snapshot(self) -> dict[str, Any]:
        return await self._call("lifecycle_snapshot", {})

    async def templates(self, limit: int) -> list[dict[str, Any]]:
        return list(await self._call("templates", {"limit": limit}))

    async def hitl(self, conversation_id: str, request_id: str) -> dict[str, Any] | None:
        return await self._call(
            "hitl", {"conversation_id": conversation_id, "request_id": request_id}
        )

    async def attachment_files(
        self, conversation_id: str, ids: list[str]
    ) -> dict[str, dict[str, Any]]:
        return dict(
            await self._call("attachment_files", {"conversation_id": conversation_id, "ids": ids})
        )

    async def attachment(self, payload: dict[str, Any]) -> dict[str, Any]:
        return await self._call("attachment", {"payload": payload})

    async def dashboard(self, op: str, payload: dict[str, Any]) -> dict[str, Any]:
        return await self._call("dashboard", {"op": op, "payload": payload})

    async def tenant_sessions(self, op: str, payload: dict[str, Any]) -> dict[str, Any]:
        return await self._call("tenant_sessions", {"op": op, "payload": payload})

    async def event_replay(self) -> dict[str, Any]:
        result = await self._call("event_replay", {})
        if not isinstance(result, dict):
            raise CommandError("runtime_unavailable", "invalid event replay response")
        return result

    async def execution_status(self) -> dict[str, Any]:
        result = await self._call("execution_status", {})
        if not isinstance(result, dict):
            raise CommandError("runtime_unavailable", "invalid execution status response")
        return result

    async def reflection_playbooks(self, *, project_id: str, limit: int) -> list[dict[str, Any]]:
        return list(
            await self._call("reflection_playbooks", {"project_id": project_id, "limit": limit})
        )

    async def reflection_verdicts(self, *, project_id: str, limit: int) -> list[dict[str, Any]]:
        return list(
            await self._call("reflection_verdicts", {"project_id": project_id, "limit": limit})
        )


async def _run(start: dict[str, Any], channel: GuestChannel) -> None:
    operation = start.get("operation")
    if channel.request_id is None and start.get("tool"):
        operation = TOOLS.get(start["tool"], operation)
    handler = OPERATIONS.get(operation or "")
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
        {
            "tenant_id": port.tenant_id,
            "project_id": port.project_id,
            "user_id": port.user_id,
            "id": port.user_id,
        },
    )()
    ctx = type("Ctx", (), {"scope": scope, "user": scope})()
    token = bind(port)

    try:
        output = await channel.run(handler(ctx, start.get("payload") or {}, channel.publish))
    except CommandError as exc:
        channel.write({"type": "result", "ok": False, "code": exc.code, "message": str(exc)})
    except Exception as exc:
        channel.write(
            {"type": "result", "ok": False, "code": "runtime_unavailable", "message": str(exc)}
        )
    else:
        channel.write({"type": "result", "ok": True, "output": output})
    finally:
        reset(token)


async def main(*, negotiate: bool = False) -> None:
    await serve(_run, RPC_LINE_LIMIT, negotiate=negotiate)


if __name__ == "__main__":
    asyncio.run(main())
