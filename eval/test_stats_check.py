#!/usr/bin/env python3
import json
import os
import tempfile
import time
import unittest
from unittest import mock

import harness
import stats_check

PROMPT = "fix the export, see https://example.com/acme/app/pull/345 please"
ADDRESS = "example.com/acme/app/export-notes"


def stamp(second, day="2026-01-05"):
    return "%sT10:00:%02dZ" % (day, second)


def user(second, text, prompt_id="p1", day="2026-01-05", **extra):
    return dict(type="user", timestamp=stamp(second, day), promptId=prompt_id, message=dict(content=text), **extra)


def said(second, mid, text, model="model-a", day="2026-01-05", read=90, new=10, **extra):
    usage = dict(input_tokens=new, cache_creation_input_tokens=0, cache_read_input_tokens=read)
    return dict(type="assistant", timestamp=stamp(second, day),
                message=dict(id=mid, model=model, usage=usage, content=[dict(type="text", text=text)]), **extra)


def at(second, day="2026-01-05"):
    return stats_check.ms_of(stamp(second, day))


class StatsCheck(unittest.TestCase):
    def setUp(self):
        old = os.environ.get("TZ")
        os.environ["TZ"] = "UTC"
        time.tzset()
        self.addCleanup(lambda: (os.environ.pop("TZ") if old is None else os.environ.update(TZ=old), time.tzset()))
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home, self.projects = os.path.join(tmp.name, "home"), os.path.join(tmp.name, "projects")

    def put(self, path, lines):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as fh:
            fh.write("".join(json.dumps(line) + "\n" for line in lines))

    def run_check(self, lines, uses_line, idents=("/pull/345",)):
        self.put(os.path.join(self.projects, "p", "s1.jsonl"), lines)
        self.put(os.path.join(self.home, "log", "monot.jsonl"), [
            dict(event="recall", session="s1", at=at(1), started_at=at(1), prompt_hash=harness.fnv(PROMPT),
                 candidates=[dict(address=ADDRESS)], injected=[ADDRESS, "a/pushed/record"],
                 identifiers={ADDRESS: list(idents)})])
        row = dict(day="2026-01-05", written_at=at(0, "2026-01-07"), cached_input=dict(read=90, total=100),
                   models={"model-a": dict(sessions=1)})
        self.put(os.path.join(self.home, "stats", "daily.jsonl"), [row])
        self.put(os.path.join(self.home, "uses.jsonl"), [dict(address=ADDRESS, **uses_line)])
        return stats_check.run(self.home, self.projects)

    def test_only_a_line_that_starts_with_a_tag_is_a_task_notification(self):
        summary = "This session is being continued from a previous conversation. It named <task-notification> once."
        self.assertIsNone(stats_check.prompt_text(user(1, summary)))
        notice = "<system-reminder>made up</system-reminder>\n<task-notification>done</task-notification>"
        self.assertEqual(stats_check.prompt_text(user(1, notice)), notice)

    def test_a_message_counts_once_and_a_synthetic_model_names_none(self):
        r = self.run_check([user(1, PROMPT), said(2, "m0", "no", model="<synthetic>", read=0, new=0),
                            said(3, "m1", "a"), said(4, "m1", "b"),
                            said(5, "m2", "side", isSidechain=True),
                            user(6, "later", day="2026-01-06"), said(7, "m3", "c", model="model-b", day="2026-01-06")],
                           dict(delivered=1, judged=0, used=0, sessions_used=0))
        day = r["per_day"]["2026-01-05"]
        self.assertEqual((day["read"], day["total"], day["models"]), (90, 100, {"model-a": 1}))
        self.assertEqual((r["over"], r["uses_differences"]), ([], []))

    def test_a_day_with_opencode_sessions_compares_claude_code_only(self):
        row = dict(day="2026-01-05", cached_input=dict(read=120, total=150),
                   models={"model-a": dict(sessions=3), "model-oc": dict(sessions=1)},
                   opencode=dict(cached_input=dict(read=30, total=50),
                                 models={"model-a": dict(sessions=2), "model-oc": dict(sessions=1)}))
        claude = stats_check.claude_of(row)
        self.assertEqual((claude["cached_input"], claude["models"]),
                         (dict(read=90, total=100), {"model-a": dict(sessions=1)}))

    def test_an_identifier_inside_a_longer_one_of_the_prompt_is_a_use(self):
        longer = PROMPT.replace("/pull/345", "/pull/3456")
        with mock.patch(__name__ + ".PROMPT", longer):
            r = self.run_check([user(1, longer), said(2, "m1", "opening /pull/345 now")],
                               dict(delivered=1, judged=1, used=1, sessions_used=1))
        self.assertEqual(r["uses_differences"], [])

    def test_a_line_whose_identifiers_the_prompt_holds_is_not_judged(self):
        r = self.run_check([user(1, PROMPT), said(2, "m1", "opening /pull/345 now, per export-notes")],
                           dict(delivered=1, judged=0, used=0, sessions_used=0))
        self.assertEqual(r["uses_differences"], [])

    def test_the_backticks_of_the_line_are_no_part_of_what_the_prompt_holds(self):
        with mock.patch(__name__ + ".PROMPT", "why does drop_empty open /pull/345"):
            r = self.run_check([user(1, "why does drop_empty open /pull/345"), said(2, "m1", "see `drop_empty`")],
                               dict(delivered=1, judged=0, used=0, sessions_used=0), ["`drop_empty`", "/pull/345."])
        self.assertEqual(r["uses_differences"], [])

    def test_a_path_that_ends_the_memorys_sentence_is_a_use_without_its_dot(self):
        r = self.run_check([user(1, PROMPT), said(2, "m1", "opened src/export.rs")],
                           dict(delivered=1, judged=1, used=1, sessions_used=1), ["src/export.rs.", "_/."])
        self.assertEqual(r["uses_differences"], [])

    def test_a_uses_file_without_judged_counts_0_judged(self):
        r = self.run_check([user(1, PROMPT), said(2, "m1", "no")], dict(delivered=1, used=0, sessions_used=0))
        self.assertEqual(r["uses_differences"], [])

    def test_a_queued_prompt_does_not_take_a_neighbouring_turn(self):
        queued = dict(type="queue-operation", operation="enqueue", timestamp=stamp(1), content=PROMPT)
        r = self.run_check([user(3, "another prompt"), queued, said(4, "m1", "per export-notes")],
                           dict(delivered=1, judged=1, used=1, sessions_used=1))
        self.assertEqual({d[4] for d in r["uses_differences"]}, {stats_check.CAUSES[0][0]})

    def test_a_quoted_file_name_is_a_use_and_a_wrong_count_is_unexplained(self):
        with mock.patch(__name__ + ".PROMPT", "fix the export"):
            r = self.run_check([user(1, "fix the export"), said(2, "m1", "per export-notes, done")],
                               dict(delivered=4, judged=1, used=1, sessions_used=1))
        self.assertEqual([d[1:] for d in r["uses_differences"]], [("delivered", 4, 1, "unexplained")])
        self.assertEqual([d[1] for d in r["over"]], ["delivered"])


if __name__ == "__main__":
    unittest.main()
