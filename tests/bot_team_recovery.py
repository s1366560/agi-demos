"""Optional live team checks. Drop a client response, never repeat execution."""
import json
import sqlite3
import time
import urllib.request
from contextlib import closing

from bot_http import Client

BASE = "p/agistack.bot/"


def reconnect(client):
    fresh = Client(client.url.removesuffix("/api/v1/"), client.headers["X-Agistack-IPC-Secret"])
    fresh.bot = client.bot
    return fresh


def operation(client, body):
    receipt = client.api(BASE + "operations/" + body["message_id"])
    assert receipt["operation_id"] == receipt["message_id"] == body["message_id"]
    assert receipt["session_id"] == body["conversation_id"]
    assert receipt["task_id"] and receipt["request_id"]
    return receipt


def lose_ack(client, body):
    # Close after the 202 headers. Do not read or reuse any server-generated IDs.
    request = urllib.request.Request(client.url + BASE + "messages", data=json.dumps(body).encode(),
                                     headers=client.headers, method="POST")
    start = time.monotonic()
    with client.http.open(request, timeout=10) as response:
        assert response.status == 202
    ack = time.monotonic() - start
    client = reconnect(client)
    receipt = operation(client, body)
    print(f"Discarded 202 body at {ack * 1000:.1f}ms, recovered by ID at "
          f"{(time.monotonic() - start) * 1000:.1f}ms", receipt["status"], flush=True)
    return client, receipt


def resume_events(client, body, root, cursor):
    # The client stops observing. The Host and paid providers remain untouched.
    time.sleep(8)
    client = reconnect(client)
    receipt = operation(client, body)
    assert receipt["task_id"] == root
    delta = client.api(BASE + "events?after=" + str(cursor))
    caught = [e["seq"] for e in delta["messages"] if e["root_task_id"] == root]
    assert caught == sorted(set(caught)) and all(seq > cursor for seq in caught)
    print("Resumed after 8s", receipt["status"], "recovered event sequences", caught, flush=True)
    return client, (cursor, delta["revision"], caught)


def final_answer(actions):
    # Optional post-delivery history bookkeeping can follow the decision.
    # Never search backwards past a newer failure or unverified answer.
    if actions and actions[-1].get("action") in ("summary_skipped", "summary_saved"):
        actions = actions[:-1]
    assert actions and actions[-1].get("action") == "answer", "Missing final answer decision"
    last = actions[-1]
    assert last.get("checked") is True and last.get("verification_present") is True
    assert last.get("observe") is False
    return last


def verify_recovery(client, db, body, receipt, snap, catch_up):
    root = receipt["task_id"]
    tasks = {t["task_id"]: t for t in snap["tasks"] if t["root_task_id"] == root}
    events = sorted((e for e in snap["messages"] if e["root_task_id"] == root),
                    key=lambda e: e["seq"])
    final = operation(client, body)
    print("Final operation", final["status"], "task states",
          [(t["state"], t["tokens"], (t.get("failure") or {}).get("code")) for t in tasks.values()])
    start = events[0]["created_at"]
    progress = []
    children = []
    for e in events:
        label = "host" if e["task_id"] == root else (
            "cursor" if tasks[e["task_id"]]["target"] == "acp:cursor" else "reviewer")
        kind = e["type"]
        if kind == "task.progress":
            if not (label == "host" and e.get("visible") and e.get("audience") == "user"
                    and e["to"] == "user"):
                continue
            progress.append(e["seq"])
        if kind == "task.result" and label != "host":
            children.append(e["seq"])
        print(f"seq {e['seq']} +{(e['created_at']-start)/1000:.3f}s {label} {kind}", flush=True)

    # Read only this disposable Host's audit metadata. No prompts or credentials.
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as con:
        audits = con.execute("""
            SELECT item, json_extract(body, '$.audit'), json_extract(body, '$.config.provider'),
                   json_extract(body, '$.config.model') FROM plugin_journal_entries
            WHERE tenant='default' AND owner='local-owner' AND plugin_id='agistack.bot'
              AND category='closed' ORDER BY seq""").fetchall()
        acp = con.execute("""
            SELECT item, json_extract(body,'$.stage'), json_extract(body,'$.session'),
                   json_extract(body,'$.receipt.status') FROM plugin_journal_entries
            WHERE tenant='default' AND owner='local-owner' AND plugin_id='agistack.bot-acp'
              AND category='delegation' ORDER BY seq""").fetchall()
    closed = {entry[0]: entry[1:] for entry in audits if entry[0] in tasks}
    actions = json.loads(closed[root][0]) if root in closed else []
    print("Coordinator audit", [(a.get("action"), a.get("observe"), a.get("checked"),
                             a.get("usage")) for a in actions if a.get("action")])
    print("ACP stages", [(row[1], row[3]) for row in acp], flush=True)
    assert final["task_id"] == root and final["request_id"] == receipt["request_id"]
    assert len([e for e in events if e["from"] == "user"]) == 1
    assert events[0]["message_id"] == body["message_id"]
    if catch_up is not None:
        before, after, received = catch_up
        assert received == [e["seq"] for e in events if before < e["seq"] <= after]
    deliveries = client.api(BASE + "deliveries?conversation_id=" + client.bot)
    external = next((t for t in tasks.values() if t["target"] == "acp:cursor"), None)
    if external and external["state"] in ("failed", "unknown"):
        assert final["status"] != "completed" and not deliveries, "False delivery after Cursor error"
        assert not any(e["type"] == "task.result" and e["task_id"] in (root, external["task_id"])
                       for e in events), "False result after Cursor error"
        assert len({r[0] for r in acp}) == 1 and sum(r[1] == "reserved" for r in acp) == 1
        if external["state"] == "unknown":
            assert tasks[root]["state"] == "waiting_children"
        print("No false completion. Cursor", external["state"], "parent", tasks[root]["state"],
              "deliveries", len(deliveries), flush=True)
        raise AssertionError("Cursor review unavailable. Do not replay.")
    assert final["status"] == "completed", "No confirmed completion. Do not replay."
    assert len(tasks) == 3 and len(children) == 2
    assert all(t["parent_task_id"] == root for k, t in tasks.items() if k != root)
    assert all(e["delegation_id"] == e["task_id"] for e in events if e["task_id"] != root)
    assert len({e["message_id"] for e in events}) == len(events)
    delegates = [e["seq"] for e in events if e["type"] == "task.delegate"]
    assert len(delegates) == 2 and max(delegates) < min(children)
    assert len(acp) == 3 and [r[1] for r in acp] == ["reserved", "session", "finished"]
    assert len({r[0] for r in acp}) == 1 and acp[1][2] and acp[1][2] == acp[2][2]
    assert acp[-1][3] == "completed"
    assert catch_up is not None
    results = [e for e in events if e["type"] == "task.result" and e["task_id"] == root]
    assert len(results) == 1 and results[0]["seq"] > max(children)
    reviewer, = (key for key, task in tasks.items()
                 if key != root and task["target"].startswith("bot:"))
    assert all(closed[key][1:] == ("deepseek", "deepseek-flash") for key in (root, reviewer))
    final_answer(json.loads(closed[reviewer][0]))
    assert sum(a.get("action") == "delegate" for a in actions) == 1
    last = final_answer(actions)
    assert last["at"] >= max(e["created_at"] for e in events if e["seq"] in children)
    assert len(deliveries) == 1 and deliveries[0]["message_id"] == results[0]["message_id"]
    assert deliveries[0]["payload"]["text"] == tasks[root]["result"]
    print("Confirmed single delivery after both results and structured host review", flush=True)
    issues = []
    if not received:
        issues.append("No missed events during the observation pause. Catch-up not exercised")
    if not any(s < min(delegates) for s in progress):
        issues.append("No initial plan")
    plans = [a for a in actions if a.get("action") == "review_plan"]
    reports = [a for a in actions if a.get("action") == "first_report"]
    if len(plans) != 1 or len(reports) != 1:
        issues.append("No unique audited first-receipt report")
    else:
        plan, report = plans[0], reports[0]
        first, second = (e["task_id"] for e in events if e["seq"] in children)
        assert {a["task_id"]: a["target"] for a in plan["assignments"] if a["required"]} == {
            key: task["target"] for key, task in tasks.items() if key != root
        }
        assert plan["report_first"] == "zh" and report["state"] == "completed"
        assert report["child"] == first and report["pending"] == [second]
        assert min(children) < report["seq"] < max(children) and report["seq"] in progress
        milestone = next(e["payload"]["text"] for e in events if e["seq"] == report["seq"])
        assert "独立复核" in milestone and "acp:cursor" in milestone
        print("Audited first receipt and pending reviewer at seq", report["seq"], flush=True)
    return issues
