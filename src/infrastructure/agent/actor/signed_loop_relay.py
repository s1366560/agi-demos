"""Run-scoped, single-flight handoff for the signed, structural ReAct loop."""

from __future__ import annotations

import asyncio
import hmac
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Literal

from pydantic import BaseModel, ConfigDict, Field

from src.infrastructure.plugins.v2.runtime import RuntimeV2Error

if TYPE_CHECKING:
    from src.infrastructure.agent.actor.types import ProjectChatRequest
    from src.infrastructure.plugins.v2.runtime import OperationContextV2


class SignedLoopCall(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)

    digest: str = Field(pattern=r"^sha256:[0-9a-f]{64}$")
    phase: Literal["start", "stepped", "judged", "observed", "restart"]
    outcome: Literal["continue", "stop", "complete", "compact"]
    steps: int = Field(ge=0, le=1_000_000)


class SignedLoopReply(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)

    action: Literal["step", "judge", "observe", "finish", "stop"] | None = None


class SignedLoopDelivery(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)

    sequence: int = Field(gt=0)
    call: SignedLoopCall


def relay_unavailable() -> RuntimeV2Error:
    return RuntimeV2Error("ray_signed_loop_unavailable", "Host signed Agent loop is unavailable")


class SignedLoopMailbox:
    def __init__(self, capability: str) -> None:
        self._capability = capability
        self._ready = asyncio.Event()
        self._pending: SignedLoopDelivery | None = None
        self._reply: asyncio.Future[SignedLoopReply] | None = None
        self._sequence = 0
        self._closed = False

    def matches(self, capability: str) -> bool:
        return (
            not self._closed
            and isinstance(capability, str)
            and len(capability) == 64
            and capability.isascii()
            and hmac.compare_digest(self._capability, capability)
        )

    async def invoke(self, call: SignedLoopCall) -> str:
        if self._closed or self._pending is not None:
            raise relay_unavailable()
        self._sequence += 1
        delivery = SignedLoopDelivery(sequence=self._sequence, call=call)
        pending: asyncio.Future[SignedLoopReply] = asyncio.get_running_loop().create_future()
        self._pending, self._reply = delivery, pending
        self._ready.set()
        try:
            async with asyncio.timeout(65):
                reply = await pending
        except TimeoutError as exc:
            raise relay_unavailable() from exc
        finally:
            self._pending = self._reply = None
            if not self._closed:
                self._ready.clear()
        if reply.action is None:
            raise relay_unavailable()
        return reply.action

    async def take(self) -> SignedLoopDelivery | None:
        # Bounded wait leaves the host free to stop on worker shutdown.
        try:
            async with asyncio.timeout(1):
                await self._ready.wait()
        except TimeoutError:
            return None
        return self._pending if not self._closed else None

    def reply(self, sequence: int, reply: SignedLoopReply) -> bool:
        if (
            self._closed
            or self._pending is None
            or self._pending.sequence != sequence
            or self._reply is None
            or self._reply.done()
        ):
            return False
        self._reply.set_result(reply)
        # Do not offer a completed delivery to the next poll while invoke unwinds.
        self._ready.clear()
        return True

    def close(self) -> None:
        self._closed = True
        if self._reply is not None and not self._reply.done():
            self._reply.set_result(SignedLoopReply())
        self._ready.set()


@dataclass(frozen=True)
class ActiveSignedLoopRelay:
    run_id: str
    operation: OperationContextV2
    mailbox: SignedLoopMailbox


_active_relay: ContextVar[ActiveSignedLoopRelay | None] = ContextVar(
    "active_ray_signed_loop_relay", default=None
)


@asynccontextmanager
async def bind_signed_loop_relay(
    run_id: str, operation: OperationContextV2, mailbox: SignedLoopMailbox | None
) -> AsyncIterator[None]:
    token = _active_relay.set(
        ActiveSignedLoopRelay(run_id, operation, mailbox) if mailbox else None
    )
    try:
        yield
    finally:
        _active_relay.reset(token)


def current_signed_loop_relay(
    run_id: str, operation: OperationContextV2
) -> SignedLoopMailbox | None:
    relay = _active_relay.get()
    if relay is None or relay.run_id != run_id or relay.operation is not operation:
        return None
    return relay.mailbox


class SignedLoopActorMixin:
    """The mailbox stays on the admitted Ray actor; no new network API."""

    def __init__(self) -> None:
        self._signed_loop_mailboxes: dict[str, SignedLoopMailbox] = {}

    def register_signed_loop(self, request: ProjectChatRequest, *, busy: bool) -> bool:
        capability = request.host_signed_loop_capability
        if capability is None:
            return False
        mailbox = self._signed_loop_mailboxes.get(request.message_id)
        if mailbox is not None and mailbox.matches(capability):
            return True
        if busy or mailbox is not None:
            raise relay_unavailable()
        self._signed_loop_mailboxes[request.message_id] = SignedLoopMailbox(capability)
        return False

    def close_signed_loop(self, message_id: str) -> None:
        mailbox = self._signed_loop_mailboxes.pop(message_id, None)
        if mailbox is not None:
            mailbox.close()

    async def take_host_signed_loop(self, message_id: str, capability: str) -> dict[str, Any]:
        mailbox = self._signed_loop_mailboxes.get(message_id)
        if mailbox is None or not mailbox.matches(capability):
            return {"active": False}
        delivery = await mailbox.take()
        if not mailbox.matches(capability):
            return {"active": False}
        return {"active": True, "delivery": delivery.model_dump() if delivery else None}

    async def reply_host_signed_loop(
        self, message_id: str, capability: str, sequence: int, payload: dict[str, Any]
    ) -> bool:
        mailbox = self._signed_loop_mailboxes.get(message_id)
        if mailbox is None or not mailbox.matches(capability):
            return False
        return mailbox.reply(sequence, SignedLoopReply.model_validate(payload))
