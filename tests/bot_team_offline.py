"""Run the group coordinator through a local Desktop Host with scripted peers.

Build agistack-host, then run python3 -B tests/bot_team_offline.py. No model
credentials, Cursor installation or external network access are required.
"""
import argparse
import http.server
import sys
import tempfile
import threading
import time
from pathlib import Path

from bot_acp_fixture import read, update, write
from bot_http import ROOT, Model, answer, desktop_host


QUESTION = "Require both reviews and announce the first result."
REVIEW = "Independent review found 14% and 16%."
EXTERNAL = "External review found 14% and 16%."
FINAL = "Confirmed by both parties."
PLAN = "I will request both reviews."


def fixture(scenario):
    """Cursor-compatible protocol fixture, launched only by the isolated Host."""
    init = read()
    assert init["method"] == "initialize"
    write(id=init["id"], result={"protocolVersion": 1, "authMethods": [{"id": "cursor_login"}]})
    session = read()
    assert session["method"] == "session/new"
    write(id=session["id"], result={"sessionId": "fixture"})
    prompt = read()
    assert prompt["method"] == "session/prompt"
    with Path("prompts").open("a") as log:
        log.write("prompt\n")
    if scenario == "slow":
        update("External review ")
    if scenario == "dns":
        update("\n\nError: w: [unavailable] getaddrinfo ENOTFOUND ")
    deadline = time.monotonic() + 15
    while not Path("release").exists():
        if time.monotonic() >= deadline:
            raise TimeoutError("test did not release the ACP fixture")
        time.sleep(0.02)
    if scenario == "dns":
        update("example.invalid")
    else:
        update(EXTERNAL.removeprefix("External review ") if scenario == "slow" else EXTERNAL)
    write(id=prompt["id"], result={"stopReason": "end_turn"})


def setup(client, model):
    client.api("plugins/agistack.agent-runtime/toggle", {"enabled": False, "cascade": True})
    assert "agent:default" not in client.api("capabilities")["targets"]
    assert client.api("p/agistack.llm-router/configure", {
        "provider_id": "openai_compatible", "model": "scripted-sse", "activate": True,
        "base_url": f"http://127.0.0.1:{model.server_port}/v1",
    })["ok"]
    config = {"provider": "openai_compatible", "model": "scripted-sse"}
    reviewer = client.api("bots", {**config, "name": "Reviewer"})
    host = client.api("bots", {**config, "name": "Host", "targets": ["acp:fixture"]})
    room = client.api("rooms", {"name": "Review", "host_id": host["id"],
                                "members": [host["id"], reviewer["id"]]})
    client.bot = "room:" + room["id"]
    return reviewer["id"], "bot:" + host["id"]


def check_reports(events, root, first, second, language):
    reports = [e for e in events if e["task_id"] == root and e["type"] == "task.progress"
               and e["visible"] and e["to"] == "user" and e["payload"]["text"] != PLAN]
    assert len(reports) == 1, ("missing or duplicate milestone", reports)
    report = reports[0]
    assert report["audience"] == "user"
    first_seq = next(e["seq"] for e in events if e["task_id"] == first["task_id"]
                     and e["type"] == "task.result")
    last_seq = next(e["seq"] for e in events if e["task_id"] == second["task_id"]
                    and e["type"] in ("task.result", "task.failed", "task.progress"))
    assert first_seq < report["seq"] < last_seq
    text = report["payload"]["text"]
    assert "Reviewer" in text and "acp:fixture" in text, text
    reviewer_first = text.index("Reviewer") < text.index("acp:fixture")
    assert reviewer_first == first["target"].startswith("bot:")
    assert REVIEW not in text and EXTERNAL not in text
    assert any("\u4e00" <= ch <= "\u9fff" for ch in text) == (language == "zh"), text
    return report["seq"]


def exercise(client, model, workspace, scenario):
    reviewer, host = setup(client, model)
    peer = "bot:" + reviewer
    language = "en" if scenario == "slow" else "zh"
    entered = threading.Event()
    release_reviewer = threading.Event()
    release_observer = threading.Event()
    slow = scenario == "slow"

    def decide(context):
        assert "example.invalid" not in str(context)
        if context["request"] == "check":
            if slow:
                assert release_reviewer.wait(15)
            return answer(REVIEW)
        assert context["request"] == QUESTION
        if context.get("observe"):
            if slow and not entered.is_set():
                entered.set()
                assert release_observer.wait(15)
                return {"action": "update", "text": "Stale update from ACP stream"}
            return {"action": "wait", "text": ""}
        if context["review"]:
            # Deliberately claim verification even when Cursor returned no answer.
            reviews = {entry["target"]: entry for entry in context["reviews"]}
            assert set(reviews) == {peer, "acp:fixture"}
            assert all(entry["required"] for entry in reviews.values())
            assert reviews[peer]["has_result"]
            assert REVIEW in reviews[peer]["evidence"]
            assert reviews["acp:fixture"]["has_result"] == (scenario != "dns")
            if scenario != "dns":
                assert EXTERNAL in reviews["acp:fixture"]["evidence"]
            return answer(FINAL)
        return {"action": "delegate", "text": PLAN, "report_first": language,
                "assignments": [{"target": t, "objective": "check", "required": True}
                                for t in (peer, "acp:fixture")]}

    model.decide = decide
    model.calls = []
    receipt = client.api("messages", {"message_id": "team", "text": QUESTION,
                                      "conversation_id": client.bot, "mentions": [reviewer]}, 202)
    root = receipt["task_id"]
    try:
        if slow:
            assert entered.wait(10), "ACP streaming progress never woke the coordinator"
        else:
            client.wait(root, peer, "completed")
        (workspace / "release").touch()
        if slow:
            # Both reviews commit while a superseded streaming observation is in flight.
            client.wait(root, "acp:fixture", "completed")
            release_reviewer.set()
            client.wait(root, peer, "completed")
    finally:
        release_reviewer.set()
        release_observer.set()

    if scenario == "dns":
        unresolved = client.wait(root, "acp:fixture", "unknown")
        assert "DNS" in unresolved["result"]
        client.wait(root, host, "waiting_children")
        assert not client.api("deliveries?conversation_id=" + client.bot)
        assert client.api("p/agistack.bot/operations/team")["status"] == "running"
        assert (QUESTION, True) not in model.calls
        client.api("control", {"action": "resolve", "task_id": unresolved["task_id"],
                               "outcome": "not_executed", "operation_id": "resolution",
                               "text": "The simulated provider confirms no work was performed."})
    parent = client.wait(root, host, "failed" if scenario == "dns" else "completed")
    snap = client.api("snapshot")
    jobs = [t for t in snap["tasks"] if t["root_task_id"] == root]
    tasks = {t["target"]: t for t in jobs}
    events = [e for e in snap["messages"] if e["root_task_id"] == root]
    assert len(jobs) == len(tasks) == 3
    assert tasks[peer]["state"] == "completed" and tasks[peer]["result"] == REVIEW
    assert (workspace / "prompts").read_text().splitlines() == ["prompt"]
    assert model.calls.count((QUESTION, False)) == model.calls.count(("check", False)) == 1
    assert [e["message_id"] for e in events if e["from"] == "user"] == ["team"]
    delegated = [e["to"] for e in events if e["type"] == "task.delegate"]
    assert sorted(delegated) == sorted([peer, "acp:fixture"])
    first, second = (("acp:fixture", peer) if slow else (peer, "acp:fixture"))
    report = check_reports(events, root, tasks[first], tasks[second], language)
    assert model.calls.count((QUESTION, True)) == 1
    results = [e for e in events if e["task_id"] == root and e["type"] == "task.result"]
    deliveries = client.api("deliveries?conversation_id=" + client.bot)
    status = client.api("p/agistack.bot/operations/team")["status"]
    if scenario == "dns":
        assert tasks["acp:fixture"]["state"] == status == "failed"
        assert parent["failure"]["code"] == "REQUIRED_REVIEW_MISSING"
        assert FINAL not in str(events)
        assert not results and not deliveries
        assert "example.invalid" not in str(events)
    else:
        assert tasks["acp:fixture"]["state"] == "completed"
        assert tasks["acp:fixture"]["result"] == EXTERNAL
        assert parent["state"] == status == "completed" and parent["result"] == FINAL
        assert len(results) == len(deliveries) == 1 and report < results[0]["seq"]
        assert deliveries[0]["message_id"] == results[0]["message_id"]
    print(scenario, "ACP", tasks["acp:fixture"]["state"], "root", parent["state"],
          "checkpoint", report, flush=True)


def main():
    if not __debug__:
        sys.exit("This test requires Python assertions.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, default=ROOT / "target/debug/agistack-host")
    parser.add_argument("--fixture", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.fixture:
        return fixture(args.fixture)
    script = str(Path(__file__).resolve())
    host = args.host.resolve()
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            for scenario in ("fast", "slow", "dns"):
                with tempfile.TemporaryDirectory(prefix="bot-team-offline-") as directory:
                    workspace = Path(directory)
                    endpoint = {"name": "fixture", "cwd": directory, "command": sys.executable,
                                "args": ["-uB", script, "--fixture", scenario],
                                "tenant_id": "default", "user_id": "local-owner"}
                    with desktop_host(host, workspace, acp_targets=[endpoint]) as client:
                        exercise(client, model, workspace, scenario)
        finally:
            model.shutdown()


if __name__ == "__main__":
    main()
