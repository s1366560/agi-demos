"""Compatibility wrapper. The socket is opened by the host without the caller bearer."""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from typing import Any, Protocol

from src.host.operations.agent_package.turn_stream import (
    Progress,
    StreamIdle,
    actor_control,
    stream_follow as host_follow,
    stream_turn as host_stream,
)
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

__all__ = [
    "FOLLOW_FIRST_IDLE_SECONDS",
    "StreamIdle",
    "call_actor_control",
    "stream_follow",
    "stream_turn",
]

# Re-read here so a test can shorten the first quiet wait without patching the host.
FOLLOW_IDLE_SECONDS = 60.0
FOLLOW_FIRST_IDLE_SECONDS = 5.0


class _Scope(Protocol):
    @property
    def tenant_id(self) -> str: ...

    @property
    def project_id(self) -> str | None: ...


class _User(Protocol):
    @property
    def id(self) -> object: ...


type _App = Callable[..., Awaitable[None]]


class _Request(Protocol):
    @property
    def app(self) -> _App: ...


class _Turn(Protocol):
    @property
    def request(self) -> _Request: ...

    @property
    def user(self) -> _User: ...

    @property
    def scope(self) -> _Scope: ...


def _project(ctx: _Turn) -> str:
    project_id = ctx.scope.project_id
    if not isinstance(project_id, str) or not project_id:
        raise OptionalBusinessError("forbidden", "A project is required")
    return project_id


async def stream_turn(
    ctx: _Turn, data: dict[str, Any], progress: Progress | None
) -> dict[str, Any]:
    return await host_stream(
        ctx.request.app,
        user_id=str(ctx.user.id),
        tenant_id=ctx.scope.tenant_id,
        project_id=_project(ctx),
        data=data,
        progress=progress,
    )


class _Follow(Protocol):
    conversation_id: str
    from_time_us: int
    from_counter: int


async def stream_follow(
    ctx: _Turn,
    data: _Follow,
    run: dict[str, Any],
    progress: Progress | None,
) -> dict[str, Any]:
    try:
        return await host_follow(
            ctx.request.app,
            user_id=str(ctx.user.id),
            tenant_id=ctx.scope.tenant_id,
            project_id=_project(ctx),
            conversation_id=data.conversation_id,
            from_time_us=data.from_time_us,
            from_counter=data.from_counter,
            run_id=str(run["id"]),
            revision=run.get("revision"),
            progress=progress,
            first_idle=FOLLOW_FIRST_IDLE_SECONDS,
            idle_after=FOLLOW_IDLE_SECONDS,
        )
    except OptionalBusinessError as exc:
        if exc.code == "stream_idle" and not isinstance(exc, StreamIdle):
            raise StreamIdle(exc.code, str(exc)) from exc
        raise


async def call_actor_control(ctx: _Turn, action: str) -> str:
    return await actor_control(
        ctx.request.app,
        user_id=str(ctx.user.id),
        tenant_id=ctx.scope.tenant_id,
        project_id=_project(ctx),
        action=action,
    )
