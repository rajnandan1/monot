#!/usr/bin/env python3
"""The live log in a home that holds sessions of both coding agents (spec section 14)."""
import contextlib
import io
import json
import os
import tempfile
import unittest
from unittest import mock

import harness
import stats_check
import test_stats_check

CODEX = "codex"


def put(path, lines):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as fh:
        fh.write("".join(line if isinstance(line, str) else json.dumps(line) + "\n" for line in lines))


def line(at, session, **extra):
    return dict(event="recall", at=at, session=session, **extra)


class LiveLog(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = tmp.name
        self.log = os.path.join(self.home, "log", "monot.jsonl")

    def test_it_reads_the_rotated_copies_drops_codex_lines_and_counts_them(self):
        put(self.log + ".1", [line(1, "old"), line(2, "cx-old", coding_agent=CODEX)])
        put(self.log, [line(3, "new"), "not json\n", "[1]\n", line(4, "cx", coding_agent=CODEX)])
        dropped, said = [], io.StringIO()
        with contextlib.redirect_stderr(said):
            lines, count = harness.live_log(self.home, dropped)
            harness.live_log(self.home)
        self.assertEqual([e["session"] for e in lines], ["old", "new"])
        self.assertEqual((count, [e["session"] for e in dropped]), (2, ["cx-old", "cx"]))
        self.assertEqual(said.getvalue(), "%s: left out 2 log lines of Codex sessions\n" % self.home)

    def test_a_home_with_only_claude_code_says_nothing(self):
        put(self.log, [line(1, "a")])
        said = io.StringIO()
        with contextlib.redirect_stderr(said):
            self.assertEqual(harness.live_log(self.home), ([line(1, "a")], 0))
        self.assertEqual(said.getvalue(), "")
        self.assertEqual(harness.live_log(os.path.join(self.home, "none")), ([], 0))

    def test_the_readers_of_the_live_log_leave_codex_lines_out(self):
        put(self.log, [line(2, "a"), line(1, "b"), line(3, "cx", coding_agent=CODEX),
                       dict(event="pushed", how="branch", at=4, session="a"),
                       dict(event="pushed", how="return", at=5, session="cx", coding_agent=CODEX)])
        with mock.patch.object(harness, "EVAL", os.path.join(self.home, "eval")), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(harness.live_routes(), ({"branch": 1}, 1))
            out = io.StringIO()
            with mock.patch.object(harness, "PROJECTS", os.path.join(self.home, "projects")), contextlib.redirect_stdout(out):
                harness.daily(self.home)
            row = json.loads(out.getvalue())
            self.assertEqual((row["sessions"], row["prompts"], row["pushes"]), (2, 2, {"branch": 1}))
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(sorted(e["at"] for e in harness.live_log(self.home)[0]), [1, 2, 4])


class StatsCheck(unittest.TestCase):
    """stats_check.py on a home where both coding agents ran: the count of test_stats_check.py plus Codex lines."""

    def setUp(self):
        case = test_stats_check.StatsCheck("test_a_line_whose_identifiers_the_prompt_holds_is_not_judged")
        case.setUp()
        self.addCleanup(case.doCleanups)
        self.case = case

    def check(self, codex_lines=(), codex_block=None, uses=(), row_total=(90, 100), sessions=1):
        case, prompt = self.case, test_stats_check.PROMPT
        lines = [test_stats_check.user(1, prompt), test_stats_check.said(2, "m1", "opening /pull/345 now")]
        case.run_check(lines, dict(delivered=1, judged=0, used=0, sessions_used=0))
        with open(os.path.join(case.home, "log", "monot.jsonl"), "a") as fh:
            fh.writelines(json.dumps(e) + "\n" for e in codex_lines)
        row = dict(day="2026-01-05", written_at=test_stats_check.at(0, "2026-01-07"),
                   cached_input=dict(read=row_total[0], total=row_total[1]), models={"model-a": dict(sessions=sessions)})
        if codex_block:
            row["codex"] = codex_block
        case.put(os.path.join(case.home, "stats", "daily.jsonl"), [row])
        case.put(os.path.join(case.home, "uses.jsonl"),
                 [dict(address=test_stats_check.ADDRESS, delivered=1, judged=0, used=0, sessions_used=0), *uses])
        with contextlib.redirect_stderr(io.StringIO()):
            r = stats_check.run(case.home, case.projects)
        return r, stats_check.render(r, 0)

    def test_it_compares_with_the_row_minus_the_codex_block_and_says_what_it_left_out(self):
        theirs = dict(address="global/from-codex", delivered=2, judged=1, used=1, sessions_used=1)
        picked = dict(address="global/picked-in-codex", delivered=1, judged=0, used=0, sessions_used=0)
        codex = [dict(event="recall", session="cx1", at=test_stats_check.at(3), coding_agent=CODEX,
                      candidates=[dict(address=theirs["address"])], injected=[theirs["address"], "a/pushed/record"]),
                 dict(event="deliver", session="cx2", at=test_stats_check.at(4), coding_agent=CODEX,
                      memory=picked["address"])]
        block = dict(cached_input=dict(read=600, total=900),
                     models={"model-a": dict(sessions=1), "gpt-made-up": dict(sessions=2)})
        r, text = self.check(codex, block, [theirs, picked], row_total=(690, 1000), sessions=2)
        day = [row for row in r["table"] if row[0] == "2026-01-05"]
        self.assertEqual([row[1:] for row in day], [("cache_read tokens", 90, 90), ("all input tokens", 100, 100),
                                                    ("cached input share %", 90.0, 90.0), ("sessions of model-a", 1, 1)])
        self.assertEqual((r["over"], r["uses_differences"], r["addresses"]), ([], [], 1))
        self.assertIn("Left out 2 Codex sessions (2 log lines), and 2 memories that they got from the uses check.", text)

    def test_a_home_without_codex_sessions_keeps_its_report(self):
        _, text = self.check()
        self.assertNotIn("Codex", text)


if __name__ == "__main__":
    unittest.main()
