import json
import os
import tempfile
import unittest
from datetime import datetime, timezone

import contradicted as c

T0 = 1_800_000_000_000  # ms, a made-up day
H = 3_600_000


def turn(at_ms, ask, reply="", tools=()):
    start = datetime.fromtimestamp(at_ms / 1000, timezone.utc)
    return dict(at=start.isoformat().replace("+00:00", "Z"), start=start, ask=ask, real=True, prompt_id=None,
                groups=[dict(text=[reply])] if reply else [], tools=list(tools))


def session(sid, turns, repo="shop", t0=None, t1=None):
    t0 = turns[0]["start"].timestamp() * 1000 if t0 is None else t0
    return dict(sid=sid, turns=turns, repo=repo, t0=t0, t1=t1 or turns[-1]["start"].timestamp() * 1000 + H, queued=[])


def pick(at, address="github.com/acme/shop/cache-flag", sid="s1"):
    return dict(kind="pick", session=sid, at=at, address=address, prompt_id=None)


class Deliveries(unittest.TestCase):
    def test_every_way_a_memory_reaches_claude_counts_and_handoffs_do_not(self):
        events = [
            dict(event="recall", at=T0, session="s1", injected=["github.com/acme/shop/a", "github.com/acme/shop/handoffs/x"]),
            dict(event="deliver", at=T0 + 1, session="s1", memory="global/b", prompt_id="p1"),
            dict(event="hot", at=T0 + 2, session="s1", memory="builtin/-proj/c"),
            dict(event="mcp", tool="recall", at=T0 + 3, session="s1", addresses=["github.com/acme/shop/d"]),
            dict(event="mcp", tool="forget", at=T0 + 4, session="s1", address="github.com/acme/shop/a"),
            dict(event="recall", at=T0 + 10 * H, session="s2", injected=["github.com/acme/shop/a"]),
        ]
        got = c.deliveries(events, T0, T0 + H)
        self.assertEqual([(d["kind"], d["address"]) for d in got],
                         [("gate", "github.com/acme/shop/a"), ("pick", "global/b"), ("hot", "builtin/-proj/c"),
                          ("mcp", "github.com/acme/shop/d")])

    def test_changes_keep_rewrites_forgets_and_rot_passes_in_time_order(self):
        events = [dict(event="dedupe", action="replace", address="m", at=5), dict(event="dedupe", action="new", address="m", at=1),
                  dict(event="mcp", tool="forget", address="m", at=3), dict(event="rot_pass", address="m", at=9),
                  dict(event="dedupe", action="reconcile", address="n", at=2)]
        self.assertEqual(c.changes(events), {"m": [(3, "forget"), (5, "rewrite"), (9, "rot_pass")], "n": [(2, "rewrite")]})


class Ties(unittest.TestCase):
    def test_an_identifier_counts_only_as_a_whole_token(self):
        self.assertEqual(c.names("run make cache-flag now", ["cache-flag"]), "cache-flag")
        self.assertIsNone(c.names("run make cache-flags now", ["cache-flag"]))

    def test_correction_words(self):
        for text in ("no, that is wrong", "that's not what I asked", "this flag no longer exists", "it doesn't work"):
            self.assertTrue(c.CORRECTION.search(text), text)
        for text in ("now add a test", "notice the flag", "go ahead"):
            self.assertFalse(c.CORRECTION.search(text), text)

    def test_a_tie_shared_by_many_sessions_is_dropped(self):
        rows = [dict(signals=[dict(kind="tool_error", tie="org/x", session="s%d" % i)]) for i in range(10)]
        rows.append(dict(signals=[dict(kind="tool_error", tie="cache-flag", session="s0"), dict(kind="rewrite", tie="address")]))
        self.assertEqual(c.prune(rows), {"org/x"})
        self.assertEqual([x["kind"] for x in rows[-1]["signals"]], ["tool_error", "rewrite"])
        self.assertEqual(rows[0]["signals"], [])


class Excerpts(unittest.TestCase):
    def test_the_excerpt_centres_on_the_tie_and_drops_the_nonce_header(self):
        text = "<system>authentic event nonces for this delivery: x1</system>\n" + "a" * 900 + " cache-flag broke " + "b" * 900
        got = c.around(text, "cache-flag", width=20)
        self.assertIn("cache-flag broke", got)
        self.assertTrue(got.startswith("...") and got.endswith("..."))
        self.assertNotIn("nonces", c.around(text, "missing", width=20))

    def test_the_log_is_read_under_the_new_repo_name(self):
        events = [dict(event="deliver", at=1, session="s1", memory="github.com/acme/old/m"),
                  dict(event="dedupe", action="replace", address="github.com/acme/old/m", at=2),
                  dict(event="dedupe", action="replace", address="github.com/acme/new/m", at=3)]
        every, changed = c.renamed_log(events, {"github.com/acme/old": "github.com/acme/new"})
        self.assertEqual([d["address"] for d in every], ["github.com/acme/new/m"])
        self.assertEqual(changed, {"github.com/acme/new/m": [(2, "rewrite"), (3, "rewrite")]})


class Windows(unittest.TestCase):
    def test_follow_ups_are_the_next_two_sessions_of_the_repo_within_seven_days(self):
        s = session("s1", [turn(T0, "start")])
        later = [session("a", [turn(T0 + 2 * H, "x")]), session("b", [turn(T0 + 3 * H, "x")]),
                 session("c", [turn(T0 + 4 * H, "x")]), session("old", [turn(T0 - H, "x")]),
                 session("far", [turn(T0 + 8 * 24 * H, "x")])]
        got = c.follow_ups(s, {"shop": [s] + later}, T0 + H)
        self.assertEqual([x["sid"] for x in got], ["a", "b"])

    def test_signals_find_a_tied_correction_a_tied_failure_and_a_rewrite(self):
        idents = ["cache-flag", "--no-cache"]
        s = session("s1", [turn(T0, "build it", reply="I will pass --no-cache as the memory says"),
                           turn(T0 + H, "no, that flag was removed"),
                           turn(T0 + 2 * H, "this is wrong in a different place")])
        nxt = session("s2", [turn(T0 + 5 * H, "deploy")])
        errors = {"s1": [], "s2": [(T0 + 5 * H + 1000, "Bash", '{"command": "make --no-cache"}', "Exit code 2 unknown flag")]}
        sig = c.signals(pick(T0 + 1000), s, [nxt], idents, [(T0 + 6 * H, "rewrite")], lambda x: errors[x["sid"]])
        self.assertEqual([(x["kind"], x["where"], x["tie"]) for x in sig],
                         [("correction", "same session", "--no-cache"), ("tool_error", "next session 1", "--no-cache"),
                          ("rewrite", "log", "address")])

    def test_the_first_correction_after_a_turn_that_used_the_memory_is_tied(self):
        s = session("s1", [turn(T0, "build it", reply="done", tools=[("Bash", dict(command="make --no-cache"))]),
                           turn(T0 + H, "no, not like that"), turn(T0 + 2 * H, "still wrong")])
        sig = c.signals(pick(T0 + 1000), s, [], ["cache-flag", "--no-cache"], [], lambda x: [])
        self.assertEqual([(x["kind"], x["tie"]) for x in sig], [("correction", "used")])

    def test_a_correction_that_names_nothing_of_the_memory_is_no_signal(self):
        s = session("s1", [turn(T0, "build it", reply="done"), turn(T0 + H, "no, use the other branch")])
        self.assertEqual(c.signals(pick(T0 + 1000), s, [], ["cache-flag"], [], lambda x: []), [])

    def test_the_contradiction_time_is_the_first_transcript_signal_else_the_delivery(self):
        row = dict(at=T0, signals=[dict(kind="rewrite", at=T0 + H), dict(kind="tool_error", at=T0 + 2 * H)])
        self.assertEqual(c.contradiction_time(row), T0 + 2 * H)
        self.assertEqual(c.contradiction_time(dict(at=T0, signals=[dict(kind="rewrite", at=T0 + H)])), T0)


class ToolErrors(unittest.TestCase):
    def test_failing_results_of_the_main_thread_only(self):
        lines = [
            dict(type="assistant", timestamp="2027-01-15T08:00:00Z", message=dict(content=[
                dict(type="tool_use", id="t1", name="Bash", input=dict(command="make --no-cache")),
                dict(type="tool_use", id="t2", name="REPL", input=dict(code="run()")),
                dict(type="tool_use", id="t3", name="Bash", input=dict(command="ls"))])),
            dict(type="user", timestamp="2027-01-15T08:00:01Z", message=dict(content=[
                dict(type="tool_result", tool_use_id="t1", is_error=True, content="Exit code 2"),
                dict(type="tool_result", tool_use_id="t2", content=[dict(type="text", text="out\n[exit 1]")]),
                dict(type="tool_result", tool_use_id="t3", content="a.txt")])),
            dict(type="user", isSidechain=True, timestamp="2027-01-15T08:00:02Z", message=dict(content=[
                dict(type="tool_result", tool_use_id="t3", is_error=True, content="boom")])),
        ]
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "s1.jsonl")
            with open(path, "w") as fh:
                fh.writelines(json.dumps(o) + "\n" for o in lines)
            got = c.tool_errors(path)
        self.assertEqual([(name, text) for _, name, _, text in got], [("Bash", "Exit code 2"), ("REPL", "out\n[exit 1]")])


class FixesAndRepeats(unittest.TestCase):
    def test_the_first_change_after_the_contradiction_is_the_fix(self):
        self.assertEqual(c.fix_after("github.com/acme/shop/m", T0, [(T0 - 1, "rewrite"), (T0 + H, "forget")], "/x"),
                         (T0 + H, "forget"))

    def test_a_gone_file_with_no_logged_change_was_deleted_at_an_unknown_time(self):
        self.assertEqual(c.fix_after("github.com/acme/shop/m", T0, [], None), (None, "deleted"))

    def test_a_newer_updated_line_is_a_fix(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "m.md")
            with open(path, "w") as fh:
                fh.write("---\nname: m\nsource: s1 2027-01-15T08:00:00Z\nupdated: s3 2027-01-16T08:00:00Z\n---\n\nbody\n")
            at, how = c.fix_after("github.com/acme/shop/m", c.ms("2027-01-15T09:00:00Z"), [], path)
            self.assertEqual((at, how), (c.ms("2027-01-16T08:00:00Z"), "updated"))
            self.assertEqual(c.fix_after("github.com/acme/shop/m", c.ms("2027-01-17T00:00:00Z"), [], path), (None, None))

    def test_repeats_are_deliveries_after_the_contradiction_and_before_the_fix(self):
        every = [pick(T0 - H), pick(T0 + H, sid="s2"), pick(T0 + 2 * H, sid="s2"), pick(T0 + 3 * H, sid="s3"),
                 pick(T0 + 2 * H, address="global/other")]
        self.assertEqual(c.repeats("github.com/acme/shop/cache-flag", T0, T0 + 2.5 * H, every), (2, 1))
        self.assertEqual(c.repeats("github.com/acme/shop/cache-flag", T0, None, every), (3, 2))

    def test_agreement(self):
        pairs = [("contradicted", "contradicted"), ("not_tested", "confirmed"), ("confirmed", "contradicted")]
        self.assertEqual(c.agreement(pairs), dict(n=3, exact=1, contradicted_or_not=2))


class Sessions(unittest.TestCase):
    def test_skip_reasons(self):
        real = [turn(T0, "hi")]
        self.assertEqual(c.skip_reason("/p/-private-tmp-claude-501-x/s.jsonl", dict(cwd="/private/tmp/claude-501/x", turns=real)), "tmp_claude")
        self.assertEqual(c.skip_reason("/p/-Users-a--monot-eval-run/s.jsonl", dict(cwd="/Users/a/.monot/eval/run", turns=real)), "eval_run")
        self.assertEqual(c.skip_reason("/p/-Users-a-shop/s.jsonl", dict(cwd="/Users/a/shop", turns=real, entrypoint="sdk-py")), "sdk")
        self.assertIsNone(c.skip_reason("/p/-Users-a-shop/s.jsonl", dict(cwd="/Users/a/shop", turns=real)))


class Secrets(unittest.TestCase):
    TOKEN = "ghp_" + "Zq8Xw3Kp9Lm2Nv7Bc4Rt6Yh1Jd5Fg0Sa3Ew8"  # made up

    def test_files_get_no_secret(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "rows.jsonl")
            c.write_jsonl(path, [dict(id="c1", signals=[dict(call="export GH_TOKEN=" + self.TOKEN)])])
            with open(path) as fh:
                text = fh.read()
        self.assertNotIn(self.TOKEN, text)
        self.assertIn("[REDACTED:", text)

    def test_jev_gets_no_secret(self):
        import judge
        sent = []
        real, judge.ask = judge.ask, lambda state, questions: sent.append(state) or {q: dict(choice="none") for q in questions}
        try:
            c.jev_ask(dict(id="c1", memory="use the cache flag", at=T0, kind="pick"), [dict(call="curl -H 'Authorization: token %s'" % self.TOKEN)])
        finally:
            judge.ask = real
        self.assertNotIn(self.TOKEN, json.dumps(sent))

    def test_a_secret_is_redacted_before_the_cut(self):
        call = "x" * 1960 + " GH_TOKEN=" + self.TOKEN
        lines = [dict(type="assistant", timestamp="2027-01-15T08:00:00Z", message=dict(content=[
                     dict(type="tool_use", id="t1", name="Bash", input=dict(command=call))])),
                 dict(type="user", timestamp="2027-01-15T08:00:01Z", message=dict(content=[
                     dict(type="tool_result", tool_use_id="t1", is_error=True, content="Exit code 1")]))]
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "s1.jsonl")
            with open(path, "w") as fh:
                fh.writelines(json.dumps(o) + "\n" for o in lines)
            (_, _, got, _), = c.tool_errors(path)
        self.assertNotIn(self.TOKEN[:12], got)


if __name__ == "__main__":
    unittest.main()
