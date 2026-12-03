import unittest
from datetime import datetime, timezone

import hot_replay as h


def turn(ask, texts=(), tools=()):
    return dict(ask=ask, real=True, groups=[dict(text=list(texts))] if texts or tools else [], tools=list(tools),
                start=datetime(2026, 1, 10, tzinfo=timezone.utc), at="2026-01-10T00:00:00Z", prompt_id="p1")


def day_uses(*sessions):
    return dict(delivered=len(sessions), used=len(sessions), sessions=set(sessions))


class Used(unittest.TestCase):
    def test_a_named_file_counts_only_as_a_whole_word(self):
        self.assertTrue(h.used(turn("fix it", ["see build-notes for this"]), [], "global/build-notes"))
        self.assertFalse(h.used(turn("fix it", ["see build-notes-old for this"]), [], "global/build-notes"))
        self.assertFalse(h.used(turn("fix it", ["see mybuild-notes"]), [], "global/build-notes"))

    def test_an_identifier_counts_only_when_the_prompt_lacks_it(self):
        ids = ["ABC-123", "src/app.py"]
        self.assertTrue(h.used(turn("go on", ["ABC-123 is the ticket"]), ids, "global/x"))
        self.assertFalse(h.used(turn("work on ABC-123", ["ABC-123 is the ticket"]), ids, "global/x"))

    def test_tool_inputs_count_as_the_binary_serializes_them(self):
        t = turn("go on", tools=[("Read", {"file_path": "/repo/src/app.py"})])
        self.assertTrue(h.used(t, ["src/app.py"], "global/x"))
        t = turn("go on", tools=[("mcp__plugin_monot_monot__recall", {"address": "global/build-notes"})])
        self.assertTrue(h.used(t, [], "global/build-notes"), "an expansion quotes the address")

    def test_an_unanswered_turn_is_not_used(self):
        self.assertFalse(h.answered(turn("hi")))


class Selection(unittest.TestCase):
    def test_counts_come_only_from_earlier_days(self):
        uses = {"2026-01-01": {"global/a": day_uses("s1", "s2")},
                "2026-01-02": {"global/a": day_uses("s3")},
                "2026-01-03": {"global/a": day_uses("s4")}}
        self.assertEqual(h.cumulative(uses, "2026-01-02"), {"global/a": (2, "2026-01-01")})
        self.assertEqual(h.cumulative(uses, "2026-01-03"), {"global/a": (3, "2026-01-02")})
        self.assertEqual(h.ranked(h.cumulative(uses, "2026-01-02")), [], "2 sessions is under the bar")

    def test_rank_is_sessions_then_latest_use_then_address(self):
        cum = {"global/b": (3, "2026-01-01"), "global/a": (3, "2026-01-01"), "global/c": (3, "2026-01-05"),
               "global/d": (4, "2026-01-01")}
        self.assertEqual([a for a, _, _ in h.ranked(cum)], ["global/d", "global/c", "global/a", "global/b"])

    def test_fit_keeps_three_lines_in_the_budget(self):
        cands = [dict(address="global/m%d" % i, kind="fact", date="2026-01-01", description="d%d" % i, body="x " * 400)
                 for i in range(5)]
        lines = h.fit(cands)
        self.assertEqual(len(lines), 3)
        self.assertLessEqual(h.block_chars(lines), h.HOT_CHARS)

    def test_a_short_body_goes_in_whole(self):
        c = dict(address="global/m", kind="fact", date="2026-01-01", description="d", body="Use  ABC-12\nfor this.")
        self.assertEqual(h.fit([c]), [(c, "- fact 2026-01-01 global/m: Use ABC-12 for this.")])


class Outcome(unittest.TestCase):
    def test_a_use_counts_only_before_the_first_injection_or_pick(self):
        self.assertEqual(h.outcome([2], None), "hit")
        self.assertEqual(h.outcome([], None), "miss")
        self.assertEqual(h.outcome([1, 4], 3), "hit")
        self.assertEqual(h.outcome([3, 4], 3), "overlap_hit")
        self.assertEqual(h.outcome([], 3), "overlap")


if __name__ == "__main__":
    unittest.main()
