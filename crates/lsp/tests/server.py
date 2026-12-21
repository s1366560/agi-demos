"""A single language server speaking Content-Length framed JSON-RPC."""

import json
import os
import select
import sys
import time
from pathlib import Path


def record(event):
    with open("events", "a") as log:
        print(event, file=log)


def send(message, partial=False):
    data = json.dumps({"jsonrpc": "2.0", **message}).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode())
    if partial:
        sys.stdout.buffer.write(data[:8])
        sys.stdout.buffer.flush()
        time.sleep(1.0)
        data = data[8:]
        record("ready")
    sys.stdout.buffer.write(data)
    sys.stdout.buffer.flush()


def status(ready, partial=False):
    send({"method": "experimental/serverStatus", "params": {
        "health": "ok", "quiescent": ready,
    }}, partial)


record("start")
scenario = sys.argv[1]
seen = set()
for header in sys.stdin.buffer:
    length = int(header.split(b":")[1])
    assert sys.stdin.buffer.readline() == b"\r\n"
    msg = json.loads(sys.stdin.buffer.read(length))
    method = msg["method"]
    if method == "initialize":
        supports_status = msg["params"]["capabilities"].get("experimental", {}).get(
            "serverStatusNotification"
        )
        send({"id": msg["id"], "result": {"capabilities": {"hoverProvider": True}}})
    elif method == "textDocument/didClose":
        record("close")
    elif method == "textDocument/didOpen":
        assert msg["params"]["textDocument"]["text"] == Path("example.rs").read_text()
        record("open")
    elif method == "textDocument/hover":
        record("query")
        assert msg["id"] not in seen
        seen.add(msg["id"])
        n = len(seen)
        reply = {"id": msg["id"]}
        if scenario == "broken" and not Path("broken").exists():
            Path("broken").touch()
            os.close(sys.stdout.fileno())
            time.sleep(4)
            break
        if scenario == "busy-slow" and n == 1:
            status(False)
            time.sleep(1.0)
            send({**reply, "result": {"contents": "stale"}})
            continue
        if scenario == "useful":
            status(False)
        if scenario in ("indexing", "slow-index") and n == 1:
            assert supports_status
            status(False)
            send({**reply, "result": None})
            if scenario == "indexing":
                assert not select.select([sys.stdin], [], [], 0.1)[0]
                record("ready")
            status(True, scenario == "slow-index")
            continue
        if scenario == "slow-retry":
            time.sleep(0.6)
        if scenario == "edited" and n == 1:
            Path("example.rs").write_text("fn changed() {}")
        if scenario == "empty":
            reply["result"] = None if n == 1 else []
        elif scenario == "other-error":
            reply["error"] = {"code": -32602, "message": "content modified -32801"}
        elif (scenario in ("transient", "edited", "slow-retry") and n == 1) or (
            scenario == "persistent" and n <= 3
        ):
            reply["error"] = {"code": -32801, "message": "try later"}
        else:
            reply["result"] = {"contents": "ok"}
        send(reply)
