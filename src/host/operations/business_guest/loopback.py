"""Loopback entry bound by the business package. The host does not import it."""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from typing import Any, cast

from src.host.operations.admitted_loopback import AdmittedCall
from src.host.operations.guest_binding import require_guest_binding

Handler = Callable[..., Awaitable[dict[str, Any]]]
_Call = Callable[
    [AdmittedCall, Handler, dict[str, Any], object | None],
    Awaitable[dict[str, Any]],
]


async def call_in_guest(
    ctx: AdmittedCall,
    handler: Handler,
    payload: dict[str, Any],
    progress: object | None,
) -> dict[str, Any]:
    function = cast("_Call", require_guest_binding().loopback.call_in_guest)
    return await function(ctx, handler, payload, progress)
