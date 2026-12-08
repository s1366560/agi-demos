"""Call this process's own routes as the already-admitted actor.

The caller bearer is not copied onto the ASGI request. Routes that read the
process-local admission see the actor; an external client cannot set it.
"""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Protocol

import httpx
from starlette.types import ASGIApp

from src.host.operations.agent_package.admission import admit


class _User(Protocol):
    @property
    def id(self) -> object: ...


class _Scope(Protocol):
    @property
    def tenant_id(self) -> str: ...


class _Request(Protocol):
    @property
    def app(self) -> ASGIApp: ...


class AdmittedCall(Protocol):
    @property
    def user(self) -> _User: ...

    @property
    def scope(self) -> _Scope: ...

    @property
    def request(self) -> _Request: ...


@asynccontextmanager
async def admitted_client(ctx: AdmittedCall) -> AsyncIterator[httpx.AsyncClient]:
    with admit(str(ctx.user.id), ctx.scope.tenant_id):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=ctx.request.app),
            base_url="http://localhost",
            trust_env=False,
            follow_redirects=False,
        ) as client:
            yield client
