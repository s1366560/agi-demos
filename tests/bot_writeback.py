"""Opt-in real Docker + Host test. Uses a scripted model and synthetic text only."""
import http.server
from pathlib import Path
import tempfile
import threading
import time

from bot_http import PEER, ROOT, Model, answer, desktop_host

AGENT = "acp:fixture"


def decide(ctx):
    if ctx.get("observe"):
        return {"action": "wait", "text": ""}
    name = ctx["request"]
    updates = str(ctx["updates"])
    if name.startswith("writer"):
        if "re-read" in updates:
            return {"action": "fail", "text": "Conflict detected; review required"}
        if any(row.get("tool") == "write" for row in ctx["updates"]):
            return answer("applied")
        if any(row.get("tool") == "read" for row in ctx["updates"]):
            return {"action": "tool", "text": "Propose edit", "tool": "write",
                    "arguments": {"path": "document", "content": name}}
        return {"action": "tool", "text": "Check the file", "tool": "read",
                "arguments": {"path": "document"}}
    if ctx["review"]:
        return answer("reviewed")
    fields = {"excerpts": [name]} if ctx.get("restricted_sharing") else {"objective": name}
    return {"action": "delegate", "text": "Check in a container.",
            "assignments": [{"target": AGENT, **fields}]}


def control(c, job, action):
    c.api("control", {"task_id": job["task_id"], "approval_id": job["approval_id"], "action": action})


def configure(c, port):
    c.api("p/agistack.llm-router/configure", {
        "provider_id": "openai_compatible", "model": "scripted-sse", "activate": True,
        "base_url": f"http://127.0.0.1:{port}/v1",
    })
    c.api("plugins/agistack.agent-runtime/toggle", {"enabled": False, "cascade": True})


def body(c, name):
    grant = next(e for e in c.api("capabilities")["endpoints"] if e["target"] == AGENT)
    assert grant["available"] and grant["workspace"] == "changes" and not grant["allow_network"]
    return c.api("bots", {"name": name, "targets": [AGENT], "workspace": "limited",
                          "tools": ["read", "list", "write"], "acp_grants": [grant]})


def proposed(c, root, path, timeout=15):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        task = c.wait(root, AGENT, "waiting_approval")
        changes = task.get("changes", [])
        if next((x["path"] for x in changes if x["status"] == "pending"), None) == path:
            return task
        time.sleep(0.05)
    raise AssertionError("Proposal missing")


def test_proposals(c, folder):
    first, second = folder / "document", folder / "new"
    for name in ["accept", "race", "reject", "cancel proposal"]:
        first.write_text("original")
        second.unlink(missing_ok=True)
        root = c.send(name)
        request = c.wait(root, AGENT, "waiting_approval")
        assert not request.get("changes")
        control(c, request, "approve")
        task = proposed(c, root, "document")
        assert first.read_text() == "original" and not second.exists()
        assert task["changes"][0]["before"] == "original"
        if name == "cancel proposal":
            control(c, task, "cancel")
            c.wait(root, AGENT, "cancelled")
            assert first.read_text() == "original" and not second.exists()
            continue
        if name == "race":
            first.write_text("someone else")
        control(c, task, "deny" if name == "reject" else "approve")
        task2 = proposed(c, root, "new")
        assert task2["approval_id"] != task["approval_id"] and not second.exists()
        control(c, task2, "approve")
        done = c.wait(root, AGENT, "completed" if name == "accept" else "failed")
        assert [f["status"] for f in done["changes"]] == [
            {"accept": "applied", "race": "conflict", "reject": "rejected"}[name], "applied"]
        assert second.read_text() == "new file"
        assert first.read_text() == {"accept": "updated", "race": "someone else", "reject": "original"}[name]
        print("Docker writeback verified", name)


def test_selection(c, folder):
    document, source, new = folder / "document", folder / "source.rs", folder / "new"
    document.write_text("original")
    source.write_text("selected source")
    new.unlink(missing_ok=True)
    for i in range(255):
        (folder / f"private-{i}").write_text("unselected")
    assert len(list(folder.iterdir())) == 257
    prefix = "p/agistack.bot/acp/"
    bot = c.bot.removeprefix("bot:")
    assert "source.rs" in c.api(prefix + "files?bot_id=" + bot)
    whole = c.wait(c.send("oversized"), AGENT, "failed")
    assert whole["failure"]["code"] == "ACP_SNAPSHOT_REJECTED"
    assert whole["failure"]["effect"] == "none"

    request = {"bot_id": bot, "target": AGENT, "paths": ["document", "source.rs"],
               "editable": ["document"], "create": ["new"]}
    def preview():
        result = c.api(prefix + "preview", request)
        assert [f["path"] for f in result["files"]] == request["paths"]
        assert all("content" not in f for f in result["files"])
        assert not result["allow_network"]
        return result

    def submit(text, scope):
        message = {"message_id": "msg-" + text, "text": text, "conversation_id": c.bot,
                   "acp_selection": scope}
        receipt = c.api(prefix + "messages", message, expected=202)
        assert receipt == c.api(prefix + "messages", message, expected=202)
        return receipt["task_id"]

    stale = preview()
    source.write_text("changed")
    failure = c.wait(submit("selected stale", stale), AGENT, "failed")["failure"]
    assert failure["code"] == "ACP_SELECTION_CHANGED" and failure["effect"] == "none"
    source.write_text("selected source")
    scoped = submit("selected files", preview())
    control(c, c.wait(scoped, AGENT, "waiting_approval"), "approve")
    control(c, proposed(c, scoped, "document"), "approve")
    control(c, proposed(c, scoped, "new"), "deny")
    done = c.wait(scoped, AGENT, "failed")
    assert [row["status"] for row in done["changes"]] == ["applied", "rejected"]
    assert document.read_text() == "updated" and not new.exists()
    assert (folder / "private-1").read_text() == "unselected"
    print("Docker selection verified: 257 files, two shared, stale version blocked, second change denied")


def run(port, root):
    host = ROOT / "target/debug/agistack-host"
    folder = root / "limited"
    folder.mkdir()
    script = PEER.read_text().replace('        update("second")', '''
        if request.startswith("selected"):
            assert sorted(p.name for p in pathlib.Path(".").iterdir()) == ["document", "source.rs"]
            assert pathlib.Path("source.rs").read_text() == "selected source"
        assert pathlib.Path("document").read_text() == "original"
        pathlib.Path("document").write_text("updated")
        pathlib.Path("new").write_text("new file")
        update("second")''')
    endpoint = {"name": "fixture", "transport": "docker_stdio", "image": "python:3.12-alpine",
                "workspace": "changes", "command": "/usr/local/bin/python3", "args": ["-u", "-c", script],
                "tenant_id": "default", "user_id": "local-owner"}
    with desktop_host(host, root, acp_targets=[endpoint]) as c:
        configure(c, port)
        c.bot = "bot:" + body(c, "Coordinator")["id"]
        test_proposals(c, folder)
        test_selection(c, folder)
        (folder / "document").write_text("common baseline")
        first_bot = c.bot
        first = c.send("writer A")
        approval = c.wait(first, first_bot, "waiting_approval")
        c.bot = "bot:" + body(c, "Second")["id"]
        second = c.send("writer B")
        control(c, c.wait(second, c.bot, "waiting_approval"), "approve")
        c.wait(second, c.bot, "completed")
        assert (folder / "document").read_text() == "writer B"
    with desktop_host(host, root, acp_targets=[endpoint]) as c:
        configure(c, port)
        assert approval["approval_id"] == c.wait(first, first_bot, "waiting_approval")["approval_id"]
        control(c, approval, "approve")
        stale = c.wait(first, first_bot, "failed")
        assert stale["result"].startswith("Conflict detected"), stale["result"][:80]
        assert (folder / "document").read_text() == "writer B"
        print("Parallel writers, restart, stale approval and re-evaluation verified")


if __name__ == "__main__":
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        server.calls, server.decide = [], decide
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(prefix="bot-cas-") as path:
                run(server.server_port, Path(path).resolve())
        finally:
            server.shutdown()
