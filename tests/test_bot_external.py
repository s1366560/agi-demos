"""Offline assertions for the paid collaboration probe. No services needed."""
import unittest

import bot_team_recovery
from bot_external import check_calculation


class TeamAudit(unittest.TestCase):
    answer = {"action": "answer", "checked": True, "verification_present": True,
              "observe": False, "at": 42}

    def test_optional_summary_is_not_the_model_decision(self):
        for tail in [[], [{"action": "summary_skipped"}], [{"action": "summary_saved"}]]:
            actions = [{"action": "delegate"}, self.answer, *tail]
            self.assertEqual(bot_team_recovery.final_answer(actions), self.answer)

    def test_prior_answer_cannot_hide_a_later_error_or_missing_verification(self):
        for last in [{"action": "fail"}, {"action": "review_blocked"}, {"action": "context"},
                     {**self.answer, "checked": False}, {**self.answer, "observe": True},
                     {**self.answer, "verification_present": False},
                     {**self.answer, "verification_present": "false"}]:
            with self.subTest(last=last), self.assertRaises(AssertionError):
                bot_team_recovery.final_answer([self.answer, last, {"action": "summary_skipped"}])


class ConversionResults(unittest.TestCase):
    plain = "上周 14%，本周 16%，增加 2 个百分点，相对增长 14.29%。"
    inline = (r"上周 \(84/600 = 14.00\%\)，本周 \(128/800 = 16.00\%\)，"
              r"增加 \(16.00\% - 14.00\% = 2.00\) 个百分点，相对增长 \(14.29\%\)。")

    def test_plain_and_math_results_keep_units(self):
        for text in [self.plain, self.inline, self.inline.replace(r"\(", "$").replace(r"\)", "$"),
                     self.inline.replace(r"2.00\) 个百分点", r"2.00\,\text{个百分点}\)")]:
            with self.subTest(text=text):
                check_calculation(text)

    def test_missing_or_different_values_do_not_match(self):
        for wrong in ["12.00", "0.2", "2.01", r"2.00\%"]:
            with self.subTest(wrong=wrong), self.assertRaises(AssertionError):
                check_calculation(self.inline.replace("2.00", wrong))
        with self.assertRaises(AssertionError):
            check_calculation(self.plain.replace("14.29", "114.29"))

    def test_percentage_point_unit_in_the_label_requires_an_exact_bare_value(self):
        for separator in ["；", "  \n"]:
            def response(value):
                return separator.join(["上周注册率：14.00%", "本周注册率：16.00%",
                                       "增加百分点：" + value, "注册率相对增长：14.29%"])
            for valid in ["2", "2.00"]:
                check_calculation(response(valid))
            for invalid in ["12", "2.1", "2%", "2.00% 个百分点", "2 倍", "2+1"]:
                with self.subTest(invalid=invalid), self.assertRaises(AssertionError):
                    check_calculation(response(invalid))

    def test_host_must_show_all_four_values_in_inline_math(self):
        check_calculation(self.inline, require_inline=True)
        for text in [self.plain, self.inline.replace(r"\(14.29\%\)", "14.29%"),
                     self.inline.replace("84/600 = 14.00", "84/600 = 13.00")]:
            with self.subTest(text=text), self.assertRaises(AssertionError):
                check_calculation(text, require_inline=True)


if __name__ == "__main__":
    unittest.main()
