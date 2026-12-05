"""Data-plane calls bound by the business package. The host does not import it."""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from typing import Any, cast

from src.host.operations.guest_binding import require_guest_binding

_Invoke = Callable[[object, str, str, dict[str, Any], object | None], Awaitable[dict[str, Any]]]
_Registered = Callable[[str, str], bool]


async def invoke_data(
    ctx: object,
    plugin_id: str,
    name: str,
    params: dict[str, Any],
    progress: object | None = None,
) -> dict[str, Any]:
    function = cast("_Invoke", require_guest_binding().data_plane.invoke_data)
    return await function(ctx, plugin_id, name, params, progress)


def data_registered(plugin_id: str, name: str) -> bool:
    function = cast("_Registered", require_guest_binding().data_plane.data_registered)
    return function(plugin_id, name)
