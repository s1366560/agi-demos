"""Exercise interleaved replies and cancellation while a real guest reader owns stdin."""

import asyncio
import json
import os

import pytest

from plugins.business.guest_runtime import channel

pytestmark = pytest.mark.unit


@pytest.mark.parametrize("versioned", [True, False], ids=["v2", "legacy"])
async def test_interleaved_bridge_events_arrive_before_each_reply(monkeypatch, versioned):
    read_fd, write_fd = os.pipe()
    sent = asyncio.Queue()
    events = []
    envelope = {"protocol_version": 2, "request_id": "one"} if versioned else {}

    async def dispatch(start, port):
        assert start["operation"] == "read"

        async def publish(event):
            events.append(event["index"])
            await port.publish(event)

        async def invoke():
            a, b = await asyncio.gather(port.call("a", {}, publish), port.call("b", {}, publish))
            return {"a": a["output"], "b": b["output"]}

        port.write({"type": "result", "output": await port.run(invoke())})

    with os.fdopen(read_fd, "rb") as reader, os.fdopen(write_fd, "wb", buffering=0) as writer:
        monkeypatch.setattr(channel.sys, "stdin", reader)
        monkeypatch.setattr(channel, "_write", sent.put_nowait)

        def feed(**frame):
            writer.write(json.dumps({**envelope, **frame}).encode() + b"\n")

        task = asyncio.create_task(channel.serve(dispatch, 65536, negotiate=versioned))
        try:
            async with asyncio.timeout(3):
                if versioned:
                    assert (await sent.get())["type"] == "hello"
                feed(type="start", operation="read")
                a = await sent.get()
                b = await sent.get()
                assert (a["method"], b["method"]) == ("a", "b")
                for key, value in envelope.items():
                    assert a[key] == b[key] == value
                feed(type="event", id=b["id"], data={"index": 1}, extra="future")
                feed(id=b["id"], ok=True, output=20)
                assert (await sent.get())["data"] == {"index": 1}
                feed(type="event", id=a["id"], data={"index": 2})
                feed(id=a["id"], ok=True, output=10)
                assert (await sent.get())["data"] == {"index": 2}
                assert (await sent.get())["output"] == {"a": 10, "b": 20}
                await task
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
    assert events == [1, 2]


@pytest.mark.parametrize("reason", ["cancel", "eof", "mismatch"])
async def test_guest_handler_finishes_cleanup_when_request_ends(reason):
    reader = asyncio.StreamReader()
    port = channel.GuestChannel(reader, "one")
    entered = asyncio.Event()
    released = asyncio.Event()

    async def handler():
        entered.set()
        try:
            await asyncio.Future()
        finally:
            released.set()

    async with asyncio.timeout(3):
        task = asyncio.create_task(port.run(handler()))
        await entered.wait()
        if reason == "eof":
            reader.feed_eof()
        else:
            request_id = "other" if reason == "mismatch" else "one"
            frame = {"protocol_version": 2, "request_id": request_id, "type": "cancel"}
            reader.feed_data(json.dumps(frame).encode() + b"\n")
        with pytest.raises(ValueError if reason == "mismatch" else asyncio.CancelledError):
            await task
    assert released.is_set()
