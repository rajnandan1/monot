import unittest
from collections import Counter

import demote_replay as d
import hot_boost as b


def case(cid="C1", at="2026-01-10T12:00:00Z", prompt="fix the export totals now"):
    return dict(id=cid, at=at, prompt=prompt)


def cand(address, score=2.0):
    return dict(address=address, score=score, text_hash="h")


def recall(day, *addresses):
    from datetime import datetime
    at = int(datetime.fromisoformat(day + "T12:00:00+00:00").timestamp() * 1000)
    return dict(event="recall", at=at, injected=list(addresses), candidates=[dict(address=a) for a in addresses])


def never(log, uses, bar, at="2026-01-10T12:00:00Z"):
    return d.never_used_of(d.delivered_days(log), b.counts_before(b.as_uses(uses)), bar)(case(at=at))


class NeverUsed(unittest.TestCase):
    LOG = [recall("2026-01-07", "global/a")] * 2 + [recall("2026-01-08", "global/a")]

    def test_the_bar_is_d_or_more_deliveries(self):
        self.assertEqual(never(self.LOG, {}, 3), {"global/a"})
        self.assertEqual(never(self.LOG, {}, 4), set())

    def test_one_earlier_yes_keeps_the_memory(self):
        self.assertEqual(never(self.LOG, {"2026-01-08": {"global/a": ["s1"]}}, 3), set())

    def test_the_case_day_counts_neither_a_delivery_nor_a_yes(self):
        self.assertEqual(never(self.LOG, {}, 3, at="2026-01-08T12:00:00Z"), set())
        self.assertEqual(never(self.LOG, {"2026-01-10": {"global/a": ["s1"]}}, 3), {"global/a"})

    def test_a_delivered_pick_counts_and_a_push_does_not(self):
        log = self.LOG + [dict(recall("2026-01-08"), event="deliver", memory="global/a"),
                          dict(recall("2026-01-08"), event="push", memory="global/a")]
        self.assertEqual(never(log, {}, 4), {"global/a"})
        self.assertEqual(never(log, {}, 5), set())


class Identifier(unittest.TestCase):
    def share(self, prompt, description, stem="a"):
        return d.shares_identifier(prompt, "global/" + stem, "---\nname: n\ndescription: %s\n---\n\nbody ABC-99" % description)

    def test_ticket_pr_and_path(self):
        self.assertTrue(self.share("why does ABC-77 fail", "Totals round since ABC-77"))
        self.assertTrue(self.share("review PR 345 again please", "see pull/345"))
        self.assertTrue(self.share("open src/export.py:12 for me", "the writer is app/src/export.py"))
        self.assertTrue(self.share("read @docs/plan.md first please", "docs/plan.md holds it"))

    def test_the_body_a_short_number_and_a_slash_command_name_do_not_count(self):
        self.assertFalse(self.share("why does ABC-99 fail", "totals"))
        self.assertFalse(self.share("see #12 for the totals", "fixed in #12"))
        self.assertFalse(self.share("/ABC-77 totals", "ABC-77"))


class Demote(unittest.TestCase):
    def run_one(self, cands, injected, never_set, saved_by=()):
        results = [dict(candidates=cands, injected=injected)]
        return d.demote([case()], results, lambda c: never_set, lambda c, x: x["address"] in saved_by, 1.5)

    def test_a_never_used_injection_is_dropped_unless_the_identifier_rule_passes_it(self):
        cands = [cand("global/a"), cand("global/b"), cand("global/c")]
        out, dropped, saved, _ = self.run_one(cands, ["global/a", "global/b", "global/c"], {"global/a", "global/b"},
                                              saved_by={"global/b"})
        self.assertEqual(out[0]["injected"], ["global/b", "global/c"])
        self.assertEqual([x["address"] for _, x in dropped], ["global/a"])
        self.assertEqual(saved, 1)

    def test_an_injection_under_the_threshold_came_by_identifier_and_stays(self):
        out, dropped, _, _ = self.run_one([cand("global/a", 1.0)], ["global/a"], {"global/a"})
        self.assertEqual((out[0]["injected"], dropped), (["global/a"], []))

    def test_a_passing_candidate_left_out_is_counted_as_waiting(self):
        self.assertEqual(self.run_one([cand("global/a"), cand("global/b")], ["global/a"], {"global/a"})[3], 1)


class Funnel(unittest.TestCase):
    def test_met_over_the_threshold_and_injected(self):
        results = [dict(candidates=[cand("global/a", 1.0), cand("global/b"), cand("global/c")], injected=["global/b"])]
        self.assertEqual(d.funnel([case()], results, lambda c: {"global/a", "global/b"}, 1.5), (2, 1, 1))


class Bar(unittest.TestCase):
    A = dict(injections=10, useful=5, misses=4, false=3)

    def test_a_noise_drop_passes(self):
        self.assertTrue(d.passes(self.A, dict(self.A, injections=9, false=2), Counter(noise=1)))

    def test_a_useful_drop_adds_a_miss_and_fails(self):
        self.assertFalse(d.passes(self.A, dict(injections=4, useful=4, misses=5, false=0), Counter(useful=1, noise=5)))

    def test_no_drop_fails(self):
        self.assertFalse(d.passes(self.A, self.A, Counter()))


if __name__ == "__main__":
    unittest.main()
