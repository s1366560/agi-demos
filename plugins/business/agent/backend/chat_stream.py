"""Compatibility wrapper. The socket is opened by the host without the caller bearer."""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from typing import Any, Protocol

from src.host.operations.agent_package.turn_stream import (
    Progress,
    actor_control,
    stream_turn as host_stream,
)
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

__all__ = ["call_actor_control", "stream_turn"]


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


async def call_actor_control(ctx: _Turn, action: str) -> str:
    return await actor_control(
        ctx.request.app,
        user_id=str(ctx.user.id),
        tenant_id=ctx.scope.tenant_id,
        project_id=_project(ctx),
        action=action,
    )
