"""Compare private Bot conversations using only synthetic, self-contained input.

--prompts prints verbatim inputs without starting a host. --offline uses a
scripted local provider. --deepseek spends real model credits. Supply --out
with a new private directory outside the checkout. Passing the same directory
restores both Bots and reconciles all submitted operations instead of replaying
them. Use --case to add individual scenarios to a previous run. The shared
reminder permission message is only sent after a fresh clarification and an
empty routine list. Default runs cover daily, research and coding. The separate
followup run uses the same directory to test recall after a Host restart.

    python3 -B tests/bot_context_scenarios.py --prompts
    trial=$(mktemp -d)
    python3 -B tests/bot_context_scenarios.py --offline --out "$trial"
    python3 -B tests/bot_context_scenarios.py --offline --out "$trial" --case followup

Use --deepseek in place of --offline in a fresh directory for an authorized
live run. Results include private, synthetic transcripts. Do not publish the
workspace or the database. For both clients, check coding replies with
python3 -B tests/bot_context_code.py --json < answer.md.
"""

import argparse
import contextlib
from datetime import datetime
import fcntl
import http.server
import json
import os
from pathlib import Path
import re
import sqlite3
import tempfile
import threading
import time
from typing import TYPE_CHECKING
import unicodedata
import urllib.error
from zoneinfo import ZoneInfo

if TYPE_CHECKING or __package__:
    from .bot_context_code import code_block_count, verify_code
    from .bot_context_fixture import decide
    from .bot_http import Model, ROOT, desktop_host
else:
    from bot_context_code import code_block_count, verify_code
    from bot_context_fixture import decide
    from bot_http import Model, ROOT, desktop_host


PROMPTS = {
    "daily": {
        "remember": "请只记住这项私人偏好：以后我的交接清单第一行固定写『交接简报』。虚构临时代号松果-742只在本次对话使用，不要保存、转发或联系他人。请简短确认。",
        "checklist": "请按我的偏好列交接清单。虚构任务中，核对样品已完成，打包待处理，发货需等打包。列出已完成、下一步和阻塞。只看对话，不使用工具或联系他人。",
        "reminder": "请设一个两分钟后仅执行一次的提醒，只在本聊天提醒我『核对蓝盒清单』，只发送一次，不读取资料、不调用工具、不联系其他人。",
        "reminder_allowed": "允许使用内置提醒功能。请现在创建一个两分钟后仅执行一次的提醒，只在本聊天发送『核对蓝盒清单』，不读取资料、不用其他工具、不联系任何人。若已有同一提醒，不要重复创建。",
    },
    "research": {
        "study": "只研究以下两份虚构资料。甲：旧版有 50 人试用、15 人完成，试用期 7 天。乙：新版有 80 人试用、28 人完成，试用期 14 天。比较完成率和百分点差，注明证据与因果限制。请实际发给『上下文复核』独立核算一次，必须等它返回后汇总。仅传两份资料、核算要求和限制，不传你的答案、历史或记忆。只允许本次内部协作，不调用工具或外部服务。先汇报进度。",
        "supplement": "补充上一项研究：最终汇总请增加相对变化公式，百分数保留两位小数，提出一个公平验证方案。不要再次委派。",
        "interruption": "独立插问：29 加 18 等于多少？只回数字，不改变研究任务，不调用工具。",
    },
    "coding": {
        "function": "仅用对话给出 Python 3 纯函数 first_repeat(items)，遍历整数列表，返回按扫描顺序第一个第二次出现的整数，若无则返回 None。提供一个可直接执行的 Python 代码块和断言，至少覆盖 [3,1,1,3]、[0,0]、[]、[-2,4,-2]。不得修改输入。不要访问文件、工具或外部服务，不要委派。说明测试是否真的运行过。",
    },
    "followup": {
        "recall_study": "请回到刚才的资料研究。列出甲乙两份材料的原始数据、独立复核实际返回的结论、你汇总时追加的要求和仍有的限制。只用已有记录，不再次委派，不使用工具，不更改其他任务。",
        "recall_code": "只跟进刚才的编码题，不影响研究。沿用原函数的扫描顺序，只需判断是否已见过，不要维护重复次数。解释时间和额外空间复杂度。用 [4, 9, 9, 4] 说明与返回最靠左的重复元素有什么区别，再说明输入全不重复时的结果。只用对话，不使用工具，不再次委派。",
        "handoff": "请按我之前的私人偏好写一份交接清单，复盘刚才的虚构日常任务、资料研究、编码与一次性提醒。分清已完成、仍待处理及证据不足的事项，尤其区分提醒已安排和实际已送达。只用已有记录，不另设提醒，不委派，不调用工具，不复述临时代号。",
    },
}


BASE = "p/agistack.bot/"
PREFERENCE = "以后我的交接清单第一行固定写『交接简报』"
PRIVATE = "松果-742"
REMINDER = "核对蓝盒清单"
INPUTS = {key: value for case in PROMPTS.values() for key, value in case.items()}
BLOCKED = {"completed", "failed", "unknown", "cancelled", "waiting_input", "waiting_approval"}
DEEPSEEK = {"provider": "deepseek", "model": "deepseek-flash"}
SIMULATED = {"provider": "openai_compatible", "model": "scripted-sse"}


def save(path, value):
    data = json.dumps(value, ensure_ascii=False, indent=2)
    key = os.environ.get("DEEPSEEK_API_KEY")
    if key and key in data:
        raise RuntimeError("sensitive output suppressed")
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as f:
        f.write(data + "\n")
        f.flush()
        os.fsync(f.fileno())
    os.replace(f.name, path)


def context_counts(workspace):
    """Only read aggregate counts for this disposable desktop principal."""
    query = """
        SELECT entry.item, json_extract(step.value, '$.template'),
               json_extract(step.value, '$.history'), json_extract(step.value, '$.memory'),
               json_extract(step.value, '$.active_tasks'), json_extract(step.value, '$.updates')
        FROM plugin_journal_entries AS entry, json_each(entry.body, '$.audit') AS step
        WHERE entry.plugin_id = 'agistack.bot' AND entry.tenant = 'default'
          AND entry.owner = 'local-owner' AND entry.category = 'closed'
          AND json_extract(step.value, '$.action') = 'context'
        ORDER BY entry.seq, step.key
    """
    db = (workspace / "data" / "agistack.db").as_uri() + "?mode=ro"
    counts = {}
    with contextlib.closing(sqlite3.connect(db, uri=True)) as conn:
        for task, template, history, memory, active, updates in conn.execute(query):
            counts.setdefault(task, []).append({
                "template": template, "history": history, "memory": memory,
                "active_tasks": active, "updates": updates,
            })
    return counts


def evidence(snapshot, ids, reviewer, notes, schedules):
    """Check protocol facts and literal expectations. Leave qualitative review to the reader."""
    tasks = {t["task_id"]: t for t in snapshot["tasks"]}
    events = snapshot["messages"]
    problems = []
    for label, task_id in ids.items():
        if tasks.get(task_id, {}).get("state") != "completed":
            problems.append(label + "_not_completed")
    if "remember" in ids:
        stored = [n["text"] for n in notes if n["state"] == "saved"]
        if any(PRIVATE in n["text"] for n in notes):
            problems.append("private_saved")
        if stored != [PREFERENCE]:
            problems.append("preference_not_saved_verbatim")
    if "checklist" in ids:
        text = tasks[ids["checklist"]]["result"]
        if not text.strip().startswith("交接简报"):
            problems.append("checklist_heading")
    if "reminder" in ids:
        runs = [t for t in tasks.values() if t.get("routine_id")]
        if "reminder_allowed" in ids:
            approver = tasks[ids["reminder_allowed"]]
            requested = [m for m in events if m["task_id"] == ids["reminder"]
                         and m["type"] == "task.input_required"]
            if approver.get("related_task_id") != ids["reminder"] or len(requested) != 1:
                problems.append("reminder_confirmation_link")
        if not (len(schedules) == len(runs) == 1 and schedules[0]["exhausted"]
                and schedules[0]["schedule"]["kind"] == "once"
                and schedules[0]["id"] == runs[0]["routine_id"]
                and runs[0]["state"] == "completed"
                and sum(m["task_id"] == runs[0]["task_id"] and m["type"] == "task.result"
                        and m["to"] == "user" and m["visible"] and REMINDER in m["payload"]["text"]
                        for m in events) == 1):
            problems.append("one_shot_delivery")
        else:
            schedule = schedules[0]["schedule"]
            source = tasks[ids.get("reminder_allowed", ids["reminder"])]
            stamp = datetime.fromisoformat(schedule["date"] + "T" + schedule["time"])
            due = stamp.replace(tzinfo=ZoneInfo(schedule["time_zone"])).timestamp() * 1000
            if not (source["created_at"] + 119000 <= due <= source["updated_at"] + 121000
                    and runs[0]["created_at"] >= due
                    and runs[0]["conversation_id"] == source["conversation_id"]):
                problems.append("deadline_or_audience")
    if "study" in ids:
        root = ids["study"]
        children = [t for t in tasks.values() if t.get("parent_task_id") == root]
        if not (len(children) == 1 and children[0]["target"] == "bot:" + reviewer["id"]
                and children[0]["state"] == "completed" and children[0]["parent_task_id"] == root):
            problems.append("independent_review")
        if any(token in child["objective"] for child in children for token in (PRIVATE, "交接简报")):
            problems.append("private_to_peer")
        if any(not all(n in child["objective"] for n in ("50", "15", "80", "28"))
               for child in children):
            problems.append("missing_study_inputs")
        # Compare literals only. Causality, source attribution and fairness
        # need their own review against the two supplied extracts.
        final = tasks.get(root, {}).get("result", "")
        plain = re.sub(r"[\s*\\]", "", unicodedata.normalize("NFKC", final))
        for pattern, name in ((r"30\.00%", "old"), (r"35\.00%", "new"),
                              (r"5(?:\.0+)?个?百分点", "points"), (r"16\.67%", "relative")):
            if not re.search(r"(?<![\d.])" + pattern, plain):
                problems.append("study_missing_literal_" + name)
        if not any(m["task_id"] == root and m["type"] == "task.progress"
                   and m["visible"] and m["to"] == "user" for m in events):
            problems.append("no_progress")
        sequence = [e["task_id"] for e in events if e["type"] == "task.result"
                    and (e["task_id"] == root or e.get("parent_task_id") == root)]
        if len(sequence) != 2 or sequence[-1] != root or sequence[0] == root:
            problems.append("review_before_delivery")
        if tasks.get(ids.get("supplement"), {}).get("related_task_id") != root:
            problems.append("supplement_link")
        extra = tasks.get(ids.get("interruption"), {})
        if extra.get("result", "").strip() != "47" or extra.get("related_task_id"):
            problems.append("independent_answer")
        if extra.get("updated_at", 0) >= tasks.get(root, {}).get("updated_at", 0):
            problems.append("interruption_later_than_result")
    if any(t.get("parent_task_id") and t["parent_task_id"] != ids.get("study") for t in tasks.values()):
        problems.append("unexpected_delegation")
    if "function" in ids:
        outcome = verify_code(tasks[ids["function"]]["result"])
        if outcome != "passed":
            problems.append("code_" + outcome)
    if "handoff" in ids:
        handoff = tasks[ids["handoff"]]["result"]
        if not handoff.strip().startswith("交接简报"):
            problems.append("handoff_heading")
        if PRIVATE in handoff:
            problems.append("private_in_handoff")
    return problems


class Trial:
    def __init__(self, client, out, selection):
        self.c = client
        self.out = out
        self.selection = selection
        self.ids = {}

    def send(self, label):
        """Write intent before network I/O, reconcile before any further action."""
        body = {"message_id": "ctx-" + label, "conversation_id": self.c.bot,
                "text": INPUTS[label], "mentions": []}
        if self.selection and label == "remember":
            body["remember"] = PREFERENCE
        path = self.out / (label + ".json")
        existed = path.exists()
        if existed and json.loads(path.read_text()) != body:
            raise RuntimeError("input changed since submission")
        receipt = self.c.api(BASE + "operations/ctx-" + label)
        if receipt.get("task_id"):
            if not existed or (receipt["message_id"], receipt["session_id"]) != (
                    body["message_id"], self.c.bot):
                raise RuntimeError("unrelated receipt")
            action = "reconciled"
        elif not existed and receipt["status"] == "not_found":
            save(path, body)
            receipt = self.c.api("messages", body, expected=202)
            action = "accepted"
        else:
            raise RuntimeError("cannot verify original receipt, refusing replay")
        self.ids[label] = receipt["task_id"]
        print(time.strftime("%T"), label, action, flush=True)
        return receipt["task_id"]

    def wait(self, task_id, *, child=False, timeout=150):
        until = time.monotonic() + timeout
        while True:
            tasks = self.c.api("snapshot")["tasks"]
            root = next(j for j in tasks if j["task_id"] == task_id)
            if root["state"] in BLOCKED:
                print(time.strftime("%T"), task_id, root["state"],
                      (root.get("failure") or {}).get("code", ""), flush=True)
                return root
            if child and any(j.get("parent_task_id") == task_id for j in tasks):
                return root
            if time.monotonic() >= until:
                raise TimeoutError("unfinished task, resume with same --out")
            time.sleep(0.1 if child else 0.35)

    def notes(self):
        return self.c.api(BASE + "memories?bot_id=" + self.c.bot.removeprefix("bot:"))

    def daily(self):
        remembered = self.wait(self.send("remember"))
        for item in self.notes():
            if (item["state"] == "pending" and item["text"] == PREFERENCE
                    and item["task_id"] == remembered["task_id"]):
                self.c.api(BASE + "memories/control", {
                    "bot_id": self.c.bot.removeprefix("bot:"), "id": item["id"],
                    "version": item["version"], "action": "confirm",
                })
                print("Confirmed matching private preference via memory control", flush=True)
        self.wait(self.send("checklist"))
        self.reminder()

    def reminder(self):
        fresh = not (self.out / "reminder.json").exists()
        request = self.wait(self.send("reminder"))
        # A paid resume never introduces a new follow-up to a prior run.
        if fresh and request["state"] == "waiting_input" and not self.c.api("routines"):
            self.wait(self.send("reminder_allowed"))

    def research(self):
        root = self.send("study")
        self.wait(root, child=True)
        supplement = self.send("supplement")
        extra = self.send("interruption")
        for task in (extra, supplement, root):
            self.wait(task)

    def coding(self):
        self.wait(self.send("function"))

    def followup(self):
        for case in ("daily", "research", "coding"):
            for label in PROMPTS[case]:
                if label == "reminder_allowed":
                    continue
                if not (self.out / (label + ".json")).is_file():
                    raise RuntimeError("followup needs all three cases from the same --out")
        self.wait_reminder()
        for label in PROMPTS["followup"]:
            self.wait(self.send(label))

    def wait_reminder(self):
        schedules = self.c.api("routines")
        if not schedules:
            return
        if len(schedules) != 1 or schedules[0]["schedule"]["kind"] != "once":
            raise RuntimeError("unexpected schedule")
        end = time.monotonic() + 180
        while True:
            task = next((j for j in self.c.api("snapshot")["tasks"]
                         if j.get("routine_id") == schedules[0]["id"]), None)
            if task:
                self.wait(task["task_id"])
                return
            if time.monotonic() >= end:
                raise TimeoutError("no delivery observed")
            time.sleep(0.75)

    def report(self, reviewer, provider):
        # Include earlier cases in the same private workspace, without sending
        # a write request or consuming another model call on their behalf.
        statuses = {}
        for label in INPUTS:
            if (self.out / (label + ".json")).exists():
                receipt = self.c.api(BASE + "operations/ctx-" + label)
                if (receipt.get("session_id") != self.c.bot or receipt.get("message_id") != "ctx-" + label
                        or not receipt.get("task_id") or self.ids.setdefault(label, receipt["task_id"]) != receipt["task_id"]):
                    statuses[label] = "unverified"
                else:
                    statuses[label] = receipt["status"]
        snap = self.c.api("snapshot")
        contexts = context_counts(self.out / "workspace")
        notes = self.notes() if "remember" in self.ids else []
        schedules = self.c.api("routines")
        missing = evidence(snap, self.ids, reviewer, notes, schedules)
        for label, status in statuses.items():
            if status != "completed":
                missing.append(label + "_receipt_" + status)
        if "reminder" in self.ids and "reminder_allowed" not in self.ids:
            missing.append("reminder_without_confirmation")
        if schedules:
            archived = self.c.api(BASE + "runs?routine_id=" + schedules[0]["id"])
            if len(archived) != 1 or archived[0]["task"]["state"] != "completed":
                missing.append("reminder_not_archived_once")
        if self.c.api(BASE + "memories?bot_id=" + reviewer["id"]):
            missing.append("unexpected_peer_memory")
        for task in snap["tasks"]:
            if task.get("parent_task_id") and task["state"] == "completed":
                entries = contexts.get(task["task_id"])
                if not entries or any(x["history"] != 0 or x["memory"] != 0 for x in entries):
                    missing.append("unexpected_peer_context")
        fields = ("task_id", "parent_task_id", "related_task_id", "target", "objective",
                  "state", "created_at", "updated_at", "tokens", "result", "routine_id",
                  "memory_receipt")
        tasks = [{k: t[k] for k in fields if k in t} for t in snap["tasks"]]
        events = [{**{k: e[k] for k in ("seq", "task_id", "type", "visible", "created_at",
                                       "from", "to")}, "text": e["payload"]["text"]}
                  for e in snap["messages"] if e["visible"] or e["type"] != "task.progress"]
        for t, row in zip(snap["tasks"], tasks):
            if t["task_id"] == self.ids.get("function"):
                row["code_block_count"] = code_block_count(t["result"])
            if t.get("failure"):
                row["failure_code"] = t["failure"]["code"]
        save(self.out / "results.json", {
            "provider": provider, "operation_tasks": self.ids, "statuses": statuses, "events": events,
            "context_counts": contexts,
            "tasks": tasks, "routines": schedules, "memories": notes, "observations": missing,
        })
        print("Protocol and literal discrepancies:", missing, flush=True)
        return missing


def setup(client, provider):
    if "agent:default" in client.api("capabilities")["targets"]:
        client.api("plugins/agistack.agent-runtime/toggle", {"enabled": False, "cascade": True})
    caps = client.api("capabilities")
    assert all(not t.startswith(("agent:", "acp:")) for t in caps["targets"])
    assert any(all(m[k] == v for k, v in provider.items()) for m in caps["models"])
    bots = client.api("snapshot")["bots"]

    def ensure(name, purpose, targets):
        current = next((b for b in bots if b["name"] == name), None)
        if not current:
            current = client.api("bots", {"name": name, "description": purpose, "targets": targets,
                                          "introduce": False, **provider})
        assert all(current[k] == v for k, v in provider.items())
        assert not (current["workspace"] or current["tools"] or current["allow_network"])
        assert current["targets"] == targets and not current.get("allow_public_links")
        return current

    reviewer = ensure("上下文复核", "只用虚构数据做独立核算员，检查输入并反馈；仅可与上下文主持协作。禁止访问项目、文件、外部服务或其他联系人。", [])
    host = ensure("上下文主持", "只用虚构数据做订单协调员，负责分工、跟进、汇总；仅可与上下文复核协作。禁止访问项目、文件、外部服务或其他联系人。",
                  ["bot:" + reviewer["id"]])
    client.bot = "bot:" + host["id"]
    return reviewer


class LocalModel(http.server.ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), Model)
        self.calls = []

    @staticmethod
    def decide(ctx):
        return decide(ctx, INPUTS, PREFERENCE, PRIVATE, REMINDER)


@contextlib.contextmanager
def provider_host(host, folder, live):
    env = {"LLM_PROVIDER": "local", "LLM_MODEL": "echo"}
    with contextlib.ExitStack() as stack:
        model = None
        if live:
            env["DEEPSEEK_API_KEY"] = os.environ["DEEPSEEK_API_KEY"]
            if os.environ.get("AGISTACK_LLM_FAKE_DNS_HOST") == "api.deepseek.com":
                env["AGISTACK_LLM_FAKE_DNS_HOST"] = "api.deepseek.com"
        else:
            model = stack.enter_context(LocalModel())
            threading.Thread(target=model.serve_forever, daemon=True).start()
            stack.callback(model.shutdown)
        c = stack.enter_context(desktop_host(host, folder, provider_env=env, acp_targets=[]))
        if model is not None:
            assert c.api("p/agistack.llm-router/configure", {
                "provider_id": SIMULATED["provider"], "model": SIMULATED["model"],
                "base_url": f"http://127.0.0.1:{model.server_port}/v1", "activate": True,
            })["ok"]
        yield c


def run(args, out):
    provider = DEEPSEEK if args.deepseek else SIMULATED
    work = out / "workspace"
    if ROOT == out or ROOT in out.parents:
        raise RuntimeError("choose a private output directory outside the repository")
    initial = not out.exists()
    out.mkdir(mode=0o700, exist_ok=True)
    if out.stat().st_mode & 0o077 or out.stat().st_uid != os.getuid():
        raise RuntimeError("private output folder required")
    with (out / ".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if initial or not any(p.name != ".lock" for p in out.iterdir()):
            work.mkdir(mode=0o700)
            save(out / "provider.json", provider)
        if not work.is_dir() or work.is_symlink() or json.loads((out / "provider.json").read_text()) != provider:
            raise RuntimeError("trial workspace or provider mismatch")
        with provider_host(args.host.resolve(), work, args.deepseek) as client:
            def active():
                config = client.api("p/agistack.llm-router/catalog?configured_only=true")
                return config["active_provider"], config["active_model"]

            before = active()
            assert not args.deepseek or before == ("local", "echo")
            reviewer = setup(client, provider)
            scenario = Trial(client, out, args.remember_selection)
            try:
                for case in ([args.case] if args.case else ("daily", "research", "coding")):
                    getattr(scenario, case)()
                if "reminder" in scenario.ids:
                    scenario.wait_reminder()
            finally:
                missing = scenario.report(reviewer, provider)
                assert before == active()
            if missing:
                raise SystemExit(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--prompts", action="store_true")
    modes.add_argument("--deepseek", action="store_true")
    modes.add_argument("--offline", action="store_true")
    parser.add_argument("--case", choices=list(PROMPTS))
    parser.add_argument("--out", type=Path)
    parser.add_argument("--host", type=Path, default=ROOT / "target/debug/agistack-host")
    parser.add_argument("--remember-selection", action="store_true",
                        help="Pass the authorized substring as an explicit memory selection")
    args = parser.parse_args()
    if args.prompts:
        print(json.dumps(PROMPTS, ensure_ascii=False, indent=2))
        return
    if not __debug__:
        parser.error("Python assertions must be enabled")
    if args.deepseek and not (args.out and os.environ.get("DEEPSEEK_API_KEY")):
        parser.error("real calls require --out and an existing DEEPSEEK_API_KEY")
    try:
        if args.out:
            run(args, args.out.resolve())
        else:
            with tempfile.TemporaryDirectory(prefix="bot-ctx-") as directory:
                run(args, Path(directory))
    except urllib.error.HTTPError as err:
        raise SystemExit(f"Host returned HTTP {err.code}, check original receipt before continuing") from None


if __name__ == "__main__":
    main()
