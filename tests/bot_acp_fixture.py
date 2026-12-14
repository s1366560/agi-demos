"""Deterministic ACP v1 stdio peer for the Rust and HTTP integration tests."""
import json
import pathlib
import sys
import time


def read():
    return json.loads(sys.stdin.readline())


def write(**payload):
    print(json.dumps({"jsonrpc": "2.0", **payload}), flush=True)


def update(text):
    write(method="session/update", params={
        "sessionId": "fixture",
        "update": {"sessionUpdate": "agent_message_chunk",
                   "content": {"type": "text", "text": text}},
    })


def main():
    init = read()
    assert init["method"] == "initialize"
    write(id=init["id"], result={"protocolVersion": 1, "agentCapabilities": {}})
    session = read()
    assert session["method"] == "session/new"
    write(id=session["id"], result={"sessionId": "fixture"})
    prompt = read()
    assert prompt["method"] == "session/prompt"
    request = prompt["params"]["prompt"][0]["text"]
    if request == "disconnect":
        return
    if request.startswith("hold "):
        update("working")
        time.sleep(float(request.split()[1]))
        update(" finished")
    else:
        update("first ")
        write(method="session/request_permission", id="choice", params={
            "sessionId": "fixture",
            "toolCall": {"toolCallId": "t1", "title": "Edit document"},
            "options": [{"kind": "allow_always", "optionId": "never"},
                        {"kind": "allow_once", "optionId": "once"},
                        {"kind": "reject_once", "optionId": "no"}],
        })
        decision = read()
        assert decision["id"] == "choice"
        if request in ("cancel", "cancel-lost", "cancel-late", "cancel-bad-id"):
            assert decision["result"]["outcome"]["outcome"] == "cancelled"
            assert read()["method"] == "session/cancel"
            if request == "cancel-lost":
                return
            if request == "cancel-late":
                write(id=prompt["id"], result={"stopReason": "end_turn", "text": "already done"})
                return
            if request == "cancel-bad-id":
                write(id=prompt["id"] + 1, result={"stopReason": "cancelled"})
                return
            pathlib.Path("cancel-observed").touch()
            write(id=prompt["id"], result={"stopReason": "cancelled"})
            return
        assert decision["result"]["outcome"] == {"outcome": "selected", "optionId": "once"}
        update("second")
    write(id=prompt["id"], result={"stopReason": "end_turn"})


if __name__ == "__main__":
    main()
