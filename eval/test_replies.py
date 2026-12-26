import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import replies

LINE = "- gotcha 2026-01-02 %s: text"
HISTORY = dict(questions=30, answered=27, chars=2400 * 30, missed=[])


def counts(wrong, right, answered=24, unanswered=10):
    """`wrong` of `answered` searches with an answer and `right` of `unanswered` without one print the line."""
    def rows(n, shown):
        return [dict(search="s", due=False, shown=i < shown) for i in range(n)]
    return {"held-out with an answer": {"a useful memory listed": rows(answered, wrong)},
            "held-out without an answer": {"no useful memory listed": rows(unanswered, right)}}


class Counting(unittest.TestCase):
    def test_recall_replies_by_set_and_by_what_they_list(self):
        texts = {"global/a": "docker memory limit", "github.com/replay/r/b": "the CSV export of TID-10"}
        weak = replies.WEAK + "\n"
        listed, other = LINE % "global/a", LINE % "github.com/replay/r/b"
        got = replies.recall_counts([
            ("x", "docker memory", ["global/a"], listed),
            ("x", "payment terms default days", [], weak + other),
            ("x", "websocket reconnect", [], "No memory matches."),
            ("x", "TID-10 and four more unrelated words here", ["r/b"], other),
            ("x", "one two three four five six seven eight nine", [], other),
            ("x", "quiet build", ["r/b"], weak + listed),
        ], texts.__getitem__)["x"]
        self.assertEqual([(r["search"].split()[0], r["due"], r["shown"]) for r in got["a useful memory listed"]],
                         [("docker", False, False), ("TID-10", False, False)])
        self.assertEqual([(r["search"].split()[0], r["due"], r["shown"]) for r in got["no useful memory listed"]],
                         [("payment", True, True), ("one", False, False), ("quiet", True, True)])
        self.assertEqual(got["no memory listed"], [dict(search="websocket reconnect", due=False, shown=False)])

    def test_the_line_counts_only_as_the_whole_first_line(self):
        for reply in ("Weak match: other words.\n" + LINE % "global/a", LINE % "global/a" + "\n" + replies.WEAK):
            got = replies.recall_counts([("x", "a search", [], reply)], lambda a: "")
            self.assertFalse(got["x"]["no useful memory listed"][0]["shown"])

    def test_history_counts_answers_and_characters(self):
        got = replies.history_counts(["rounding", "refund-limit"], ["each line HALF to even", "under 50"])
        self.assertEqual(got, dict(questions=2, answered=1, chars=30, missed=["refund-limit"]))

    def ok(self, history=HISTORY, plain=counts(2, 7), filled=counts(2, 7)):
        return [c["ok"] for c in replies.limits(history, plain, filled, 1000)]

    def test_each_limit_at_its_boundary(self):
        self.assertEqual(self.ok(), [True] * 5)
        self.assertEqual(self.ok(plain=counts(3, 7)), [False, True, True, True, True])
        self.assertEqual(self.ok(plain=counts(2, 6)), [True, False, True, True, True])
        self.assertEqual(self.ok(filled=counts(3, 7)), [True, True, False, True, True])
        self.assertEqual(self.ok(filled=counts(2, 6)), [True, True, False, True, True])
        self.assertEqual(self.ok(history=dict(HISTORY, answered=26)), [True, True, True, False, True])
        self.assertEqual(self.ok(history=dict(HISTORY, chars=2400 * 30 + 1)), [True, True, True, True, False])
        # A build that lists nothing shows no line, which is not a pass.
        self.assertFalse(self.ok(plain=counts(0, 0, unanswered=0))[1])
        # No reply lists the right memory: the first limit must fail, not pass as 0 of 0.
        self.assertFalse(self.ok(plain=counts(0, 7, answered=0))[0])

    def test_a_failed_limit_sets_the_exit_code_and_the_json_holds_the_counts(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out.json"
            for right, code in ((7, 0), (6, 1)):
                with patch.object(replies, "run_history", return_value=HISTORY), \
                        patch.object(replies, "run_recall", return_value=counts(2, right)), \
                        contextlib.redirect_stdout(io.StringIO()) as printed:
                    self.assertEqual(replies.main(["true", "--json", str(out), "-v"]), code)
                self.assertIn("%d of 10" % right, printed.getvalue())
                report = json.loads(out.read_text())
                self.assertEqual(sorted(report), ["history", "limits", "recall"])
                self.assertEqual(sorted(report["recall"]), ["0", "1000"])
                self.assertEqual(all(c["ok"] for c in report["limits"]), not code)


class HeldOut(unittest.TestCase):
    def test_24_answered_and_24_unanswered_searches_over_the_three_repos(self):
        held = json.loads(replies.HELD_OUT.read_text())
        self.assertEqual(sorted(held), sorted(replies.SEARCHES))
        for repo, searches in held.items():
            self.assertEqual((sum(a is not None for a in searches.values()), len(searches)), (8, 16), repo)
            for search, address in searches.items():
                self.assertTrue(2 <= len(search.split()) <= 7 and 2 <= len(replies.terms(search)) <= 7, search)
                if address:
                    self.assertTrue(address.startswith(("global/", "github.com/replay/%s/" % repo)), address)
                    path = replies.PUBLIC / "memories" / (address.removeprefix("github.com/replay/") + ".md")
                    self.assertTrue(path.is_file(), address)
        issue = {s.lower() for searches in replies.SEARCHES.values() for s in searches}
        self.assertFalse(issue & {s.lower() for searches in held.values() for s in searches})


if __name__ == "__main__":
    unittest.main()
