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


class _GuestEOF(EOFError):
    pass


async def _stderr_tail(reader: asyncio.StreamReader) -> bytes:
    tail = b""
    while data := await reader.read(8192):
        tail = (tail + data)[-2000:]
    return tail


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


class _Channel:
    def __init__(self, process: asyncio.subprocess.Process) -> None:
        assert process.stdin is not None
        assert process.stdout is not None
        self.process = process
        self.stdin = process.stdin
        self.stdout = process.stdout
        self.request_id: str | None = None

    async def write(self, frame: Frame) -> None:
        if self.request_id is not None:
            frame = {**frame, "protocol_version": 2, "request_id": self.request_id}
        self.stdin.write(json.dumps(frame, separators=(",", ":")).encode() + b"\n")
        await self.stdin.drain()

    async def start(self, start: Frame, *, negotiate: bool) -> None:
        if negotiate:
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

    reading = asyncio.create_task(receive())
    serving = asyncio.create_task(dispatch())
    try:
        _, result = await asyncio.gather(reading, serving)
        return result
    finally:
        reading.cancel()
        serving.cancel()
        await asyncio.gather(reading, serving, return_exceptions=True)


async def _reap(channel: _Channel, *, cancel: bool) -> None:
    process = channel.process
    try:
        if cancel and channel.request_id is not None and process.returncode is None:
            with suppress(TimeoutError, BrokenPipeError, ConnectionResetError):
                async with asyncio.timeout(_CANCEL_GRACE_SECONDS):
                    await channel.write({"type": "cancel"})
                    await process.wait()
    finally:
        if process.returncode is None:
            with suppress(ProcessLookupError):
                process.kill()
        # Flush paused stdout transports too. A bare wait() can deadlock on a full pipe.
        channel.stdin.close()
        while await channel.stdout.read(65536):
            pass
        await process.wait()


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
    channel = None
    diagnostics = None
    complete = False
    try:
        try:
            async with deadline:
                process = await asyncio.create_subprocess_exec(
                    sys.executable,
                    "-m",
                    versioned if negotiate else module,
                    stdin=asyncio.subprocess.PIPE,
                    stdout=asyncio.subprocess.PIPE,
                    stderr=asyncio.subprocess.PIPE if relay_events else asyncio.subprocess.DEVNULL,
                    cwd=root,
                    env=env,
                    limit=line_limit,
                )
                channel = _Channel(process)
                if process.stderr is not None:
                    diagnostics = asyncio.create_task(_stderr_tail(process.stderr))
                await channel.start(start, negotiate=negotiate)
                result = await _exchange(channel, serve, progress, relay_events=relay_events)
                complete = True
        finally:
            if channel is not None:
                await _reap(channel, cancel=not complete)
            if diagnostics is not None:
                await diagnostics
    except _GuestEOF as exc:
        tail = diagnostics.result().decode(errors="replace") if diagnostics is not None else ""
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
