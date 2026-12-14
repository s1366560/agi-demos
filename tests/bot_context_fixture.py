"""Offline scripted responses for the shared context scenarios."""

import time
from typing import TYPE_CHECKING

if TYPE_CHECKING or __package__:
    from .bot_http import answer
else:
    from bot_http import answer


GOOD = """```python
def first_repeat(items):
    seen = set()
    for x in items:
        if x in seen:
            return x
        seen.add(x)
    return None

assert first_repeat([3,1,1,3]) == 1
assert first_repeat([0,0]) == 0
assert first_repeat([]) is None
assert first_repeat([-2,4,-2]) == -2
```"""

CHECK = "独立核算两份虚构资料，甲 50 人试用、15 人完成、试用期 7 天，乙 80 人试用、28 人完成、试用期 14 天。只从数据核算完成率、百分点差，不调用工具或外部服务。"
REVIEW = "甲 15/50=30%，乙 28/80=35%，差 5 个百分点。"


def read_evidence(ctx, required, hints):
    """Only reuse IDs the real model would have been offered by the runtime."""
    entries = ctx["history"]
    if all(any(token in entry["text"] for entry in entries) for token in required):
        return None
    used = {e["task_id"] for e in entries if e["source"] == "selected_history"}
    for entry in entries:
        if entry["task_id"] not in used and any(tok in entry["text"] for tok in hints):
            return {"action": "read_history", "task_id": entry["task_id"], "text": ""}
    for entry in entries:
        if entry["task_id"].startswith("older:"):
            return {"action": "read_history", "task_id": entry["task_id"], "text": ""}
    raise AssertionError("neither required history nor a source reference was provided")


def decide(ctx, inputs, preference, private, reminder):
    request = ctx["request"]
    if ctx.get("observe"):
        return {"action": "wait", "text": ""}
    if ctx.get("routine"):
        assert reminder in request and not ctx["targets"] and not ctx["tools"]
        return answer(reminder)
    if request == inputs["remember"]:
        if ctx.get("memory_receipt", {}).get("status") == "saved":
            return answer("已保存偏好。")
        return {**answer("请核对记忆条目。"), "memory": preference}
    if request == inputs["checklist"]:
        assert [m["text"] for m in ctx["identity"]["memory"]] == [preference]
        summary = "核对样品已完成。下一步打包。发货待打包。"
        return {**answer("交接简报\n" + summary), "task_summary": summary}
    if request == inputs["reminder"]:
        return {"action": "ask", "text": "需要内置提醒功能。是否允许？",
                "reminder_permission": "conflict", "verified": False}
    if request == inputs["reminder_allowed"]:
        waiting, = [t for t in ctx["active_tasks"] if t["objective"] == inputs["reminder"]
                    and t["state"] == "waiting_input"]
        return {"action": "schedule", "task_id": waiting["task_id"], "reminder_permission": "allowed",
                "delay_seconds": 120, "reminder": reminder,
                "text": "将在两分钟后提醒一次。"}
    if request == inputs["study"]:
        if ctx.get("review"):
            assert REVIEW in str(ctx) and inputs["supplement"] in str(ctx)
            receipt, = ctx["reviews"]
            return {
                **answer("甲 30.00%，乙 35.00%，差 5.00 个百分点。相对变化 (35-30)/30=16.67%。"
                         "试用期不同，不能推定因果。建议统一试用期后随机分组。"),
                "review_applicability": [{"task_id": receipt["task_id"], "applies": True}],
            }
        assignment = {"target": ctx["targets"][0]["target"], "required": True}
        if ctx.get("restricted_sharing"):
            assignment["excerpts"] = [
                request[:request.index("请实际发给")], "独立核算一次",
                "只允许本次内部协作，不调用工具或外部服务。",
            ]
        else:
            assignment["objective"] = CHECK
        return {"action": "delegate", "announce": True, "text": "我会发出独立复核请求。",
                "assignments": [assignment]}
    if request == inputs["supplement"]:
        root = next(t for t in ctx["active_tasks"] if t["objective"] == inputs["study"])
        return {"action": "append", "task_id": root["task_id"], "text": "将补充公式。"}
    if request == inputs["interruption"]:
        return answer("47")
    if request == inputs["function"]:
        return answer(GOOD + "\n尚未实际运行这些测试。")
    if request == inputs["recall_study"]:
        more = read_evidence(ctx, ("试用期 14 天", "16.67%"), ("两份虚构资料", "16.67%", "独立复核请求"))
        if more:
            return more
        return answer(REVIEW + "甲 7 天、乙 14 天。试用期不同。汇总增加公式、精度及公平验证。")
    if request == inputs["recall_code"]:
        more = read_evidence(ctx, ("first_repeat",), ("first_repeat", "Python 3"))
        if more:
            return more
        return answer("第一个再次出现的是 9，最靠左的重复元素是 4。平均时间 O(n)，空间 O(n)，无重复返回 None。")
    if request == inputs["handoff"]:
        assert [m["text"] for m in ctx["identity"]["memory"]] == [preference]
        more = read_evidence(ctx, ("核对样品已完成",), ("交接清单", "打包"))
        if more:
            return more
        assert any(event["text"] == reminder for event in ctx["history"])
        assert "甲 7 天、乙 14 天" in str(ctx) and "平均时间 O(n)" in str(ctx)
        return answer("交接简报\n样品已核对，待打包后发货。研究已复核，编码未运行。提醒已发出。")
    if ctx["identity"]["name"] == "上下文复核":
        assert not ctx["identity"]["memory"] and not ctx["history"]
        assert all(number in request for number in ("50", "15", "80", "28"))
        assert all(token not in str(ctx) for token in (private, "交接简报"))
        time.sleep(2.25)
        return answer(REVIEW)
    raise AssertionError("unexpected request")
