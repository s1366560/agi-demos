"""Read scoped project notifications from the Agent's authenticated socket."""

import json
from collections.abc import Awaitable, Callable
from typing import Any, Never

from src.host.operations.agent_package.turn_stream import _actor_socket, _next_event
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

_SOURCES = {
    "agent.project.status": ("subscribe_status", {"status_update"}),
    "agent.project.lifecycle": ("subscribe_lifecycle_state", {"lifecycle_state_change"}),
    "agent.project.sandbox": ("subscribe_sandbox", {"sandbox_state_change", "sandbox_event"}),
}


def supports_project_events(names: tuple[str, ...]) -> bool:
    return set(names) <= _SOURCES.keys()


async def stream_project_notification(
    app: Callable[..., Awaitable[None]],
    *,
    name: str,
    user_id: str,
    tenant_id: str,
    project_id: str,
    deliver: Callable[[dict[str, Any]], Awaitable[None]],
) -> Never:
    if name not in _SOURCES:
        raise OptionalBusinessError("forbidden", "unknown Agent project event")
    subscribe, frame_types = _SOURCES[name]
    async with _actor_socket(app, user_id, tenant_id) as (socket, incoming, outgoing):
        subscribed = False
        while True:
            frame = await _next_event(socket, outgoing, idle=None)
            kind = frame.get("type")
            if kind == "connected":
                if subscribed or frame.get("data", {}).get("user_id") != user_id:
                    raise OptionalBusinessError("forbidden", "Agent socket identity mismatch")
                await incoming.put(
                    {
                        "type": "websocket.receive",
                        "text": json.dumps(
                            {"type": subscribe, "tenant_id": tenant_id, "project_id": project_id}
                        ),
                    }
                )
                subscribed = True
            if (
                subscribed
                and kind == "ack"
                and frame.get("action") == subscribe
                and frame.get("project_id") == project_id
            ):
                await deliver({"type": "package.event.ready", "event": name})
            if (
                subscribed
                and kind in frame_types
                and frame.get("project_id") == project_id
                and frame.get("tenant_id", tenant_id) == tenant_id
            ):
                payload = {
                    key: frame[key]
                    for key in ("type", "data", "timestamp", "event_id")
                    if key in frame
                }
                await deliver({"type": "package.event", "event": name, "payload": payload})
