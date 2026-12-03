#!/usr/bin/env python3
import json
import os
import shutil
import tempfile
import unittest
from datetime import datetime, timezone

import history_check as hc

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BINARY = os.path.join(REPO, "target", "release", "monot")


def line(ts, kind, text):
    content = text if kind == "user" else [dict(type="text", text=text)]
    return json.dumps(dict(type=kind, timestamp=ts, gitBranch="main", cwd="/w/app", message=dict(content=content))) + "\n"


def text(path):
    with open(path) as fh:
        return fh.read()


def at(s):
    return datetime.fromisoformat(s.replace("Z", "+00:00")).astimezone(timezone.utc)


class QueryRule(unittest.TestCase):
    def test_identifiers_first_then_key_words(self):
        q = hc.query_of("Can you check why ABC-12 fails in src/export.py and what the walrus header does?")
        self.assertEqual(q, "ABC-12 src/export.py check fails walrus header")

    def test_a_slash_command_keeps_its_arguments_only(self):
        self.assertEqual(hc.query_of("/review the heron exporter"), "heron exporter")

    def test_terms_are_capped_and_unique(self):
        q = hc.query_of(" ".join("word%s" % c for c in "abcdefghijklmnop") + " worda")
        self.assertEqual(len(q.split()), hc.MAX_TERMS)
        self.assertEqual(len(set(q.split())), hc.MAX_TERMS)

    def test_backticks_and_stop_words_go(self):
        self.assertEqual(hc.query_of("please look at `make_header` there"), "make_header")
        self.assertEqual(hc.query_of("ok?"), "")


class Hits(unittest.TestCase):
    def test_hits_keep_rank_turn_and_skip(self):
        text = ("A turn 3 2026-01-10T08:00:00Z feat/walrus skip 57: ...the walrus: header [tool] Bash x\n"
                "B turn 0 no-time no-branch: [user] walrus")
        self.assertEqual(hc.parse_hits(text), [
            dict(session="A", turn=3, at="2026-01-10T08:00:00Z", skip=57, snippet="...the walrus: header [tool] Bash x"),
            dict(session="B", turn=0, at="no-time", skip=0, snippet="[user] walrus")])
        self.assertEqual(hc.parse_hits("No turn matches in 4 sessions."), [])


class AsOfWorld(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.real = os.path.join(self.tmp, "real", "-w-app")
        os.makedirs(self.real)
        self.addCleanup(shutil.rmtree, self.tmp)

    def transcript(self, sid, lines):
        path = os.path.join(self.real, sid + ".jsonl")
        with open(path, "w") as fh:
            fh.writelines(lines)
        return path

    def test_the_world_holds_what_was_on_disk_and_never_writes_through(self):
        done = self.transcript("A", [line("2026-01-10T08:00:00Z", "user", "walrus"), line("2026-01-10T08:01:00Z", "assistant", "ok")])
        running = self.transcript("B", [line("2026-01-10T08:00:00Z", "user", "heron"), '{"type":"summary"}\n',
                                        line("2026-01-10T09:00:00Z", "user", "later")])
        later = self.transcript("C", [line("2026-01-10T09:30:00Z", "user", "ibis")])
        before = {p: text(p) for p in (done, running, later)}
        w = hc.World(os.path.join(self.tmp, "user"), {p: hc.stamps(p) for p in (done, running, later)})
        self.assertEqual(hc.stamps(running), (at("2026-01-10T08:00:00Z"), at("2026-01-10T09:00:00Z")))

        w.at(at("2026-01-10T08:30:00Z"))
        self.assertTrue(os.path.samefile(w.path(done), done))
        self.assertEqual(text(w.path(running)), before[running].rsplit("\n", 2)[0] + "\n")
        self.assertFalse(os.path.exists(w.path(later)))

        w.at(at("2026-01-10T10:00:00Z"), drop={"A"})
        self.assertFalse(os.path.exists(w.path(done)))
        self.assertTrue(os.path.samefile(w.path(running), running))
        self.assertTrue(os.path.exists(w.path(later)))

        w.at(at("2026-01-10T08:00:30Z"))
        self.assertFalse(os.path.samefile(w.path(running), running), "a link going back in time is replaced by a copy")
        self.assertEqual(text(w.path(running)), before[running].rsplit("\n", 2)[0] + "\n")
        self.assertEqual({p: text(p) for p in before}, before, "a real transcript changed")


class Reference(unittest.TestCase):
    def test_memory_recall_numbers_come_from_the_run_report(self):
        run = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, run)
        with open(os.path.join(run, "report.md"), "w") as fh:
            fh.write("| all | 50% (1/2, 9–91%) | 0% (0/2, 0–66%) | x | y |\n"
                     "- Pairs whose new session got a push by its third real prompt: 100% (2/2, 34–100%); first\n")
        self.assertEqual(hc.reference(run), dict(carried="50% (1/2, 9–91%)", builtin="0% (0/2, 0–66%)",
                                                 push="100% (2/2, 34–100%)"))


class Misses(unittest.TestCase):
    def test_a_miss_is_useful_and_not_injected(self):
        cases = [dict(id="D1"), dict(id="D2")]
        cand = lambda a: dict(address=a, text_hash=a + "h")
        results = [dict(candidates=[cand("x"), cand("y"), cand("z")], injected=["x"]), dict(candidates=[cand("x")], injected=[])]
        labels = {("D1", "x", "xh"): "useful", ("D1", "y", "yh"): "useful", ("D1", "z", "zh"): "noise",
                  ("D2", "x", "xh"): "partly"}
        self.assertEqual([(c["id"], x["address"]) for c, _, x in hc.misses(cases, results, labels)], [("D1", "y")])


@unittest.skipUnless(os.access(BINARY, os.X_OK), "no release binary; run cargo build --release")
class ThroughTheBinary(unittest.TestCase):
    def test_a_search_then_a_read_over_stdio(self):
        tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, tmp)
        real = os.path.join(tmp, "real", "-w-app")
        os.makedirs(real)
        paths = []
        for sid, ts, text in (("A", "2026-01-10T08:00:00Z", "Why does the walrus export fail?"),
                              ("B", "2026-01-11T08:00:00Z", "Rename the walrus table.")):
            paths.append(os.path.join(real, sid + ".jsonl"))
            with open(paths[-1], "w") as fh:
                fh.writelines([line(ts, "user", text), line(ts, "assistant", "Done.")])
        w = hc.World(os.path.join(tmp, "user"), {p: hc.stamps(p) for p in paths})
        w.at(at("2026-01-11T00:00:00Z"))
        env = dict(PATH=os.environ.get("PATH", ""), HOME=w.root, MONOT_HOME=os.path.join(tmp, "monot"))
        srv = hc.Server(BINARY, env, tmp)
        try:
            got = hc.lookup(srv, hc.query_of("walrus export"), "all", 1)
        finally:
            srv.close()
        self.assertIsNone(got["error"])
        self.assertEqual([x["session"] for x in got["hits"]], ["A"], "B started after the cut")
        self.assertIn("Why does the walrus export fail?", got["windows"][0])
        self.assertEqual(got["search_chars"], len(got["search"]))


if __name__ == "__main__":
    unittest.main()
