#!/usr/bin/env python3
import unittest

import pick_cap

DAY = pick_cap.DAY_MS


def pick(at, sid="s1", skip=None, memory=None, tokens=100, pid=None):
    return dict(event="pick", at=at, session=sid, skip=skip, memory=memory, tokens_in=tokens, tokens_out=tokens // 10,
                ms=4000, cost=0.0, prompt_id=pid or "p%d" % at)


class Windows(unittest.TestCase):
    def setUp(self):
        self.events = [pick(1), pick(2), pick(3, skip="too_big", tokens=0), pick(4, skip="error", tokens=50),
                       pick(5, skip="cap", tokens=0), pick(6, skip="cap", tokens=0),
                       dict(event="ledger_cleared", at=7, session="s1"),
                       pick(8), pick(9, skip="cap", tokens=0), pick(10, sid="s2")]

    def test_a_compact_starts_a_new_window_and_the_first_cap_line_gives_its_cap(self):
        ws = pick_cap.windows(self.events)
        self.assertEqual([(w["session"], w["calls"], len(w["capped"]), w["cap"]) for w in ws],
                         [("s1", 3, 2, 3), ("s1", 1, 1, 1), ("s2", 1, 0, None)])

    def test_a_higher_cap_lets_the_earliest_capped_prompts_through(self):
        ws = pick_cap.windows(self.events)
        self.assertEqual(pick_cap.let_through(ws, 4), (2, 0))
        self.assertEqual(pick_cap.let_through(ws, None), (3, 0))
        self.assertEqual(pick_cap.let_through(ws, 2), (1, 1))
        self.assertEqual(pick_cap.let_through(ws, 4, since=6), (1, 0))


class Ledger(unittest.TestCase):
    def test_the_ledger_holds_what_reached_the_session_since_the_last_reset_up_to_the_prompt(self):
        events = [dict(event="deliver", at=1, session="s1", memory="global/old"),
                  dict(event="ledger_cleared", at=2, session="s1"),
                  dict(event="pushed", at=3, session="s1", address="repo/record"),
                  dict(event="recall", at=4, session="s1", injected=["repo/a", "repo/b"]),
                  dict(event="hot", at=5, session="s1", memory="repo/a"),
                  dict(event="deliver", at=6, session="s2", memory="repo/other"),
                  dict(event="deliver", at=9, session="s1", memory="repo/later"),
                  dict(event="recall", at=10, session="s1", injected=["repo/same-prompt"]),
                  dict(event="recall", at=9000, session="s1", injected=["repo/next-prompt"])]
        self.assertEqual(pick_cap.ledger_at(events, "s1", 8), ["repo/record", "repo/a", "repo/b", "repo/same-prompt"])


class Draw(unittest.TestCase):
    def test_a_draw_takes_at_most_per_session_from_one_session_and_spreads_over_days(self):
        lines = [pick(d * DAY + n, sid="s%d" % d) for d in range(4) for n in range(10)]
        got = pick_cap.draw(lines, 8, 2, pick_cap.random.Random(1))
        self.assertEqual(len(got), 8)
        self.assertEqual({sum(1 for e in got if e["session"] == s) for s in ("s0", "s1", "s2", "s3")}, {2})

    def test_counts_reads_the_rates_of_live_jobs(self):
        now = 10 * DAY
        events = [pick(now - 1000, memory="repo/a"), pick(now - 900, skip="echo", memory="repo/b"),
                  pick(now - 800), pick(now - 700, skip="cap", tokens=0),
                  dict(event="deliver", at=now - 600, session="s1", memory="repo/a")]
        c = pick_cap.counts(events, now, 1)
        self.assertEqual((c["jobs"], c["chose"], c["published"], c["delivered"], c["capped"]), (3, 2, 1, 1, 1))


if __name__ == "__main__":
    unittest.main()
