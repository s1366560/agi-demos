"""Offline HTTP integration test for Bot, Agent and two real ACP subprocesses.

Run after cargo build -p agistack-host. Uses the Python standard library, a
temporary SQLite workspace, a scripted SSE model and ephemeral loopback ports.
"""
import argparse
import contextlib
import http.server
import json
import pathlib
import secrets
import select
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[1]
PEER = ROOT / "tests/bot_acp_fixture.py"


def answer(text):
    return {"action": "answer", "verified": True,
            "verification": "checked fixture outputs", "text": text}


def decide(context):
    """A deterministic scripted model. Each step must see the expected context."""
    request = context["request"]
    updates = str((context["updates"], context.get("reviews"), context.get("requirements")))

    def assign(target, objective):
        if context.get("restricted_sharing"):
            return {"target": target, "excerpts": [request]}
        return {"target": target, "objective": objective}

    if context.get("introduction"):
        return answer("I can check conversion rates. Send visits and registrations to begin.")
    if context.get("observe"):
        if request.startswith("hold ") and "follow-up" in updates:
            return {"action": "update", "text": "Checking the extra requirement."}
        return {"action": "wait", "text": ""}
    if request == "Compare packages":
        if not context["requirements"]:
            return {"action": "ask", "text": "Compare both packages or only the first?"}
        assert "Both packages" in context["requirements"][-1]["text"]
        assert any(row["source"] == "question" and "only the first" in row["text"]
                   for row in context["updates"])
        return answer("Both packages checked.")
    if request in ("Both packages", "How many days in a week?"):
        waiting = next(row for row in context["active_tasks"] if row["objective"] == "Compare packages")
        assert waiting["question"]["text"] == "Compare both packages or only the first?"
        if request == "How many days in a week?":
            return {**answer("Seven days."), "reply_to_question": "independent"}
        return {"action": "append", "text": "Scope confirmed", "reply_to_question": waiting["task_id"]}
    if request == "one-time read":
        assert sorted(t["name"] for t in context["tools"]) == ["glob", "grep", "list", "read"]
        assert not context["targets"]
        if context["updates"]:
            assert "evidence-line" in updates
            return answer("Read the selected line.")
        return {"action": "tool", "tool": "read", "text": "Read line two.",
                "arguments": {"path": "one-time.txt", "offset_line": 2, "limit_lines": 1}}
    if request == "check one-time access":
        assert not context["tools"] and not context["targets"]
        return answer("No workspace assigned.")
    if request == "write fixture":
        if context["updates"]:
            return answer("received tool output")
        return {"action": "tool", "tool": "write", "text": "Write the approved test file.",
                "arguments": {"path": "approval.txt", "content": "checked"}}
    if context["review"]:
        if request == "review tables":
            assert "14% to 16%" in updates
            return answer("Verified 84/600 = 14%, 128/800 = 16%. Up 2 percentage points.")
        if request == "multi":
            assert all(s in updates for s in ("first second", "internal value", "local-dev"))
            return answer("combined output")
        if request.startswith("hold "):
            assert "follow-up" in updates and "working finished" in updates
            return {**answer("follow-up acknowledged"), "review_applicability": [
                {"task_id": receipt["task_id"], "applies": True} for receipt in context["reviews"]
            ]}
        raise AssertionError("unexpected verification")
    if request == "progress":
        active = next(t for t in context["active_tasks"] if t["objective"].startswith("hold "))
        return {"action": "status", "task_id": active["task_id"], "text": "still working"}
    if request == "review tables" and context["request_source"] == "delegation":
        return answer("14% to 16%")
    if request == "review tables":
        peer = next(t["target"] for t in context["targets"] if t["target"].startswith("bot:"))
        return {"action": "delegate", "text": "I will ask for an independent check.",
                "assignments": [assign(peer, "check 84/600 and 128/800")]}
    if request == "check 84/600 and 128/800":
        return answer("14% to 16%")
    if request in ("parallel", "standalone") or context.get("routine"):
        return answer("independent result")
    targets = ["acp:fixture"]
    if request == "multi":
        targets.extend(("agent:default", "acp:host"))
    return {
        "action": "delegate", "text": "starting",
        "assignments": [assign(t, request) for t in targets],
    }


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        names = [t.get("function", {}).get("name") for t in body.get("tools", [])]
        if "bot_suggest" in names or "bot_decide" in names:
            assert body["parallel_tool_calls"] is False
            context = json.loads(body["messages"][-1]["content"])
            if "bot_suggest" in names:
                name = "bot_suggest"
                result = {"name": "Conversion analyst", "role": "Analyst",
                          "skills": ["Compare conversion rates"], "tools": ["list"],
                          "targets": ["agent:default"], "greeting": "Send the registration data.",
                          "instructions": "Check calculations against the input counts."}
                self.server.calls.append((context["purpose"], "suggest"))
            else:
                name = "bot_decide"
                phase = "observe" if context.get("observe") else context["review"]
                self.server.calls.append((context["request"], phase))
                result = getattr(self.server, "decide", decide)(context)
                # These scripted conversations exercise individual operations.
                # The workspace catalog also offers a full repository review.
                schema = body["tools"][names.index(name)]["function"]["parameters"]
                if "work_scope" in schema.get("required", []):
                    result = {"work_scope": "other", **result}
            call = {
                "index": 0, "id": "call-" + secrets.token_hex(4), "type": "function",
                "function": {"name": name, "arguments": json.dumps(result)},
            }
            delta, reason = {"role": "assistant", "tool_calls": [call]}, "tool_calls"
        else:
            self.server.calls.append(("internal", False))
            delta, reason = {"role": "assistant", "content": "internal value"}, "stop"
        chunks = [
            {"choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": reason}],
             "usage": {"prompt_tokens": 45, "completion_tokens": 23}},
        ]
        data = "".join("data: " + json.dumps(chunk) + "\n\n" for chunk in chunks)
        output = (data + "data: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-type", "text/event-stream")
        self.send_header("Content-Length", str(len(output)))
        self.end_headers()
        self.wfile.write(output)


class Client:
    def __init__(self, url, secret):
        self.url = url + "/api/v1/"
        self.headers = {"X-Agistack-IPC-Secret": secret, "Content-Type": "application/json"}
        self.http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.bot = ""

    def api(self, path, payload=None, expected=200):
        if "/" not in path:
            path = "p/agistack.bot/" + path
        data = None if payload is None else json.dumps(payload).encode()
        request = urllib.request.Request(self.url + path, data=data, headers=self.headers)
        with self.http.open(request, timeout=5) as reply:
            assert reply.status == expected, (path, reply.status)
            return json.load(reply)

    def send(self, text, reply_to=None):
        body = {"message_id": "msg-" + text, "text": text,
                "conversation_id": self.bot, "reply_to": reply_to}
        started = time.monotonic()
        receipt = self.api("messages", body, expected=202)
        print(f"202 {text} in {(time.monotonic() - started)*1000:.1f} ms", flush=True)
        assert receipt == self.api("messages", body, expected=202)
        return receipt["task_id"]

    def wait(self, root, target, state, progress=None, timeout=15):
        deadline = time.monotonic() + timeout
        while True:
            jobs = [j for j in self.api("snapshot")["tasks"] if j["root_task_id"] == root]
            for job in jobs:
                if job["target"] == target and job["state"] == state:
                    if progress is None or progress == job["progress"]:
                        return job
            if time.monotonic() >= deadline:
                summary = [(j["target"], j["state"], j["result"][:120]) for j in jobs]
                raise AssertionError(f"waiting for {target} {state}, observed {summary}")
            time.sleep(0.1)


@contextlib.contextmanager
def desktop_host(host, workspace, *, provider_env=None, acp_targets=None):
    identity = {"cwd": str(workspace), "tenant_id": "default", "user_id": "local-owner"}
    endpoints = [
        dict(identity, name="fixture", command=sys.executable, args=["-u", str(PEER)]),
        dict(identity, name="host", command=str(host),
             args=["--profile", "acp", "--data-dir", str(workspace / "acp")]),
    ]
    if acp_targets is not None:
        endpoints = acp_targets
    secret = secrets.token_urlsafe(40)
    env = {
        "PATH": "/usr/bin:/bin", "HOME": str(workspace), "TMPDIR": str(workspace),
        "AGISTACK_BOT_ACP_ENDPOINTS": json.dumps(endpoints), "AGISTACK_IPC_SECRET": secret,
        "AGISTACK_MODELS_DEV_OFFLINE": "1", "RUST_LOG": "error",
    }
    if provider_env:
        env.update(provider_env)
    args = [host, "--profile", "desktop", "--bind", "127.0.0.1:0",
            "--workspace", workspace, "--data-dir", workspace / "data"]
    with subprocess.Popen(args, env=env, cwd=workspace, stdout=subprocess.PIPE) as child:
        try:
            if not select.select([child.stdout], [], [], 15)[0]:
                raise TimeoutError("host startup timed out")
            hello = json.loads(child.stdout.readline())
            assert hello["ready"]
            yield Client(hello["url"], secret)
        finally:
            child.terminate()
            try:
                child.wait(timeout=6)
            except subprocess.TimeoutExpired:
                child.kill()


def exercise_sync(c, peer, intro):
    """The opt-in page can omit an unchanged catalog without breaking v1 polling."""
    snapshot = c.api("snapshot")
    cursor = snapshot["revision"]
    assert c.api("status")["revision"] == cursor
    legacy = c.api(f"events?after={cursor}")
    assert legacy["bots"] == snapshot["bots"] and "has_more" not in legacy
    idle = c.api(f"events?after={cursor}&page=1&wait_ms=25")
    assert idle["revision"] == cursor and idle["has_more"] is False
    assert not any(idle[field] for field in ("bots", "rooms", "tasks", "messages"))
    first = c.api("events?after=0&page=1")
    assert first["revision"] == cursor and first["has_more"] is False
    assert any(t["task_id"] == intro["task_id"] for t in first["tasks"])
    runs = c.api(f"history?kind=tasks&conversation_id={peer}")
    assert runs and all(r["task"]["conversation_id"] == peer for r in runs)
    assert any(r["task"]["task_id"] == intro["task_id"] for r in runs)


def exercise(c, model, workspace, hold):
    targets = c.api("capabilities")["targets"]
    assert {"agent:default", "acp:fixture", "acp:host"}.issubset(targets)
    config = c.api("p/agistack.llm-router/configure", {
        "provider_id": "openai_compatible", "model": "scripted-sse", "activate": True,
        "base_url": f"http://127.0.0.1:{model.server_port}/v1",
    })
    assert config["ok"]
    assert c.api("capabilities")["models"] == [{
        "provider": "openai_compatible", "model": "scripted-sse",
        "name": "scripted-sse", "active": True,
    }]
    draft = c.api("suggest", {"description": "Review conversion rates"})
    assert draft["role"] == "Analyst" and draft["skills"] == ["Compare conversion rates"]
    assert not draft["preapproved"] and not draft["allow_network"]
    assert not c.api("snapshot")["bots"], "A suggestion persisted a Bot"
    reviewer = c.api("bots", {"name": "Verifier", "role": draft["role"], "introduce": True})
    peer = "bot:" + reviewer["id"]
    intro = c.wait("intro-" + reviewer["id"], peer, "completed")
    assert intro["control"] and intro["result"].startswith("I can check")
    bot = c.api("bots", {"name": "Coordinator", "targets": targets + [peer],
                         "timeout_seconds": hold + 45, "concurrency": 4})
    c.bot = "bot:" + bot["id"]

    exercise_sync(c, peer, intro)
    background = c.send(f"hold {hold}")
    c.wait(background, "acp:fixture", "running", progress="working")
    status = c.send("progress")
    progress = c.wait(status, c.bot, "completed")
    assert progress["result"] == "still working" and progress["control"]
    assert c.send("follow-up", background) == background
    messages = c.api("snapshot")["messages"]
    warning = next(m for m in messages if "cannot accept changes" in m["payload"]["text"])
    followup = next(m for m in messages if m["message_id"] == "msg-follow-up")
    assert warning["visible"] and warning["seq"] > followup["seq"]
    assert all(not m["visible"] for m in messages if m["type"] == "task.accepted")

    parent = c.send("multi")
    waiting = c.wait(parent, "acp:fixture", "waiting_approval")
    assert "Edit document" in waiting["approval_text"]
    parallel = c.send("parallel")
    assert c.wait(parallel, c.bot, "completed")["result"] == "independent result"
    assert "internal value" in c.wait(parent, "agent:default", "completed")["result"]
    assert "local-dev" in c.wait(parent, "acp:host", "completed")["result"]
    approve = {"task_id": waiting["task_id"], "action": "approve",
               "operation_id": "approve-1", "approval_id": waiting["approval_id"]}
    accepted = c.api("control", approve)
    assert c.api("control", approve) == accepted
    assert c.api("p/agistack.bot/operations/approve-1")["task_id"] == waiting["task_id"]
    assert c.wait(parent, c.bot, "completed")["result"] == "combined output"

    cancelled = c.send("cancel")
    c.wait(cancelled, "acp:fixture", "waiting_approval")
    c.api("control", {"task_id": cancelled, "action": "cancel"})
    c.wait(cancelled, "acp:fixture", "cancelled")
    c.wait(cancelled, c.bot, "cancelled")
    broken = c.send("disconnect")
    lost = c.wait(broken, "acp:fixture", "unknown")
    assert lost["failure"]["code"] == "OUTCOME_UNKNOWN"
    legacy = {"action": "resolve", "task_id": lost["task_id"], "text": "未执行"}
    c.api("control", legacy)
    still_unknown = c.wait(broken, "acp:fixture", "unknown")
    assert still_unknown["outcome"] == "uncertain"
    c.api("control", {"action": "stop_tracking", "task_id": lost["task_id"],
                      "expected_revision": still_unknown["revision"]})
    assert c.wait(broken, "acp:fixture", "unknown")["tracking_stopped"]
    assert (workspace / "cancel-observed").exists(), "ACP cancellation did not reach the child"
    assert model.calls.count(("multi", False)) == model.calls.count(("multi", True)) == 1
    assert model.calls.count(("internal", False)) == 1
    assert model.calls.count(("disconnect", False)) == 1
    print("Concurrent delivery, delegated approval, cancellation and disconnect passed", flush=True)

    c.api("plugins/agistack.agent-runtime/toggle", {"enabled": False, "cascade": True})
    assert "agent:default" not in c.api("capabilities")["targets"]
    assert c.wait(c.send("standalone"), c.bot, "completed")["result"] == "independent result"
    review = c.send("review tables")
    assert "2 percentage points" in c.wait(review, c.bot, "completed")["result"]
    child = c.wait(review, peer, "completed")
    exchange = [m for m in c.api("snapshot")["messages"] if m["task_id"] == child["task_id"]]
    assert [m["type"] for m in exchange] == ["task.delegate", "task.accepted", "task.result"]
    assert [m["visible"] for m in exchange] == [True, False, False]
    assert all(m["audience"] == "agent" for m in exchange)
    result = c.wait(background, c.bot, "completed", timeout=hold + 10)
    assert result["result"] == "follow-up acknowledged"
    print("Bot remained active with Agent disabled. Background request and follow-up verified.")
    exercise_routines(c)
    exercise_remount(c, workspace)


def exercise_remount(c, workspace):
    """The isolated Bot must survive a hot unload in the middle of an approval."""
    folder = workspace / "limited"
    folder.mkdir()
    bot = c.api("bots", {"name": "Writer", "tools": ["write"], "workspace": "limited"})
    c.bot = "bot:" + bot["id"]
    root = c.send("write fixture")
    before = c.wait(root, c.bot, "waiting_approval")
    approval = before["approval"]
    assert approval["target"] == c.bot and approval["kind"] == "tool"
    assert approval["workspace"] == "limited" and approval["tool"] == "write"
    assert json.loads(approval["arguments"])["path"] == "approval.txt"
    assert not (folder / "approval.txt").exists()
    c.api("plugins/agistack.bot/toggle", {"enabled": False, "cascade": True})
    try:
        c.api("snapshot")
    except urllib.error.HTTPError as err:
        assert err.code in (403, 404, 503), err.code
    else:
        raise AssertionError("Bot routes remained accessible after unloading")
    c.api("plugins/agistack.bot/toggle", {"enabled": True})
    assert "agent:default" not in c.api("capabilities")["targets"]
    assert root == c.send("write fixture")
    after = c.wait(root, c.bot, "waiting_approval")
    assert after["approval_id"] == before["approval_id"]
    assert after["approval"] == approval
    assert not (folder / "approval.txt").exists()
    c.api("control", {"task_id": root, "action": "approve", "approval_id": after["approval_id"]})
    assert c.wait(root, c.bot, "completed")["result"] == "received tool output"
    assert (folder / "approval.txt").read_text() == "checked"
    assert not (workspace / "approval.txt").exists()
    print("Bot remounted; same approval and receipt, scoped write with Agent disabled verified.")


def exercise_routines(c):
    """Run a scheduled request and a read-only report with the Agent plugin off."""
    prefix = "p/agistack.bot/routines/"
    when = time.gmtime(time.time() + 2)
    once = c.api(prefix + "save", {
        "conversation_id": c.bot, "name": "One check", "objective": "scheduled check",
        "enabled": True, "schedule": {
            "kind": "once", "date": time.strftime("%Y-%m-%d", when),
            "time": time.strftime("%H:%M:%S", when), "time_zone": "UTC",
        },
    })
    assert once["next_run_at"] and not once["exhausted"]
    report = c.api(prefix + "save", {
        "conversation_id": c.bot, "name": "Daily report", "report": True,
        "schedule": {"kind": "daily", "time": "09:00", "time_zone": "Asia/Shanghai"},
    })
    assert not report["enabled"] and report["next_run_at"] is None
    c.api(prefix + "control", {"id": report["id"], "version": report["version"], "action": "run"})
    for routine_id in (report["id"], once["id"]):
        deadline = time.monotonic() + 10
        while True:
            runs = [t for t in c.api("snapshot")["tasks"] if t.get("routine_id") == routine_id]
            if runs:
                break
            if time.monotonic() >= deadline:
                raise AssertionError("routine never fired")
            time.sleep(0.1)
        assert len(runs) == 1 and runs[0]["conversation_id"] == c.bot
        assert c.wait(runs[0]["task_id"], c.bot, "completed")["result"] == "independent result"
    saved = {r["id"]: r for r in c.api("routines")}
    assert saved[once["id"]]["exhausted"] and saved[once["id"]]["next_run_at"] is None
    assert not saved[report["id"]]["enabled"]
    print("Scheduled and manual delivery with Agent disabled verified.")


def main():
    if not __debug__:
        sys.exit("Run this integration test with Python assertions enabled.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=pathlib.Path, default=ROOT / "target/debug/agistack-host")
    parser.add_argument("--hold", type=int, default=30, help="background ACP turn duration in seconds")
    args = parser.parse_args()
    if not 3 <= args.hold <= 300:
        parser.error("--hold must be between 3 and 300")
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        model.calls = []
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(prefix="bot-http-") as directory:
                workspace = pathlib.Path(directory)
                with desktop_host(args.host.resolve(), workspace) as client:
                    exercise(client, model, workspace, args.hold)
        finally:
            model.shutdown()


if __name__ == "__main__":
    main()
