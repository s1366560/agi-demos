"""One stdin/stdout exchange. Legacy entrypoints stay silent until the host sends start."""

from __future__ import annotations

import asyncio
import json
import sys
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from collections.abc import Awaitable, Callable

type Frame = dict[str, Any]


def _write(frame: Frame) -> None:
    sys.stdout.write(json.dumps(frame, separators=(",", ":")) + "\n")
    sys.stdout.flush()


class GuestChannel:
    def __init__(self, reader: asyncio.StreamReader, request_id: str | None) -> None:
        self.reader = reader
        self.request_id = request_id
        self._next_id = 1
        self._pending: dict[int, asyncio.Queue[Frame]] = {}

    def write(self, frame: Frame) -> None:
        if self.request_id is not None:
            frame = {**frame, "request_id": self.request_id, "protocol_version": 2}
        _write(frame)

    async def publish(self, data: Frame) -> None:
        self.write({"type": "progress", "data": data})

    async def call(
        self, method: str, params: Frame, progress: Callable[[Frame], Awaitable[None]] | None
    ) -> Frame:
        call_id = self._next_id
        self._next_id += 1
        replies: asyncio.Queue[Frame] = asyncio.Queue()
        self._pending[call_id] = replies
        try:
            self.write({"type": "call", "id": call_id, "method": method, "params": params})
            while True:
                frame = await replies.get()
                if frame.get("type") != "event":
                    return frame
                if progress is not None:
                    await progress(frame["data"])
        finally:
            del self._pending[call_id]

    async def _receive(self) -> None:
        while line := await self.reader.readline():
            frame = json.loads(line)
            if self.request_id is not None:
                if (
                    frame.get("request_id") != self.request_id
                    or type(frame.get("protocol_version")) is not int
                    or frame["protocol_version"] != 2
                ):
                    raise ValueError("mismatched guest request")
                if frame.get("type") == "cancel":
                    raise asyncio.CancelledError
            replies = self._pending.get(frame["id"])
            if replies is not None:
                replies.put_nowait(frame)
        if self.request_id is not None:
            raise asyncio.CancelledError

    async def run(self, command: Awaitable[Frame]) -> Frame:
        handler = asyncio.ensure_future(command)
        receiver = asyncio.create_task(self._receive())
        try:
            done, _ = await asyncio.wait((receiver, handler), return_when=asyncio.FIRST_COMPLETED)
            if receiver in done:
                receiver.result()
            return await handler
        finally:
            receiver.cancel()
            handler.cancel()
            await asyncio.gather(receiver, handler, return_exceptions=True)


async def serve(
    dispatch: Callable[[Frame, GuestChannel], Awaitable[None]],
    limit: int,
    *,
    negotiate: bool,
) -> None:
    reader = asyncio.StreamReader(limit=limit)
    transport, _ = await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin
    )
    try:
        if negotiate:
            _write({"type": "hello", "versions": [2]})
        line = await reader.readline()
        if not line:
            return
        start = json.loads(line)
        request_id = None
        if negotiate or "protocol_version" in start or "request_id" in start:
            request_id = start.get("request_id")
            if (
                start.get("type") != "start"
                or type(start.get("protocol_version")) is not int
                or start["protocol_version"] != 2
                or not isinstance(request_id, str)
                or not request_id
            ):
                raise ValueError("invalid versioned guest start")
        await dispatch(start, GuestChannel(reader, request_id))
    except asyncio.CancelledError:
        # The command and its port have finished unwinding. No terminal reply is due.
        return
    finally:
        transport.close()
