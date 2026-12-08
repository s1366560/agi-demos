"""Single-use NDJSON transport for the local application guest. The bridge owns authorization."""

from __future__ import annotations

import asyncio
import json
import sys
from collections.abc import Awaitable, Callable
from contextlib import suppress
from typing import TYPE_CHECKING, Any
from uuid import uuid4

from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

if TYPE_CHECKING:
    from pathlib import Path


type Frame = dict[str, Any]
type Progress = Callable[[Frame], Awaitable[None]]
type Serve = Callable[[Frame, Progress | None], Awaitable[tuple[Any, str | None, str | None]]]

_CALL_SECONDS = 60.0
_CANCEL_GRACE_SECONDS = 0.25
_REAP_SECONDS = 1.0


class _GuestEOF(EOFError):
    pass


async def _read(reader: asyncio.StreamReader) -> Frame:
    try:
        line = await reader.readline()
        if not line:
            raise _GuestEOF
        frame = json.loads(line)
    except (ValueError, UnicodeError) as exc:
        raise OptionalBusinessError("runtime_unavailable", "invalid guest frame") from exc
    if not isinstance(frame, dict):
        raise OptionalBusinessError("runtime_unavailable", "missing guest frame")
    return frame


class _Channel(asyncio.subprocess.SubprocessStreamProtocol):
    def __init__(self, limit: int, loop: asyncio.AbstractEventLoop) -> None:
        super().__init__(limit, loop)
        self.request_id: str | None = None
        self.exited = asyncio.Event()
        self.stderr_tail = b""

    def pipe_data_received(self, fd: int, data: bytes | str) -> None:
        if fd == 2:
            chunk = data.encode() if isinstance(data, str) else data
            self.stderr_tail = (self.stderr_tail + chunk)[-2000:]
        else:
            super().pipe_data_received(fd, data)

    def process_exited(self) -> None:
        # asyncio reports waitpid independently of connection_lost on either pipe.
        self.exited.set()
        super().process_exited()

    async def write(self, frame: Frame) -> None:
        if self.request_id is not None:
            frame = {**frame, "protocol_version": 2, "request_id": self.request_id}
        assert self.stdin is not None
        self.stdin.write(json.dumps(frame, separators=(",", ":")).encode() + b"\n")
        await self.stdin.drain()

    async def start(self, start: Frame, *, negotiate: bool) -> None:
        if negotiate:
            assert self.stdout is not None
            hello = await _read(self.stdout)
            versions = hello.get("versions")
            if (
                hello.get("type") != "hello"
                or not isinstance(versions, list)
                or not any(type(version) is int and version == 2 for version in versions)
            ):
                raise OptionalBusinessError("runtime_unavailable", "no supported guest protocol")
            self.request_id = uuid4().hex
            start = {**start, "type": "start"}
        await self.write(start)

    async def receive(self) -> Frame:
        assert self.stdout is not None
        frame = await _read(self.stdout)
        if self.request_id is not None and (
            frame.get("request_id") != self.request_id
            or type(frame.get("protocol_version")) is not int
            or frame["protocol_version"] != 2
        ):
            raise OptionalBusinessError("runtime_unavailable", "mismatched guest response")
        return frame


async def _exchange(
    channel: _Channel, serve: Serve, progress: Progress | None, *, relay_events: bool
) -> Frame:
    # One sequential bridge per invocation, including when the guest issues concurrent RPCs.
    # Read stdout independently so transformed progress can arrive while the bridge is busy.
    messages: asyncio.Queue[Frame] = asyncio.Queue(maxsize=16)

    async def receive() -> None:
        while True:
            frame = await channel.receive()
            kind = frame.get("type")
            if kind == "progress":
                if progress is not None:
                    await progress(frame["data"])
            elif kind in ("call", "result"):
                await messages.put(frame)
                if kind == "result":
                    return
            else:
                raise OptionalBusinessError("runtime_unavailable", "unexpected guest frame")

    async def dispatch() -> Frame:
        while True:
            message = await messages.get()
            if message["type"] == "result":
                return message
            call_id = message["id"]

            async def relay(data: Frame, reply_id: object = call_id) -> None:
                await channel.write({"type": "event", "id": reply_id, "data": data})

            output, code, detail = await serve(message, relay if relay_events else progress)
            reply = {"id": call_id, "ok": code is None, "output": output}
            if code is not None:
                reply.update(code=code, message=detail)
            await channel.write(reply)

    return await _await_exchange(asyncio.create_task(receive()), asyncio.create_task(dispatch()))


async def _await_exchange(reading: asyncio.Task[None], serving: asyncio.Task[Frame]) -> Frame:
    try:
        done, _ = await asyncio.wait((reading, serving), return_when=asyncio.FIRST_COMPLETED)
        if reading in done:
            reading.result()  # Propagate a reader failure even if the bridge is blocked.
        return await asyncio.shield(serving)
    finally:
        # Only this block forwards cancellation to the children. Wait for async
        # bridge release even if the caller cancels again during teardown.
        reading.cancel()
        serving.cancel()
        joined = asyncio.gather(reading, serving, return_exceptions=True)
        interrupted = False
        while not joined.done():
            try:
                await asyncio.shield(joined)
            except asyncio.CancelledError:
                interrupted = True
        if interrupted:
            raise asyncio.CancelledError


async def _reap(transport: asyncio.SubprocessTransport, channel: _Channel) -> None:
    try:
        if (
            not transport.is_closing()
            and channel.request_id is not None
            and not channel.exited.is_set()
        ):
            with suppress(TimeoutError, BrokenPipeError, ConnectionResetError):
                async with asyncio.timeout(_CANCEL_GRACE_SECONDS):
                    await channel.write({"type": "cancel"})
                    await channel.exited.wait()
    finally:
        # Closing the owning transport closes all parent pipe endpoints and kills
        # a live guest. Other writers may keep a pipe open beyond this invocation.
        transport.close()
        if not channel.exited.is_set():
            # The loop's child watcher still owns reaping after a delayed exit
            # notification. Preserve the original error or caller cancellation.
            with suppress(TimeoutError):
                async with asyncio.timeout(_REAP_SECONDS):
                    await channel.exited.wait()


async def invoke_guest(
    module: str,
    start: Frame,
    serve: Serve,
    progress: Progress | None,
    *,
    root: Path,
    env: dict[str, str],
    line_limit: int,
    relay_events: bool,
) -> Frame:
    # This is the installed reader alongside the module we actually launch. Signed
    # contribution versions and requested permissions do not identify its wire protocol.
    versioned = module + "_v2"
    negotiate = root.joinpath(*versioned.split(".")).with_suffix(".py").is_file()
    deadline = asyncio.timeout(_CALL_SECONDS)
    loop = asyncio.get_running_loop()
    channel = _Channel(line_limit, loop)
    transport = None
    try:
        try:
            async with deadline:
                transport, _ = await loop.subprocess_exec(
                    lambda: channel,
                    sys.executable,
                    "-m",
                    versioned if negotiate else module,
                    stdin=asyncio.subprocess.PIPE,
                    stdout=asyncio.subprocess.PIPE,
                    stderr=asyncio.subprocess.PIPE if relay_events else asyncio.subprocess.DEVNULL,
                    cwd=root,
                    env=env,
                )
                await channel.start(start, negotiate=negotiate)
                result = await _exchange(channel, serve, progress, relay_events=relay_events)
                transport.close()
                await channel.exited.wait()
        finally:
            if transport is not None:
                await _reap(transport, channel)
    except _GuestEOF as exc:
        tail = channel.stderr_tail.decode(errors="replace")
        raise OptionalBusinessError(
            "runtime_unavailable", tail or "command guest closed stdout"
        ) from exc
    except TimeoutError as exc:
        if not deadline.expired():
            raise
        raise OptionalBusinessError(
            "runtime_unavailable", "guest command deadline exceeded"
        ) from exc
    except (BrokenPipeError, ConnectionResetError) as exc:
        raise OptionalBusinessError("runtime_unavailable", "guest pipe closed") from exc
    if not result.get("ok", False):
        raise OptionalBusinessError(str(result.get("code")), str(result.get("message")))
    output = result.get("output")
    if not isinstance(output, dict):
        raise OptionalBusinessError("runtime_unavailable", "command guest returned no object")
    return output
