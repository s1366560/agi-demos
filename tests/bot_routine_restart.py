"""Black-box recovery of a one-shot Bot trigger across two real Host restarts."""
import argparse
import http.server
import pathlib
import tempfile
import threading
import time
import urllib.parse

from bot_http import Model, ROOT, desktop_host


def verify_one_delivery(client, routine_id, conversation_id, model):
    scheduled, = [r for r in client.api("routines") if r["id"] == routine_id]
    assert scheduled["exhausted"] and not scheduled["enabled"]
    assert scheduled["next_run_at"] is None and not scheduled["last_error"]
    snapshot = client.api("snapshot")
    task, = [t for t in snapshot["tasks"] if t.get("routine_id") == routine_id]
    assert task["conversation_id"] == conversation_id
    finished = client.wait(task["task_id"], conversation_id, "completed")
    assert finished["result"] == "independent result"
    delivered, = [
        row for row in client.api("snapshot")["messages"]
        if row["task_id"] == task["task_id"] and row["type"] == "task.result"
    ]
    assert delivered["visible"] and delivered["to"] == "user"
    assert delivered["conversation_id"] == conversation_id
    archive = "p/agistack.bot/runs?" + urllib.parse.urlencode({"routine_id": routine_id})
    run, = client.api(archive)
    assert run["task"] == finished and run["seq"] > 0
    assert not client.api(archive + "&before=" + str(run["seq"]))
    assert model.calls == [("Catch up once", False)], "the scheduled turn was replayed"
    return task["task_id"], delivered["message_id"], run["seq"]


def restart_test(host, workspace, model):
    with desktop_host(host, workspace) as client:
        configuration = client.api("p/agistack.llm-router/configure", {
            "provider_id": "openai_compatible", "model": "scripted-sse", "activate": True,
            "base_url": f"http://127.0.0.1:{model.server_port}/v1",
        })
        assert configuration["ok"]
        bot = client.api("bots", {"name": "Overnight review"})
        conversation = "bot:" + bot["id"]
        deadline = int(time.time()) + 5
        due = time.gmtime(deadline)
        saved = client.api("p/agistack.bot/routines/save", {
            "name": "One-shot recovery", "conversation_id": conversation,
            "objective": "Catch up once", "enabled": True,
            "schedule": {
                "kind": "once", "date": time.strftime("%Y-%m-%d", due),
                "time": time.strftime("%H:%M:%S", due), "time_zone": "UTC",
            },
        })
        assert saved["next_run_at"] == deadline * 1000
        assert not client.api("snapshot")["tasks"]
    assert time.time() < deadline, "the first Host failed to stop before the trigger"
    time.sleep(max(0, deadline - time.time()) + 0.25)
    assert not model.calls
    print("Initial Host exited before the deadline. The trigger elapsed while offline.", flush=True)
    with desktop_host(host, workspace) as client:
        # No API request may be needed for startup catch-up.
        until = time.monotonic() + 8
        while not model.calls and time.monotonic() < until:
            time.sleep(0.05)
        if not model.calls:
            states = [(j["state"], j["result"][:100]) for j in client.api("snapshot")["tasks"]]
            raise AssertionError(f"no autonomous scheduled call after restart, observed {states}")
        first = verify_one_delivery(client, saved["id"], conversation, model)
    print("First restart caught up once without any client request.", flush=True)
    with desktop_host(host, workspace) as client:
        time.sleep(1)
        second = verify_one_delivery(client, saved["id"], conversation, model)
        assert second == first, "the original task or result was replaced"
    print("Second restart kept the same task, same message and one model call.", flush=True)


def main():
    if not __debug__:
        raise RuntimeError("Assertions must be enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=pathlib.Path, default=ROOT / "target/debug/agistack-host")
    args = parser.parse_args()
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        model.calls = []
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(prefix="bot-routine-restart-") as directory:
                restart_test(args.host.resolve(), pathlib.Path(directory), model)
        finally:
            model.shutdown()


if __name__ == "__main__":
    main()
