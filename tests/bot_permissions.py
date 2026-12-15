"""Opt-in Bot permission tests with a temporary Host, scripted SSE and Docker.

Run python3 -B tests/bot_permissions.py after building agistack-host. Requires
the local ubuntu:24.04 image. No external credentials or services are used.
"""
import http.server
import json
from pathlib import Path
import sys
import tempfile
import threading
import urllib.error
import urllib.parse
import urllib.request

from bot_http import ROOT, Model, answer, desktop_host
from bot_writeback import configure, control

READ = {"read", "list", "glob", "grep"}
WRITE = {"write", "edit", "patch", "bash"}
ASK = "ask_before_action"
IMAGE = "ubuntu:24.04"


def tool(name, **arguments):
    return {"action": "tool", "tool": name, "arguments": arguments, "text": f"Run {name}."}


def write(path):
    return tool("write", path=path, content="checked\n")


def rejected(client, path, body):
    try:
        client.api(path, body)
    except urllib.error.HTTPError as error:
        assert error.code in (400, 403, 409, 422), (path, error.code)
    else:
        raise AssertionError(f"{path} unexpectedly accepted the request")


def sandbox(client):
    route = "plugins/agistack.tools-workspace/config"
    config = dict(client.api(route), backend="docker", sandbox_mode="workspace_write",
                  docker_image=IMAGE, allow_network=False)
    request = urllib.request.Request(client.url + route, json.dumps({"config": config}).encode(),
                                     headers=client.headers, method="PUT")
    with client.http.open(request, timeout=5) as response:
        assert response.status == 200
    assert client.api(route)["docker_image"] == IMAGE


def mcp_peer():
    """Local stdio test peer. It only returns constant text and never reads the workspace."""
    responses = {
        "initialize": {"capabilities": {"tools": {}}},
        "tools/list": {"tools": [{"name": "answer", "inputSchema": {"type": "object"}}]},
        "tools/call": {"content": [{"type": "text", "text": "MCP confirmation"}]},
    }
    for line in sys.stdin:
        request = json.loads(line)
        if "id" in request:
            print(json.dumps({"jsonrpc": "2.0", "id": request["id"],
                              "result": responses[request["method"]]}), flush=True)


class Script:
    def __init__(self, client):
        self.c = client
        self.steps = {}
        self.inputs = {}
        self.received = {}

    def decide(self, ctx):
        name = ctx["request"]
        self.inputs[name] = ctx
        # Earlier tool bodies may now be references. Keep the page actually
        # observed at each model step rather than expecting a full replay.
        for row in ctx["updates"]:
            if row.get("tool") and row.get("text") is not None:
                self.received.setdefault(name, {})[row["evidence_id"]] = row["text"]
        if any("re-read and reassess" in (update["text"] or "") for update in ctx["updates"]):
            return {"action": "fail", "text": "Conflict detected"}
        index = len(ctx["updates"])
        if index < len(self.steps[name]):
            return self.steps[name][index]
        return answer("done")

    def send(self, name, *steps):
        assert name not in self.steps
        self.steps[name] = steps
        return self.c.send(name)

    def completed(self, name, task_id):
        assert self.c.wait(task_id, self.c.bot, "completed")["result"] == "done"
        outputs = list(self.received.get(name, {}).values())
        assert len(outputs) == len(self.steps[name]), (name, outputs)
        return outputs

    def run(self, name, *steps):
        return self.completed(name, self.send(name, *steps))

    def pending(self, task_id, name):
        task = self.c.wait(task_id, self.c.bot, "waiting_approval")
        request = json.loads(task["approval_text"])
        assert request["tool"] == name and request["workspace"] == "first"
        assert request["network"] is False and task["approval_id"]
        return task

    def save(self, bot=None, *, confirm=False, **kwargs):
        path = "p/agistack.bot/bots?confirm_auto=true" if confirm else "bots"
        saved = self.c.api(path, {**(bot or {}), **kwargs})
        self.c.bot = "bot:" + saved["id"]
        return saved

    def revoked(self, task):
        self.c.wait(task["task_id"], self.c.bot, "cancelled")
        rejected(self.c, "control", {"action": "approve", "task_id": task["task_id"],
                                     "approval_id": task["approval_id"]})


def check_defaults(script, folder):
    bot = script.save(name="Conversation only", approval_mode=ASK)
    assert bot.get("approval_mode") == ASK and not bot["workspace"], bot.get("approval_mode")
    assert not bot["tools"] and not bot["preapproved"] and not bot["allow_network"]
    assert not bot["targets"] and not bot.get("acp_grants") and not bot.get("allow_public_links")
    script.run("no workspace")
    assert not script.inputs["no workspace"]["tools"]
    rejected(script.c, "bots", dict(bot, approval_mode="auto"))
    rejected(script.c, "bots", dict(bot, approval_mode="unknown"))
    rejected(script.c, "bots", dict(bot, workspace="not-a-directory"))
    rejected(script.c, "bots", dict(bot, workspace="../"))

    legacy = script.save(name="Custom", tools=["read", "write"], preapproved=["write"],
                         workspace="first")
    renamed = script.save(legacy, name="Renamed")
    assert not renamed.get("approval_mode")
    assert renamed["tools"] == ["read", "write"] and renamed["preapproved"] == ["write"]
    script.run("legacy writer", write("legacy"))
    assert (folder / "legacy").read_text() == "checked\n"
    assert {t["name"] for t in script.inputs["legacy writer"]["tools"]} == {"read", "write"}
    print("Unbound chat and partial legacy grants verified.")


def check_folder_policy(host):
    with tempfile.TemporaryDirectory(prefix="bot-folders-") as d:
        base = Path(d).resolve()
        startup = base / "startup"
        allowed = base / "允许的工作区 + 1"
        denied = base / "denied"
        denied.mkdir()
        startup.mkdir()
        allowed.mkdir()
        alias = base / "selection"
        alias.symlink_to(allowed, target_is_directory=True)
        browse = "p/agistack.bot/directories?system=1&path="
        def select(path):
            return browse + urllib.parse.quote(str(path), safe="")

        env = {"AGISTACK_ALLOWED_WORKSPACE_ROOTS": f"{startup}:{allowed}"}
        with desktop_host(host, startup, provider_env=env, acp_targets=[]) as c:
            caps = c.api("capabilities")
            assert caps["system_folders"] and caps["root"] == str(startup)
            folder = c.api(select(alias))
            assert folder["path"] == str(allowed) and not folder["parent"]
            bot = c.api("bots", {"name":"Independent", "workspace":folder["path"], "approval_mode":ASK})
            rejected(c, select(denied), None)
            rejected(c, "bots", dict(bot, workspace=str(denied)))
            rejected(c, "bots", dict(bot, workspace=str(alias)))
        # Restart with a restrictive per-user grant. The historical selection
        # is visible, but it no longer authorizes browsing or fresh grants.
        grants = [{"tenant_id":"default", "user_id":"local-owner", "root":str(startup)}]
        env = {"AGISTACK_BOT_WORKSPACES": json.dumps(grants)}
        with desktop_host(host, startup, provider_env=env, acp_targets=[]) as c:
            caps = c.api("capabilities")
            assert not caps["system_folders"] and caps["root"] == str(startup)
            old = next(b for b in c.api("snapshot")["bots"] if b["id"] == bot["id"])
            assert old["workspace"] == str(allowed)
            rejected(c, select(allowed), None)
            rejected(c, "bots", dict(old, approval_mode="auto"))
            assert not c.api("bots", dict(old, workspace=""))["workspace"]
        print("Verified host allowlist, canonical selection, restart and managed grants.")


def check_system_folder(script):
    # Two distinct siblings outside the startup root. Never trim a path into
    # another grant when the shell passes it to the Docker adapter.
    with tempfile.TemporaryDirectory(prefix="bot-external-") as d:
        selected = Path(d).resolve() / "Bot files "
        sibling = selected.with_name("Bot files")
        selected.mkdir()
        sibling.mkdir()
        script.save(name="External folder", workspace=str(selected), approval_mode="auto")
        script.run("system folder", write("source"), tool("bash", command="cat source > copy"))
        assert not (sibling / "copy").exists(), "Terminal used a different folder"
        assert (selected / "copy").read_text() == "checked\n"
        print("External folder with trailing space used by both files and Docker.")


def check_modes(script, folder):
    (folder / "example.txt").write_text("readable\n")
    calls = [tool("read", path="example.txt"), tool("list", path="."),
             tool("glob", pattern="*.txt"), tool("grep", pattern="readable")]
    for mode in ["read_only", ASK, "auto"]:
        # A v1 payload can contain obsolete grant lists alongside the new mode.
        stale = {"tools": ["bash"], "preapproved": ["bash"]} if mode != "auto" else {}
        bot = script.save(name=mode, workspace="first", approval_mode=mode, **stale)
        tools = READ if mode == "read_only" else READ | WRITE
        assert set(bot["tools"]) == tools and not bot["allow_network"]
        assert set(bot["preapproved"]) == (WRITE if mode == "auto" else set())
        name = f"{mode} reads"
        updates = script.run(name, *calls)
        assert "readable" in updates[0] and all("example.txt" in u for u in updates[1:])
        assert {t["name"] for t in script.inputs[name]["tools"]} == tools

        path = f"{mode}.txt"
        terminal = f"{mode}.out"
        actions = [
            (write(path), "checked\n"),
            (tool("edit", path=path, old_text="checked", new_text="edited"), "edited\n"),
            (tool("patch", path=path, unified_diff="@@ -1,1 +1,1 @@\n-edited\n+patched\n"), "patched\n"),
            (tool("bash", command=f"test ! -e /sys/class/net/eth0 && pwd > {terminal}"), "/workspace\n"),
        ]
        for action, expected in actions:
            kind = action["tool"]
            target = folder / (terminal if kind == "bash" else path)
            steps = [action]
            if kind in ("edit", "patch"):
                if mode == "read_only":
                    target.write_text("checked\n" if kind == "edit" else "edited\n")
                steps.insert(0, tool("read", path=path))
            before = target.read_bytes() if target.exists() else None
            name = f"{mode} {kind}"
            task_id = script.send(name, *steps)
            if mode == "read_only":
                # A model attempting an unadvertised tool cannot override the mode.
                script.c.wait(task_id, script.c.bot, "failed")
            elif mode == ASK:
                task = script.pending(task_id, kind)
            if mode != "auto":
                assert (target.read_bytes() if target.exists() else None) == before
                if mode == "read_only":
                    continue
                control(script.c, task, "approve")
            output = script.completed(name, task_id)[-1]
            assert target.read_text() == expected
            if kind == "bash":
                assert f"docker:{IMAGE}" in output
        print(f"{mode} verified for all eight local tools.")


def check_connections(script):
    c = script.c
    mcp = c.api("p/agistack.mcp/servers", {
        "name": "fixture", "transport": "stdio", "command": sys.executable,
        "args": ["-B", str(Path(__file__).resolve()), "--mcp-peer"],
    })
    assert mcp["tool_count"] == 1
    name = "mcp__fixture__answer"
    assert name in c.api("capabilities")["tools"]
    bot = script.save(name="External", workspace="first", approval_mode="auto")
    assert name not in bot["tools"]
    bot = script.save(bot, tools=[*bot["tools"], name], allow_public_links=True)
    assert name in bot["tools"] and name not in bot["preapproved"]
    task_id = script.send("external call", tool(name))
    ticket = script.pending(task_id, name)
    control(c, ticket, "approve")
    assert "MCP confirmation" in script.completed("external call", task_id)[-1]
    bot = script.save(bot, workspace="", approval_mode=ASK)
    assert bot["allow_public_links"] and bot["tools"] == [name] and not bot["preapproved"]
    script.run("connections only")
    assert [t["name"] for t in script.inputs["connections only"]["tools"]] == [name]
    print("MCP and public links remain independent of workspace automation.")


def check_transitions(script, folder, other):
    c = script.c
    bot = script.save(name="Transitions", workspace="first", approval_mode=ASK)
    old = script.send("old request", write("pending"))
    ticket = script.pending(old, "write")
    bot = script.save(bot, approval_mode="auto")
    script.run("new request", write("automatic"))
    assert (folder / "automatic").is_file() and not (folder / "pending").exists()
    assert ticket["approval_id"] == script.pending(old, "write")["approval_id"]
    control(c, ticket, "approve")
    script.completed("old request", old)
    assert (folder / "pending").is_file()

    bot = script.save(bot, approval_mode=ASK)
    ticket = script.pending(script.send("tighten", write("revoked")), "write")
    bot = script.save(bot, approval_mode="read_only")
    script.revoked(ticket)
    assert not (folder / "revoked").exists()
    bot = script.save(bot, approval_mode=ASK)
    ticket = script.pending(script.send("move", write("obsolete")), "write")
    rejected(c, "bots", dict(bot, workspace="second", approval_mode="auto"))
    bot = script.save(bot, workspace="second", approval_mode="auto", confirm=True)
    script.revoked(ticket)
    assert all(not (base / "obsolete").exists() for base in (folder, other))
    script.run("new directory", write("moved"))
    assert not (folder / "moved").exists() and (other / "moved").is_file()

    bot = script.save(bot, workspace="first", approval_mode=ASK)
    file = folder / "shared"
    file.write_text("original")
    task_id = script.send("stale version", tool("read", path="shared"), write("shared"))
    ticket = script.pending(task_id, "write")
    file.write_text("parallel")
    control(c, ticket, "approve")
    assert c.wait(task_id, c.bot, "failed")["result"] == "Conflict detected"
    assert file.read_text() == "parallel"

    bot = script.save(bot, approval_mode="auto")
    folder.rename(folder.with_name("previous"))
    folder.mkdir()
    # A cosmetic save must not silently repin an existing automatic grant.
    script.save(bot, name="Renamed after replacement")
    ticket = script.pending(script.send("replaced directory", write("replacement")), "write")
    assert not (folder / "replacement").exists()
    control(c, ticket, "deny")
    c.wait(ticket["task_id"], c.bot, "completed")
    assert not (folder / "replacement").exists()
    print("In-flight snapshots, revocation, folder reauthorization and stale file versions verified.")


def main():
    if not __debug__:
        raise SystemExit("Run with Python assertions enabled.")
    host = ROOT / "target/debug/agistack-host"
    check_folder_policy(host)
    with tempfile.TemporaryDirectory(prefix="bot-permissions-") as d:
        root = Path(d).resolve()
        first, second = root / "first", root / "second"
        first.mkdir()
        second.mkdir()
        with desktop_host(host, root, acp_targets=[]) as c, \
                http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
            script = Script(c)
            server.calls, server.decide = [], script.decide
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                configure(c, server.server_port)
                sandbox(c)
                check_defaults(script, first)
                check_system_folder(script)
                check_modes(script, first)
                check_connections(script)
                check_transitions(script, first, second)
            finally:
                server.shutdown()


if __name__ == "__main__":
    if sys.argv[1:] == ["--mcp-peer"]:
        mcp_peer()
    else:
        main()
