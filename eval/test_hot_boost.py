import unittest

import hot_boost as b


def case(cid, session="s1", at="2026-01-10T12:00:00Z", memories=None, ledger=()):
    return dict(id=cid, session=session, at=at, prompt="fix the thing", memories=memories or {},
                state=dict(ledger=list(ledger), picks=0))


def cand(address, score):
    return dict(address=address, score=score, bm25=1.0, text_hash="h-" + address.rsplit("/", 1)[-1])


def result(cid, cands, injected=(), size=50, skipped=None):
    return dict(case=cid, candidates=cands, injected=list(injected), index_size=size, skipped=skipped, memories={})


def used(**counts):
    return lambda c: counts


class CountsBefore(unittest.TestCase):
    def test_a_use_on_the_case_day_is_not_counted(self):
        uses = b.as_uses({"2026-01-08": {"global/a": ["s1", "s2"]}, "2026-01-10": {"global/a": ["s3"]}})
        of = b.counts_before(uses)
        self.assertEqual(of(case("C1", at="2026-01-10T12:00:00Z")), {"global/a": 2})
        self.assertEqual(of(case("C2", at="2026-01-11T12:00:00Z")), {"global/a": 3})


class Boost(unittest.TestCase):
    def run_one(self, cands, counts, k=3, f=0.5, injected=(), size=50):
        cases = [case("C1")]
        res, items = b.boost(cases, [result("C1", cands, injected, size)], lambda c: counts, 1.5, 10, k, f)
        return res[0]["injected"], items

    def test_the_use_bar_is_k_or_more(self):
        self.assertEqual(self.run_one([cand("global/a", 1.0)], {"global/a": 3})[0], ["global/a"])
        self.assertEqual(self.run_one([cand("global/a", 1.0)], {"global/a": 2})[0], [])

    def test_the_score_floor_is_f_times_the_threshold_and_the_threshold_is_not_a_boost(self):
        self.assertEqual(self.run_one([cand("global/a", 0.75)], {"global/a": 5})[0], ["global/a"])
        self.assertEqual(self.run_one([cand("global/a", 0.74)], {"global/a": 5})[0], [])
        self.assertEqual(self.run_one([cand("global/a", 1.5)], {"global/a": 5})[0], [])

    def test_one_boost_a_prompt_the_best_score(self):
        got, items = self.run_one([cand("global/a", 0.9), cand("global/b", 1.2)], {"global/a": 9, "global/b": 3})
        self.assertEqual(got, ["global/b"])
        self.assertEqual(items, [("C1", "global/b", "h-b")])

    def test_three_lines_already_leave_no_room(self):
        full = [cand("global/x%d" % i, 2.0) for i in range(3)]
        self.assertEqual(self.run_one(full + [cand("global/a", 1.0)], {"global/a": 9},
                                      injected=[x["address"] for x in full])[1], [])

    def test_a_small_index_keeps_the_gate_closed(self):
        self.assertEqual(self.run_one([cand("global/a", 1.0)], {"global/a": 9}, size=9)[1], [])

    def test_a_session_gets_a_boosted_memory_once(self):
        cases = [case("C1"), case("C2"), case("C3", session="s2")]
        results = [result(c["id"], [cand("global/a", 1.0)]) for c in cases]
        _, items = b.boost(cases, results, lambda c: {"global/a": 4}, 1.5, 10, 3, 0.5)
        self.assertEqual([i[0] for i in items], ["C1", "C3"])


class Control(unittest.TestCase):
    def test_the_top_hot_memory_once_a_session_unless_shown(self):
        mem = {"global/a": ["ha", 0], "global/b": ["hb", 0]}
        cases = [case("C1", memories=mem), case("C2", memories=mem), case("C3", session="s2", memories=mem, ledger=["global/a"]),
                 case("C4", session="s3", memories=mem)]
        results = [result("C1", []), result("C2", []), result("C3", []), result("C4", [], injected=["global/a"])]
        _, added = b.control(cases, results, lambda c: {"global/a": 4, "global/b": 3, "global/c": 9})
        self.assertEqual(added, [("C1", "global/a", "ha")], "global/c is out of scope; C3 and C4 were shown global/a")

    def test_a_skipped_prompt_gets_nothing(self):
        _, added = b.control([case("C1", memories={"global/a": ["ha", 0]})], [result("C1", [], skipped="short")],
                             lambda c: {"global/a": 4})
        self.assertEqual(added, [])


class Metrics(unittest.TestCase):
    def test_arm_a_is_the_reference_gate_and_a_boost_adds_one_injection(self):
        cases = [case("C1")]
        results = [result("C1", [cand("global/a", 2.0), cand("global/b", 1.0)], injected=["global/a"])]
        labels = {("C1", "global/a", "h-a"): "useful", ("C1", "global/b", "h-b"): "useful"}
        results[0]["memories"] = {}
        a = b.metrics(cases, results, labels)
        self.assertEqual((a["injections"], a["useful"], a["misses"], a["false"]), (1, 1, 1, 0))
        res, items = b.boost(cases, results, lambda c: {"global/b": 3}, 1.5, 10, 3, 0.5)
        m = b.metrics(cases, res, labels)
        self.assertEqual((m["injections"], m["useful"], m["misses"]), (2, 2, 0))
        self.assertEqual(b.own(items, labels), (1, 1, 1))

    def test_the_bar(self):
        a = dict(injections=10, useful=6, misses=5, false=2)
        self.assertTrue(b.passes(a, dict(injections=11, useful=7, misses=4, false=2), (1, 1, 1)))
        self.assertFalse(b.passes(a, dict(injections=11, useful=6, misses=4, false=2), (0, 1, 1)), "precision fell")
        self.assertFalse(b.passes(a, dict(injections=10, useful=6, misses=5, false=2), (0, 0, 0)), "nothing boosted")
        self.assertFalse(b.passes(a, dict(injections=13, useful=9, misses=2, false=2), (3, 3, 5)), "boosted under 61.8%")

    def test_choose_falls_back_when_dev_is_thin(self):
        a = dict(injections=10, useful=6, misses=5, false=2)
        dev = {kf: (a, dict(injections=11, useful=7, misses=4, false=2), (1, 1, 1)) for kf in b.GRID}
        self.assertEqual(b.choose(dev), (b.FALLBACK, False))


if __name__ == "__main__":
    unittest.main()
