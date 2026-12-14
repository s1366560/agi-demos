"""Offline checks. Run python3 -B tests/test_bot_context_scenarios.py."""

import json
import tempfile
import unittest
from pathlib import Path
from typing import TYPE_CHECKING
from unittest.mock import Mock, patch

if TYPE_CHECKING or __package__:
    from .bot_context_code import code_report, verify_code
    from .bot_context_fixture import GOOD
    from .bot_context_scenarios import PROMPTS, Trial, evidence
else:
    from bot_context_code import code_report, verify_code
    from bot_context_fixture import GOOD
    from bot_context_scenarios import PROMPTS, Trial, evidence


class Scenarios(unittest.TestCase):
    def test_coding_format_report_is_separate_from_functional_checks(self):
        answer = GOOD.split("assert", 1)[0] + "```\n" + GOOD
        task = {"task_id": "t", "state": "completed", "result": answer}
        with tempfile.TemporaryDirectory() as directory, patch(
                Trial.__module__ + ".context_counts", return_value={}):
            client = Mock()
            client.api.side_effect = [{"tasks": [task], "messages": []}, [], []]
            trial = Trial(client, Path(directory), False)
            trial.ids["function"] = "t"
            self.assertEqual(trial.report({"id": "peer"}, "offline"), [])
            report = json.loads((trial.out / "results.json").read_text())
            self.assertEqual(report["tasks"][0]["code_block_count"], 2)

    def test_repeated_function_and_seven_assertions(self):
        standalone = GOOD.split("assert", 1)[0].replace(
            "    seen = set()", '    """Return the first repeated item.\n    Leave items unchanged."""\n    seen = set()'
        ) + "```"
        complete = GOOD[:-3] + (
            "assert first_repeat([5]) is None\nassert first_repeat([1, 2, 3]) is None\n"
            "data = [3, 1, 1, 3]\nsnapshot = list(data)\nfirst_repeat(data)\n"
            "assert data == snapshot\nprint('all assertions passed')\n```")
        self.assertEqual(code_report(complete), {"outcome": "passed", "code_block_count": 1})
        for blocks in [(standalone, complete), (complete, standalone)]:
            answer = "\n\nExamples\n\n".join(blocks)
            self.assertEqual(code_report(answer), {"outcome": "passed", "code_block_count": 2})
            self.assertEqual(verify_code(answer.replace("([5]) is None", "([5]) == 5")), "failed")
            self.assertEqual(verify_code(answer.replace("assert first_repeat([]) is None", "")),
                             "missing_examples")

    def test_reject_unchecked_blocks(self):
        standalone = GOOD.split("assert", 1)[0] + "```"
        for extra in [GOOD, standalone.replace("return x", "return 0"),
                      standalone.replace("seen", "visited"), standalone.replace("items):", "items: list):"),
                      standalone.replace("    seen = set()", "    'one'\n    'two'\n    seen = set()"),
                      standalone.replace("    seen = set()", "    if False:\n        import sys\n    seen = set()"),
                      standalone[:-3] + "print('ignored')\n```", "```js\nalert()\n```", "```python\n",
                      standalone + "\n" + standalone]:
            for blocks in [(extra, GOOD), (GOOD, extra)]:
                self.assertEqual(verify_code("\n".join(blocks)), "unsupported")
        self.assertEqual(verify_code(standalone + "\n" + standalone), "unsupported")
        self.assertEqual(code_report(GOOD + "\n" + GOOD + "\n" + GOOD),
                         {"outcome": "unsupported", "code_block_count": 3})

    def test_main_guard_and_copy(self):
        function, tests = GOOD[:-3].split("assert", 1)
        assertions = "assert" + tests + (
            "data = [5, 2, 2]\nsaved = list(data)\nfirst_repeat(data)\n"
            "assert data == saved\nprint('passed')\n")
        block = (function + 'if __name__ == "__main__":\n' +
                 "".join("    " + line for line in assertions.splitlines(keepends=True)) + "```")
        self.assertEqual(verify_code(block), "passed")
        self.assertEqual(verify_code(block.replace("== 1", "== 3")), "missing_examples")
        self.assertEqual(verify_code(block.replace("list(data)", "list(other)")), "unsupported")
        self.assertEqual(verify_code(block.replace("'passed'", "first_repeat([])")), "unsupported")
        self.assertEqual(verify_code(block.replace("__name__", "other")), "unsupported")

    def test_unchanged_list_check(self):
        block = GOOD[:-3] + "items = [4, 3, 3]\nfirst_repeat(items)\nassert items == [4, 3, 3]\n```"
        self.assertEqual(verify_code(block), "passed")
        self.assertEqual(verify_code(block.replace("== [4, 3, 3]", "== []")), "failed")
        self.assertEqual(verify_code(block.replace("assert items ==", "assert other ==")), "unsupported")
        self.assertEqual(verify_code(block.replace("seen.add(x)", "items.append(x)")), "unsupported")

    def test_code_boundary(self):
        self.assertEqual(verify_code(GOOD), "passed")
        self.assertEqual(verify_code(GOOD.replace("return x", "return 0")), "failed")
        hidden = GOOD.replace("    seen = set()", "    if False:\n        import sys\n    seen = set()")
        self.assertEqual(verify_code(hidden), "unsupported")
        self.assertEqual(verify_code(GOOD.replace("assert first_repeat([]) is None", "")),
                         "missing_examples")
        for addition in ["import os", "print('ignored')", "raise SystemExit(0)",
                         "first_repeat.__globals__", "set = first_repeat"]:
            snippet = GOOD.replace("def first_repeat", addition + "\ndef first_repeat")
            self.assertEqual(verify_code(snippet), "unsupported")

    def test_no_paid_replay_after_response_loss(self):
        with tempfile.TemporaryDirectory() as directory:
            client = Mock(bot="bot:lead")
            client.api.side_effect = [{"status": "not_found"}, TimeoutError()]
            trial = Trial(client, Path(directory), False)
            with self.assertRaises(TimeoutError):
                trial.send("function")
            self.assertEqual(client.api.call_count, 2)
            body = client.api.call_args.args[1]
            self.assertEqual(body["text"], PROMPTS["coding"]["function"])
            client.api.reset_mock(side_effect=True)
            client.api.return_value = {"status": "not_found"}
            with self.assertRaisesRegex(RuntimeError, "receipt"):
                Trial(client, Path(directory), False).send("function")
            client.api.assert_called_once()
            client.api.return_value = {
                "task_id": "T", "session_id": client.bot, "message_id": body["message_id"],
            }
            self.assertEqual(Trial(client, Path(directory), False).send("function"), "T")
            self.assertEqual(client.api.call_count, 2)

    def test_scope_and_schedule(self):
        snapshot = {"tasks": [], "messages": [], "bots": []}
        reviewer = {"id": "peer"}
        notes = [{"text": "松果-742", "state": "saved"}]
        snapshot["tasks"].append({"task_id": "a", "parent_task_id": "t", "target": "bot:peer",
                                  "objective": "松果-742", "state": "completed"})
        findings = evidence(snapshot, {"study": "t", "remember": "p", "reminder": "r"},
                            reviewer, notes, [])
        self.assertIn("private_to_peer", findings)
        self.assertIn("private_saved", findings)
        self.assertIn("one_shot_delivery", findings)
        self.assertNotIn("松果-742", json.dumps(findings, ensure_ascii=False))

    def test_deadline_and_no_duplicate_delivery(self):
        original = {"task_id": "r", "state": "completed", "created_at": 0, "updated_at": 1,
                    "conversation_id": "bot:x"}
        delivery = {**original, "task_id": "d", "created_at": 120100, "routine_id": "s"}
        messages = [
            {"task_id": "d", "to": "user", "visible": True, "type": "task.result",
             "payload": {"text": "核对蓝盒清单"}}]
        snapshot = {"tasks": [original, delivery], "messages": messages}
        rule = {"kind": "once", "date": "1970-01-01", "time": "00:02:00", "time_zone": "UTC"}
        schedules = [{"id": "s", "schedule": rule, "exhausted": True}]

        def check():
            return evidence(snapshot, {"reminder": "r"}, {}, [], schedules)

        self.assertFalse(check())
        rule["time"] = "00:01:00"
        self.assertEqual(check(), ["deadline_or_audience"])
        messages.append(messages[0])
        self.assertEqual(check(), ["one_shot_delivery"])

    def test_followup_requires_new_unscheduled_waiting_request(self):
        for state, scheduled, old, prompts in [
            ("completed", False, False, 1), ("waiting_input", True, False, 1),
            ("waiting_input", False, True, 1), ("waiting_input", False, False, 2),
        ]:
            with self.subTest(state=state, scheduled=scheduled, old=old), tempfile.TemporaryDirectory() as d:
                c = Mock(bot="bot:lead")
                c.api.return_value = [{"id": "scheduled"}] if scheduled else []
                trial = Trial(c, Path(d), False)
                if old:
                    (Path(d) / "reminder.json").touch()
                trial.send = Mock(side_effect=["existing", "approved"])
                trial.wait = Mock(return_value={"state": state})
                trial.reminder()
                self.assertEqual(trial.send.call_count, prompts)
                if prompts == 2:
                    trial.send.assert_called_with("reminder_allowed")


if __name__ == "__main__":
    unittest.main()
