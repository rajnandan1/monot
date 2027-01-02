#!/usr/bin/env python3
import glob
import http.server
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
import unittest.mock
from datetime import datetime, timezone

import harness

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def user(ts, text, branch, cwd="/w/app", entry="cli"):
    return dict(type="user", timestamp=ts, cwd=cwd, gitBranch=branch, entrypoint=entry,
                message=dict(role="user", content=text))


def said(ts, text, branch, mid):
    return dict(type="assistant", timestamp=ts, gitBranch=branch,
                message=dict(id=mid, role="assistant", content=[dict(type="text", text=text)]))


def attached(ts, **attachment):
    return dict(type="attachment", timestamp=ts, attachment=attachment)


EARLIER = [
    user("2026-01-05T10:00:00Z", "Build ABC-12 so exports stop failing on empty rows", "feat-a"),
    said("2026-01-05T10:01:00Z", "Plan: edit src/export.py first.", "feat-a", "m1"),
    user("2026-01-05T10:10:00Z", "run the tests and open the PR please", "feat-a"),
    said("2026-01-05T10:11:00Z", "Opened PR #345 at commit abc1234def; touched /w/app/src/export.py. Next: ABC-12 review.",
         "feat-a", "m2"),
    user("2026-01-05T10:12:00Z", "<command-name>/effort</command-name>\n<command-args>max</command-args>", "feat-a"),
    user("2026-01-05T10:12:01Z", "<local-command-stdout>Set effort level to max</local-command-stdout>", "feat-a"),
]
NEW = [
    attached("2026-01-05T10:30:00Z", type="instructions",
             files=[dict(path="/m/MEMORY.md", type="AutoMem", content="- ABC-12 exports: see PR #345")]),
    user("2026-01-05T10:30:01Z", "<command-name>/implement</command-name>\n<command-args>continue the export work</command-args>",
         "feat-a"),
    said("2026-01-05T10:30:05Z", "On it.", "feat-a", "m3"),
    user("2026-01-05T10:40:00Z", "check src/export.py again", "feat-a"),
    said("2026-01-05T10:41:00Z", "Done.", "feat-a", "m4"),
    user("2026-01-05T10:50:00Z", "<task-notification><task-id>t1</task-id></task-notification>", "feat-a"),
    said("2026-01-05T10:51:00Z", "Noted.", "feat-a", "m5"),
]
HOP = [
    user("2026-01-06T09:00:00Z", "fix the flaky export test", "feat-a"),
    said("2026-01-06T09:01:00Z", "Fixed.", "feat-a", "m6"),
    user("2026-01-06T09:10:00Z", "ok", "feat-a"),
    said("2026-01-06T09:11:00Z", "Switched.", "feat-b", "m7"),
    user("2026-01-06T09:20:00Z", "now work on the imports for feat-b", "feat-b"),
    said("2026-01-06T09:21:00Z", "Working on src/imports.py.", "feat-b", "m8"),
]
LATER = [
    user("2026-01-07T09:00:00Z", "keep going on the export fix", "feat-a"),
    said("2026-01-07T09:01:00Z", "Going.", "feat-a", "m10"),
    user("2026-01-07T09:10:00Z", "add a test for src/export.py", "feat-a"),
    said("2026-01-07T09:11:00Z", "Added.", "feat-a", "m11"),
]
HEADLESS = [
    user("2026-01-05T11:00:00Z", "Use the judge skill with the scope battery", "", "/private/tmp/claude-1/x/scratchpad",
         "sdk-cli"),
    attached("2026-01-05T11:00:01Z", type="relevant_memories", memories=[]),
    said("2026-01-05T11:00:02Z", "Verdict: fine.", "", "m9"),
]
ELIGIBLE = {("earlier", "2026-01-05T10:00:00Z"), ("earlier", "2026-01-05T10:10:00Z"), ("new", "2026-01-05T10:30:01Z"),
            ("new", "2026-01-05T10:40:00Z"), ("hop", "2026-01-06T09:00:00Z"), ("hop", "2026-01-06T09:20:00Z"),
            ("later", "2026-01-07T09:00:00Z"), ("later", "2026-01-07T09:10:00Z")}
INDEX = "- ABC-12 exports\n- see PR #345\n"


def temp_dir(case, **kw):
    """A temporary folder that goes when the test `case` ends."""
    path = tempfile.mkdtemp(**kw)
    case.addCleanup(shutil.rmtree, path, ignore_errors=True)
    return path


class HarnessTest(unittest.TestCase):
    def setUp(self):
        tmp = temp_dir(self)
        harness.PROJECTS, harness.EVAL, harness.CASES = os.path.join(tmp, "projects"), os.path.join(tmp, "eval"), 4
        for sid, lines in (("earlier", EARLIER), ("new", NEW), ("hop", HOP), ("later", LATER), ("headless", HEADLESS)):
            os.makedirs(os.path.join(harness.PROJECTS, "-w-app"), exist_ok=True)
            with open(os.path.join(harness.PROJECTS, "-w-app", sid + ".jsonl"), "w") as fh:
                fh.writelines(json.dumps(o) + "\n" for o in lines)
        os.makedirs(os.path.join(harness.PROJECTS, "-w-app", "memory"))
        with open(os.path.join(harness.PROJECTS, "-w-app", "memory", "MEMORY.md"), "w") as fh:
            fh.write(INDEX)
        os.makedirs(harness.EVAL)
        with open(os.path.join(harness.EVAL, "appendix-a.jsonl"), "w") as fh:
            fh.write(json.dumps(dict(id="A00", session="headless", at="2026-01-05T11:00:00Z")) + "\n")

    def report(self, binary, **kw):
        harness.report(binary=binary, **kw)
        [path] = glob.glob(os.path.join(harness.EVAL, "runs", "*", "report.md"))
        with open(path) as fh:
            text = fh.read()
        os.remove(path)
        return text

    def test_checkout_uses_a_real_commit(self):
        with tempfile.TemporaryDirectory() as folder:
            os.makedirs(os.path.join(folder, ".git", "refs", "heads"))
            harness.checkout(folder, "feat/a")
            harness.checkout(folder, "feat/b")
            for branch in ("feat/a", "feat/b"):
                subprocess.run(["git", "cat-file", "-e", "refs/heads/%s^{commit}" % branch], cwd=folder, check=True)

    def replay_branches(self, branches, cwd="/w/app"):
        path = os.path.join(harness.PROJECTS, "-w-app", "tasks.jsonl")
        with open(path, "w") as fh:
            for i, branch in enumerate(branches):
                ts = "2026-01-05T10:%02d:00Z" % i
                print(json.dumps(user(ts, "Check ABC-12" if not i else "Check the import", branch, cwd)), file=fh)
                print(json.dumps(said(ts, "Done in commit abc1234def.", branch, str(i))), file=fh)
        s = dict(harness.scan(path), repo="example")
        later = dict(harness.scan(os.path.join(harness.PROJECTS, "-w-app", "new.jsonl")), repo="example", cwd=cwd)
        for turn in later["turns"]:
            turn.update(branch_start=branches[-1], branch_end=branches[-1], ask="Check commit abc1234def")
        pushes, _, events, records = harness.replay(harness.BINARY, [s, later], snapshot=[("tasks", "new")])
        self.assertFalse([e for e in events if e["event"] == "error"])
        return pushes, [e["renamed"] for e in events if e["event"] == "hop"], records["new"]

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_replay_recalls_a_transcript_commit(self):
        pushes, _, _ = self.replay_branches(["feat/a"])
        self.assertEqual(pushes["new"][0]["how"], "identifier")

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_replay_renames_the_placeholder_at_the_next_prompt(self):
        _, moves, record = self.replay_branches(["orca/tmp", "feat/a"], "/w/orca/workspaces/app/tmp")
        self.assertEqual(moves, [True])
        self.assertIn("ABC-12", record)

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_replay_keeps_the_first_ordinary_switch_separate(self):
        for cwd in ("/w/app", "/w/orca/workspaces/app/tmp"):
            with self.subTest(cwd=cwd):
                _, moves, record = self.replay_branches(["feat/a", "feat/b"], cwd)
                self.assertEqual(moves, [False])
                self.assertNotIn("ABC-12", record)
                self.assertIn("branch: feat/b\n", record)

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_replay_drops_conflicting_scratch_branches(self):
        _, moves, _ = self.replay_branches(["orca/tmp", "feat/a", "feat/a/topic", "feat/a"],
                                          "/w/orca/workspaces/app/tmp")
        self.assertEqual(moves, [True, False, False])

    def test_freeze_then_report(self):
        harness.freeze()
        cases = harness.read(os.path.join(harness.EVAL, "cases.jsonl"))
        self.assertEqual([c["id"] for c in cases], ["A00", "D001", "D002", "D003"])
        self.assertEqual(cases[0]["prompt"], "Use the judge skill with the scope battery")
        self.assertTrue({(c["session"], c["at"]) for c in cases[1:]} <= ELIGIBLE)
        pairs = harness.read(os.path.join(harness.EVAL, "pairs.jsonl"))
        self.assertEqual([(p["earlier"], p["new"], p["rule"]) for p in pairs],
                         [("earlier", "new", "branch"), ("hop", "later", "branch")])
        self.assertEqual(pairs[0]["final_state"], dict(tickets=["ABC-12"], prs=["345"], commits=["abc1234def"],
                                                       paths=["src/export.py"]))
        harness.freeze()
        self.assertEqual(harness.read(os.path.join(harness.EVAL, "cases.jsonl")), cases)
        self.assertEqual(harness.read(os.path.join(harness.EVAL, "pairs.jsonl")), pairs)
        report = self.report("/nonexistent/monot")
        for row in ("| tickets | not replayed | 100% (1/1,", "| PR numbers | not replayed | 100% (1/1,",
                    "| commits | not replayed | 0% (0/1,", "| paths | not replayed | 0% (0/1,",
                    "| all | not replayed | 50% (2/4, 15–85%) | not replayed | 25% (1/4,", "| branch | 1 | not replayed | 50% (2/4,",
                    "`relevant_memories` attachment: 1: headless.", "lower bound is 40% (2/5, 12–77%)",
                    "Largest of 1 `MEMORY.md` files: %d bytes, 2 lines." % len(INDEX)):
            self.assertIn(row, report)

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_replay_through_the_binary(self):
        harness.freeze()
        report = self.report(harness.BINARY)
        for row in ("| all | 100% (4/4, 51–100%) | 50% (2/4, 15–85%) | 100% (4/4,", "| branch | 1 | 100% (4/4,",
                    "read when the new session started (the writer alone, before the push rule): 100% (4/4,",
                    "first push at prompt 1: 0, 2: 1, 3: 0.", "3 pushes in 3 sessions of 4", "Right, by ticket 13's test",
                    "the session shares an alias with the record, or does 2 or more real turns on its branch): 67% (2/3,",
                    "By route: settle 3.", "Right by route: settle 2 right, 1 wrong, 0 unjudged.",
                    "The test cannot judge the 0 sibling and file pushes, so it leaves them out.",
                    "Handoff pairs whose two sessions have different repo identities: 0, 0 of them measured.",
                    "Late pushes, after a turn on the push's branch edited a file or ran `git commit`: 0% (0/3,",
                    "Live pushes by route, in the recall log: none.",
                    "At real prompt 1: 0, 2: 3, 3: 0, later: 0.", "Binary errors in the replay: none."):
            self.assertIn(row, report)
        self.assertNotIn("picks on", report)
        home = os.path.dirname(harness.EVAL)
        with open(os.path.join(home, "extract.toml"), "w") as fh:
            fh.write('provider = "claude-code"\nmodel = "made-up"\n')
        os.makedirs(os.path.join(home, "global"))
        with open(os.path.join(home, "global", "kiwi.md"), "w") as fh:  # with no memory to list, a pick job makes no call
            fh.write("---\nname: kiwi\ndescription: Kiwis are green\nmetadata:\n  type: project\n  source: made-up 2026-01-01T00:00:00Z\n---\n\n"
                     "Kiwis are green.\n")
        fake = temp_dir(self)
        with open(os.path.join(fake, "claude"), "w") as fh:
            fh.write("#!/bin/sh\nexit 1\n")
        os.chmod(os.path.join(fake, "claude"), 0o755)
        with unittest.mock.patch.dict(os.environ, MONOT_HOME=home, PATH=fake + ":/usr/bin:/bin"):
            report = self.report(harness.BINARY, picks=True)
        for row in ("process start included, with picks on: each prompt starts "
                    "the pick job, against a made-up provider that cannot answer: p50",
                    "Picks with a memory: 0; dropped: none; injected: 0.", "Errors: 4 (4 × claude exit 1).",
                    "Cost of the pick lines: $0.00.",
                    "searched cases, process start included, with picks on: p50"):
            self.assertIn(row, report)

    def test_judge_reads_the_reply_end_and_the_indexed_body(self):
        import judge
        s = harness.scan(os.path.join(harness.PROJECTS, "-w-app", "new.jsonl"))
        self.assertEqual(harness.reply_before(s, "2026-01-05T10:40:00Z"), "On it.")
        self.assertEqual(harness.reply_before(s, "2026-01-05T10:30:01Z"), "", "the session's first prompt has no reply")
        reply = "x" * 5000 + "Options: 1. retry the export, 2. skip empty rows."
        with unittest.mock.patch.object(judge, "ask", side_effect=lambda state, q: {k: dict(choice="useful") for k in q}) as ask:
            got = judge.label_texts("let us do 1", ["which fix?"], {"m1": "a" * 5000}, reply)
        state = ask.call_args[0][0]
        self.assertEqual(got["m1"][0], "useful")
        self.assertEqual((len(state["memories"]["m1"]), len(state["last_reply"])), (4096, 4000))
        self.assertTrue(state["last_reply"].endswith("2. skip empty rows."), "a long reply keeps its end")
        texts = ["ABC-12 is open." + "x" * 5000] + ["memory %d" % i for i in range(6)]
        with unittest.mock.patch.object(judge, "ask", side_effect=lambda state, q: {
                k: dict(noul=0.9 if "open" in state["memories"][k] else 0.2) for k in q}) as ask:
            self.assertEqual(judge.says("Does it say that ABC-12 is open?", texts), [0.9] + [0.2] * 6)
        (first, questions), _ = ask.call_args_list[0]
        self.assertEqual((ask.call_count, len(first["memories"]), len(first["memories"]["m1"])), (2, 5, 4096))
        self.assertEqual(questions["m1"]["instructions"], "Read `memories.m1`. Does it say that ABC-12 is open?")

    def test_an_identifier_inside_a_longer_one_is_lacked(self):
        prompt = "see ABC-123, src/a.py_old, x/y-z and /w/src/b.py; also aa/aa/aab"
        ids = ["ABC-12", "src/a.py", "x/y", "src/b.py", "ABC-123", "aa/aa"]
        self.assertEqual(harness.lacked(ids, prompt), ["ABC-12", "src/a.py", "x/y"])
        self.assertEqual(harness.lacked(["aa/aa"], "aa/aa/aa."), [], "an overlapping occurrence holds it")
        self.assertEqual(harness.lacked(["`drop_empty`", "src/a.py.", "`kiwi.mode`"], "drop_empty in src/a.py, kiwi.mode"), [],
                         "the line's backticks and the dot of its sentence are no part of the identifier")

    def test_level_two_metrics(self):
        cases = [dict(id="C1", session="new", at="2026-01-05T10:40:00Z", prompt="check src/export.py again", repo="github.com/x/app"),
                 dict(id="C2", session="new", at="2026-01-05T10:30:01Z", prompt="/implement continue the export work", repo=None)]
        mem = os.path.join(harness.EVAL, "m.md")
        with open(mem, "w") as fh:
            fh.write("---\nname: m\ndescription: Exports fail on empty rows\nmetadata:\n  type: project\n---\n\n"
                     "See src/export.py and ABC-12 at abc1234def. %s\n" % ("x " * 120))
        cand = lambda a, s: dict(address=a, score=s, text_hash="h", rot=None)
        results = [dict(case="C1", ms=1.0, terms=3, index_size=12, blind=False, skipped=None, errors=[], dropped={},
                        candidates=[cand("builtin/-w-app/m", 6.0), cand("builtin/-w-app/n", 5.0), cand("builtin/-w-app/o", 1.0)],
                        injected=["builtin/-w-app/m", "builtin/-w-app/n"], memories={"builtin/-w-app/m": mem}),
                   dict(case="C2", ms=2.0, terms=2, index_size=9, blind=False, skipped=None, errors=[], dropped={"rot": 1},
                        candidates=[cand("builtin/-w-app/n", 5.5)], injected=["builtin/-w-app/n"], memories={})]
        labels = harness.label_candidates(cases, results, {}, lambda c, todo, memories, earlier, reply: [
            dict(case=c["id"], address=x["address"], text_hash=x["text_hash"], judge="test", at="", note={},
                 label="useful" if x["address"].endswith("/m") else "noise") for x in todo])
        self.assertEqual(labels[("C1", "builtin/-w-app/m", "h")], "useful")
        self.assertEqual(len(harness.read(os.path.join(harness.EVAL, "labels.jsonl"))), 4)
        self.assertEqual(harness.label_candidates(cases, results, {}, None), labels)
        m = harness.gate_metrics(cases, results, labels)
        self.assertEqual((m["injections"], m["useful"], m["misses"], m["false"], m["cases"]), (3, 1, 0, 1, 2))
        self.assertEqual(dict(m["kinds"]), {"builtin project": 1, "builtin ?": 2})
        m = harness.gate_metrics(cases, results, labels, gate=5.5)
        self.assertEqual((m["injections"], m["useful"], m["misses"], m["false"]), (2, 1, 0, 1))
        m = harness.gate_metrics(cases, results, labels, gate=5.5, min_rows=10)
        self.assertEqual((m["injections"], m["useful"], m["misses"], m["false"]), (1, 1, 0, 0), "C2's 9 rows keep the gate closed")
        rows, (best_threshold, best), met = harness.sweep(cases, results, labels, 10)
        self.assertFalse(met)
        self.assertEqual(best_threshold, 6.0)
        self.assertEqual((best["injections"], best["useful"]), (1, 1))
        self.assertEqual(dict(rows)[0.0]["injections"], 3, "only C1's 3 candidates")
        threshold, min_rows = harness.binary_gate()
        self.assertTrue(threshold > 0 and min_rows > 0)
        self.assertEqual(harness.line_idents(mem), ["src/export.py", "ABC-12", "abc1234def"])
        self.assertEqual(harness.rot_of(mem, "/nonexistent"), "all")
        self.assertEqual(harness.slug("/Users/x/Code/app.v2"), "-Users-x-Code-app-v2")
        sessions, _ = harness.load()
        by_sid = {s["sid"]: s for s in sessions}
        self.assertTrue(harness.used_signal(cases[0], by_sid["new"], mem, "builtin/-w-app/m") is False)
        self.assertTrue(harness.used_signal(cases[0], by_sid["new"], mem, "builtin/-w-app/Done"), "the turn names the file name")
        self.assertTrue(harness.used_signal(cases[0], by_sid["new"], mem, "builtin/-w-app/Don") is False, "a part of a word")
        self.assertTrue(harness.repeats(["src/export.rs."], "read /w/src/export.rs"), "the dot of the line's sentence")
        self.assertFalse(harness.repeats(["_/.", "`...`"], "__pycache__/ and `...`"), "no letter or digit is left")
        lines, best_threshold = harness.level2_lines(cases, results, labels, by_sid, (5.5, 10))
        text = "\n".join(lines)
        for row in ("Searched: 2.", "Candidates: 4 over 2 cases", "Labels: useful 1, partly 0, noise 3, unlabeled 0.",
                    "At the binary's gate (5.50 and above, in an index of 10 rows or more), injections 3 on 2 cases: "
                    "precision 33% (1/3, 6–79%), misses 0, false injections 33% (1/3, 6–79%)",
                    "| builtin project | 1 | 1 | 100% (1/1, 21–100%) |", "injected in an index of 10 rows or more",
                    "| 6.00 (best threshold) | 1 | 1 | 100% (1/1, 21–100%) | 0 | 0 |", "| 0.00 | 3 | 1 | 33% (1/3,",
                    "dropped in this replay: 1", "p50 2.0 ms, p95 2.0 ms"):
            self.assertIn(row, text)

    def test_load_drops_every_sdk_session(self):
        for entry in ("sdk-py", "sdk-ts"):
            with open(os.path.join(harness.PROJECTS, "-w-app", entry + ".jsonl"), "w") as fh:
                fh.writelines(json.dumps(o) + "\n" for o in (
                    user("2026-01-08T10:00:00Z", "Review this change", "feat-a", entry=entry),
                    said("2026-01-08T10:01:00Z", "Looks fine.", "feat-a", "m13")))
        sids = {s["sid"] for s in harness.load()[0]}
        self.assertIn("new", sids)
        self.assertFalse(sids & {"sdk-py", "sdk-ts"}, "the hooks never run in an SDK session")

    def test_live_expansions(self):
        self.assertEqual(harness.fnv("a"), "af63dc4c8601ec8c")
        turn = user("2026-01-08T09:00:00Z", "why did the export fail on ABC-12", "feat-a")
        expand = said("2026-01-08T09:01:00Z", "Reading it.", "feat-a", "m12")
        expand["message"]["content"].append(dict(type="tool_use", id="t1", name=harness.MCP_RECALL,
                                                 input=dict(query="github.com/x/app/export-null-rows")))
        with open(os.path.join(harness.PROJECTS, "-w-app", "live.jsonl"), "w") as fh:
            fh.writelines(json.dumps(o) + "\n" for o in (turn, expand))
        log = os.path.join(os.path.dirname(harness.EVAL), "log")
        os.makedirs(log)
        with open(os.path.join(log, "monot.jsonl"), "w") as fh:
            fh.writelines(json.dumps(e) + "\n" for e in (
                dict(event="recall", session="live", prompt_hash=harness.fnv("why did the export fail on ABC-12"),
                     injected=["github.com/x/app/export-null-rows"]),
                dict(event="recall", session="new", prompt_hash=harness.fnv("check src/export.py again"), injected=["global/x"]),
                dict(event="recall", session="new", prompt_hash="0000000000000000", injected=["global/y"]),
                dict(event="recall", session="gone", prompt_hash="0", injected=["global/z"]),
                dict(event="recall", session="live", prompt_hash="0", injected=[])))
        sessions, _ = harness.load()
        self.assertEqual(harness.live_expansions({s["sid"]: s for s in sessions}), (2, 1))

    def test_turn_of(self):
        ms = lambda ts: int(harness.ts_of(ts).timestamp() * 1000)
        turn = lambda ts, ask: dict(start=harness.ts_of(ts), ask=ask)
        turns = [turn("2026-01-08T09:00:01Z", "/mattpocock-skills:wayfinder plan it"), turn("2026-01-08T09:10:00Z", "yes"),
                 turn("2026-01-08T09:40:00Z", "yes")]
        event = lambda ask, ts: dict(prompt_hash=harness.fnv(ask), started_at=ms(ts))
        self.assertIs(harness.turn_of(event("/wayfinder plan it", "2026-01-08T09:00:00Z"), turns), turns[0])
        self.assertIsNone(harness.turn_of(event("/wayfinder plan it", "2026-01-08T08:00:00Z"), turns))
        self.assertIs(harness.turn_of(event("yes", "2026-01-08T09:40:00Z"), turns), turns[2])
        self.assertIs(harness.turn_of(dict(prompt_hash=harness.fnv("yes")), turns), turns[1])
        q = lambda ts, text="": (ms(ts), harness.fnv(text))
        queued = event('<event kind="repl-eval">done</event>', "2026-01-08T09:40:02Z")
        self.assertIs(harness.turn_of(queued, turns), turns[2], "a hash miss falls back to the nearest turn")
        self.assertIsNone(harness.turn_of(queued, turns, queued=[q("2026-01-08T09:40:02.200Z")]),
                          "a script result queued mid-turn has no turn of its own")
        typed = event("also add a test", "2026-01-08T09:40:00.900Z")
        self.assertIsNone(harness.turn_of(typed, turns, queued=[q("2026-01-08T09:40:00.300Z", "also add a test")]),
                          "a prompt typed mid-turn has no turn, even right after a turn starts")
        self.assertIs(harness.turn_of(event("yes", "2026-01-08T09:40:00Z"), turns, queued=[q("2026-01-08T09:40:01Z")]),
                      turns[2], "a hash match wins over a queued line")
        rewritten = event("/wayfinder plan it", "2026-01-08T09:00:00Z")
        rewritten["prompt_hash"] = "0"
        self.assertIs(harness.turn_of(rewritten, turns, queued=[q("2026-01-08T09:00:02Z")]), turns[0],
                      "an unrelated queued line keeps a rewritten prompt's own turn")
        self.assertIs(harness.turn_of(rewritten, turns, queued=[q("2026-01-08T09:00:09Z")]), turns[0],
                      "a queued line past the window does not drop a turn")

    def test_scan_keeps_queued_times_out_of_the_turns(self):
        path = os.path.join(temp_dir(self), "q.jsonl")
        with open(path, "w") as fh:
            fh.writelines(json.dumps(o) + "\n" for o in (
                user("2026-01-08T09:00:00Z", "fix the export", "feat-a"),
                dict(type="queue-operation", operation="enqueue", timestamp="2026-01-08T09:00:30Z", content="also add a test"),
                dict(type="queue-operation", operation="dequeue", timestamp="2026-01-08T09:00:31Z"),
                said("2026-01-08T09:01:00Z", "Done.", "feat-a", "m1")))
        s = harness.scan(path)
        self.assertEqual([t["ask"] for t in s["turns"]], ["fix the export"])
        self.assertEqual(s["queued"], [(harness.ts_of("2026-01-08T09:00:30Z").timestamp() * 1000, harness.fnv("also add a test"))])

    def test_live_pr_urls(self):
        start = int(datetime(2026, 1, 8, 8, tzinfo=timezone.utc).timestamp() * 1000)
        urls = ["https://github.com/acme/web-app/pull/344", "https://github.com/acme/web-app/pull/345",
                "https://github.com/acme/web-app/pull/12", "https://github.com/acme/web-app/issues/346",
                "https://github.com/acme/web-app/pull/347"]
        lines = []
        for i, url in enumerate(urls):
            lines += [user("2026-01-08T09:0%d:00Z" % i, "<command-name>/review</command-name>\n<command-args>%s</command-args>" % url,
                           "feat-a"), said("2026-01-08T09:0%d:30Z" % i, "Reviewing.", "feat-a", "r%d" % i)]
        with open(os.path.join(harness.PROJECTS, "-w-app", "review.jsonl"), "w") as fh:
            fh.writelines(json.dumps(o) + "\n" for o in lines)
        mem = os.path.join(harness.PROJECTS, "-w-app", "memory")
        for name in ("a", "b"):
            with open(os.path.join(mem, name + ".md"), "w") as fh:
                fh.write("---\nname: %s\ndescription: PR #345 notes\n---\n\nPR #345 changes the export.\n" % name)
        old = datetime(2026, 1, 1, tzinfo=timezone.utc).timestamp()
        os.utime(os.path.join(mem, "a.md"), (old, old))
        cand = lambda name: dict(address="builtin/-w-app/" + name, score=2.0, text_hash="h" + name)
        recall = lambda i, at, injected: dict(event="recall", session="review", at=at, prompt_hash=harness.fnv("/review " + urls[i]),
                                              candidates=[cand("a"), cand("b"), cand("c")], injected=injected)
        before = [dict(event="update", step="binary", result="current", **{"from": "0.3.0"}, to="", reason="", at=start - 3),
                  recall(0, start - 2, ["builtin/-w-app/a"]),
                  dict(event="update", step="plugin", result="updated", **{"from": "0.3.0"}, to="0.4.0", reason="", at=start - 1)]
        after = [dict(event="update", step="binary", result="updated", **{"from": "0.3.0"}, to="0.4.0", reason="", at=start),
                 recall(1, start + 1, ["github.com/acme/web-app/handoffs/feat-a", "builtin/-w-app/a", "builtin/-w-app/b"]),
                 recall(2, start + 2, ["builtin/-w-app/a"]), recall(3, start + 3, ["builtin/-w-app/a"]), recall(4, start + 4, []),
                 dict(recall(1, start + 5, ["builtin/-w-app/a"]), session="gone")]
        log = os.path.join(os.path.dirname(harness.EVAL), "log")
        os.makedirs(log)
        sessions, _ = harness.load()
        by_sid = {s["sid"]: s for s in sessions}
        asked = []

        def label(c, todo, memories, earlier, reply):
            asked.append([x["address"] for x in todo])
            return [dict(case=c["id"], address=x["address"], text_hash=x["text_hash"], judge="test", at="", note={},
                         label="useful" if x["address"].endswith("/a") else "noise") for x in todo if x["address"] in memories]

        def write(events):
            with open(os.path.join(log, "monot.jsonl"), "w") as fh:
                fh.writelines(json.dumps(e) + "\n" for e in events)

        write(before)
        self.assertEqual(harness.live_pr_urls(by_sid, label), "- Live PR URL prompts (issue 13): binary 0.4.0 is not in "
                         "the recall log yet, so nothing is counted.", "a plugin step to 0.4.0 is not the binary")
        write(before + after)
        line = harness.live_pr_urls(by_sid, label)
        for part in ("since binary 0.4.0 at 2026-01-08 08:00 UTC: 2 prompts, 1 with an injection, 2 injections, precision 50% (1/2,",
                     "Labels: useful 1, partly 0, noise 1, unlabeled 0. Injected memories whose file changed after the prompt: 1."):
            self.assertIn(part, line)
        self.assertEqual(asked, [["builtin/-w-app/a", "builtin/-w-app/b"]], "the handoff record and the candidate c are no injection")
        self.assertEqual(harness.live_pr_urls(by_sid, label), line)
        self.assertEqual(len(asked), 1, "each injection is labeled once")

    def test_extraction_lines(self):
        home = os.path.dirname(harness.EVAL)
        repo = os.path.join(home, "repos", "github.com", "x", "app")
        os.makedirs(os.path.join(repo, "replaced"))
        os.makedirs(os.path.join(repo, "handoffs"))
        for rel, text in (("a.md", "---\ndescription: A\n---\n\nnew fact a"), ("b.md", "---\ndescription: B\n---\n\nmerged b"),
                          ("c.md", "---\ndescription: C\n---\n\nown c"), ("replaced/b.2026-01-02T000000Z.md", "old b"),
                          ("handoffs/feat.md", "record"),
                          ("claude-md-suggestions.md", "- Run cargo fmt. (S1, 2026-01-01)\n- Use uv. (S2, 2026-01-03)\n")):
            with open(os.path.join(repo, rel), "w") as fh:
                fh.write(text)
        mem = os.path.join(harness.PROJECTS, "-w-app", "memory")
        with open(os.path.join(mem, "note.md"), "w") as fh:
            fh.write("builtin note")
        with open(os.path.join(mem, "far.md"), "w") as fh:
            fh.write("the same fact, stated in a file the search never ranked")
        os.makedirs(os.path.join(home, "extract"))
        with open(os.path.join(home, "extract", "S1.json"), "w") as fh:
            json.dump(dict(main="/w/app"), fh)
        os.makedirs(os.path.join(home, "log"))
        ms = 1767225600000
        with open(os.path.join(home, "log", "monot.jsonl"), "w") as fh:
            fh.writelines(json.dumps(e) + "\n" for e in (
                dict(event="extract", off="no extract.toml", at=ms),
                dict(event="extract", session="S1", **{"from": 0}, to=10, proposed=3, new=1, replaced=1, reconciled=2, skipped=0,
                     dropped={"secret": 1}, normalized=1, suggestions=1, tokens_in=100, tokens_out=20, cost=0.05, at=ms + 1),
                dict(event="dedupe", session="S1", name="a", action="new", address="github.com/x/app/a", at=ms + 2,
                     candidates=[dict(address="github.com/x/app/c", score=9), dict(address="builtin/-w-app/note", score=5)]),
                dict(event="dedupe", session="S1", name="b", action="replace", address="github.com/x/app/b", at=ms + 3,
                     copy="b.2026-01-02T000000Z.md", candidates=[dict(address="github.com/x/app/b", score=9)]),
                dict(event="dedupe", session="S1", name="z", action="skip", address="github.com/x/app/c", at=ms + 4, candidates=[]),
                dict(event="extract", session="S2", strike="context length", strikes=3, failed=True, at=ms + 5),
                dict(event="extract", session="S3", stop="http 401", at=ms + 6)))
        asked = []

        def check(fact, candidates, old):
            asked.append((fact, candidates, old))
            return dict(repeat=[0.9, 0.1, 0.95][:len(candidates)], supersede=[0.8, 0.75, 0.0][:len(candidates)],
                        kept=0.2 if old is not None else None)

        since = datetime(2026, 1, 2, tzinfo=timezone.utc)
        text = "\n".join(harness.extraction_lines(since, check))
        far = "the same fact, stated in a file the search never ranked"
        self.assertEqual(asked, [("A\n\nnew fact a", ["C\n\nown c", "builtin note", far], None), ("B\n\nmerged b", [], "old b")],
                         "a memory that shares words with the fact is checked though the binary never ranked it")
        for part in ("1 runs over 1 sessions, last success 2026-01-01 00:00 UTC; strikes 1; sessions marked failed 1: S2;",
                     "last stop: http 401 at", "last start with extraction off: no extract.toml at",
                     "proposed 3, new 1, replaced 1, reconciled 2, skipped 0, dropped 1 (secret 1); names normalized 1; tokens 100 in, "
                     "20 out; cost $0.05.",
                     "2 of 2 written facts checked, each against its logged candidates and up to 10 unranked memories",
                     "Repeats that got through: 2: github.com/x/app/a (github.com/x/app/c); github.com/x/app/a (builtin/-w-app/far).",
                     "Missed replaces of an own fact: 1: github.com/x/app/a (github.com/x/app/c).",
                     "out of date: 1: github.com/x/app/a (builtin/-w-app/note).", "Merges that lost old detail: 1 of 1: github.com/x/app/b.",
                     "Store size: github.com/x/app 3.",
                     "since the last report (2026-01-02): 1: `repos/github.com/x/app/claude-md-suggestions.md`: Use uv. (S2, 2026-01-03)."):
            self.assertIn(part, text)
        harness.extraction_lines(since, check)
        self.assertEqual(len(asked), 2, "each written fact is asked once")
        with open(os.path.join(harness.EVAL, "dedupe.jsonl")) as fh:
            rows = [json.loads(line) for line in fh]
        with open(os.path.join(harness.EVAL, "dedupe.jsonl"), "w") as fh:
            fh.writelines(json.dumps({k: v for k, v in r.items() if k != "unranked"}) + "\n" for r in rows)
        harness.extraction_lines(since, check)
        self.assertEqual(len(asked), 4, "a row checked against the logged candidates alone is asked again")

    def test_extraction_lines_check_each_applied_reconcile(self):
        home = os.path.dirname(harness.EVAL)
        repo = os.path.join(home, "repos", "github.com", "x", "app")
        os.makedirs(os.path.join(repo, "replaced"))
        for rel, text in (("c.md", "---\ndescription: C\n---\n\nown c, changed later"),
                          ("replaced/c.2026-01-01T000009Z.md", "---\ndescription: C\n---\n\nown c"),
                          ("d.md", "---\ndescription: D\n---\n\nABC-12 is done"),
                          ("e.md", "---\ndescription: E\n---\n\nPR #345 merged"), ("r.md", "---\ndescription: R\n---\n\nremembered r"),
                          ("replaced/d.2026-01-01T000000Z.md", "ABC-12 is open"), ("replaced/e.2026-01-01T000000Z.md", "PR #345 waits")):
            with open(os.path.join(repo, rel), "w") as fh:
                fh.write(text)
        os.makedirs(os.path.join(home, "log"))
        ms = 1767225600000
        with open(os.path.join(home, "log", "monot.jsonl"), "w") as fh:
            fh.writelines(json.dumps(e) + "\n" for e in (
                dict(event="dedupe", session="S1", name="z", action="new", address="github.com/x/app/c", at=ms, candidates=[]),
                dict(event="dedupe", session="S1", name="z", action="reconcile", address="github.com/x/app/d",
                     copy="d.2026-01-01T000000Z.md", at=ms),
                dict(event="dedupe", session="S1", name="z", action="reconcile", address="github.com/x/app/c", why="replaced twice",
                     at=ms),
                dict(event="dedupe", session="S1", name="m", action="reconcile", address="github.com/x/app/e",
                     remembered="github.com/x/app/r", copy="e.2026-01-01T000000Z.md", at=ms + 1)))
        asked = []

        def check(fact, candidates, old):
            asked.append((fact, candidates, old))
            return dict(repeat=[0.1] * len(candidates), supersede=[0.9 if "ABC-12" in c else 0.3 for c in candidates],
                        kept=None if old is None else 0.8 if "ABC-12" in old else 0.2)

        text = "\n".join(harness.extraction_lines(None, check))
        self.assertEqual(asked, [("C\n\nown c, changed later", [], None),
                                 ("C\n\nown c", ["ABC-12 is open"], None), ("D\n\nABC-12 is done", [], "ABC-12 is open"),
                                 ("R\n\nremembered r", ["PR #345 waits"], None), ("E\n\nPR #345 merged", [], "PR #345 waits")],
                         "the fact's stand-in as it stood at the reconcile against the old copy, then the rewrite against it; "
                         "a dropped reconcile is not asked")
        self.assertIn("Reconciles checked: 2 of 2 applied. Not out of date before the rewrite: 1: github.com/x/app/e. "
                      "Rewrites that lost old detail: 1: github.com/x/app/e.", text)
        harness.extraction_lines(None, check)
        self.assertEqual(len(asked), 5, "a reconcile logged in the same millisecond as its fact has its own cache row")
        flagged = dict(event="dedupe", session="S1", action="reconcile", address="github.com/x/app/d", flag="github.com/x/app/d",
                       flagged=True, copy="d.2026-01-01T000000Z.md", at=ms)
        self.assertEqual(harness.reconciles([flagged]), [(flagged, None)], "a reconcile from a flag has no fact to stand in")

        fact = os.path.join(repo, "state.md")
        for expires, kept in (("2026-01-10", False), ("2026-01-05", True)):
            with open(fact, "w") as fh:
                fh.write("---\nname: s\nexpires: %s\n---\n\nPR #1 waits.\n" % expires)
            harness.unexpired(fact, datetime(2026, 1, 5, 12, tzinfo=timezone.utc))
            with open(fact) as fh:
                self.assertEqual("expires:" in fh.read(), kept)

    def checkout_with_memories(self):
        """A repo folder with `src/export.py`, and its built-in memory: one export fact and 40 fillers. Monot's home is
        an empty folder, so no global memory of this machine joins them."""
        home = unittest.mock.patch.dict(os.environ, MONOT_HOME=temp_dir(self))
        home.start()
        self.addCleanup(home.stop)
        tmp = temp_dir(self, dir="/var/tmp")
        os.makedirs(os.path.join(tmp, ".git"))
        with open(os.path.join(tmp, ".git", "config"), "w") as fh:
            fh.write('[remote "origin"]\n\turl = git@github.com:someone/app.git\n')
        os.makedirs(os.path.join(tmp, "src"))
        open(os.path.join(tmp, "src", "export.py"), "w").close()
        mem = os.path.join(harness.PROJECTS, harness.slug(tmp), "memory")
        os.makedirs(mem)
        with open(os.path.join(mem, "export-empty-rows.md"), "w") as fh:
            fh.write("---\nname: export-empty-rows\ndescription: Exports fail on empty rows until the null check moves\n"
                     "metadata:\n  type: project\n---\n\nThe export job wrote empty rows because the null check in "
                     "src/export.py ran late; ABC-12 tracks it.\n")
        bank = ["deploy", "standup", "linter", "wildcard", "review", "staging", "billing", "release", "titles", "browser",
                "retries", "runner", "branch", "slug", "rota", "monday", "cache", "queue", "worker", "metric", "alert"]
        for i in range(40):
            text = "The %s %s runs the %s before the %s step." % tuple(bank[(i * 7 + k * 5) % len(bank)] for k in range(4))
            with open(os.path.join(mem, "filler-%d.md" % i), "w") as fh:
                fh.write("---\nname: filler-%d\ndescription: %s\nmetadata:\n  type: project\n---\n\n%s\n" % (i, text, text))
        return tmp, mem

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_replay_cases_through_the_binary(self):
        tmp, mem = self.checkout_with_memories()
        later = dict(id="L1", session="new", at="2030-01-01T00:00:00Z", prompt="why do exports fail on empty rows in ABC-12",
                     repo="github.com/someone/app", branch="feat-a", folder=tmp)
        before = dict(later, id="L2", at="2000-01-01T00:00:00Z")
        gone = dict(later, id="L3", folder="/nonexistent/app")
        short = dict(later, id="L4", prompt="/implement")
        results = harness.replay_cases(harness.BINARY, [later, before, gone, short], harness.mains_of([later, before, gone, short]))
        self.assertEqual(results[0]["candidates"][0]["address"], "builtin/%s/export-empty-rows" % harness.slug(tmp))
        self.assertEqual(results[0]["injected"], ["builtin/%s/export-empty-rows" % harness.slug(tmp)])
        self.assertGreaterEqual(results[0]["index_size"], 41, "the fact and its 40 fillers")
        self.assertIn("bm25", results[0]["candidates"][0])
        self.assertEqual(results[0]["memories"]["builtin/%s/export-empty-rows" % harness.slug(tmp)],
                         os.path.join(mem, "export-empty-rows.md"))
        self.assertIsNone(results[0]["candidates"][0]["rot"])
        self.assertEqual(results[1]["candidates"], [], "a memory born after the prompt is not there")
        self.assertEqual(results[2]["candidates"][0]["address"], results[0]["candidates"][0]["address"],
                         "a gone folder still finds the repo's memory directory through another case")
        self.assertEqual(results[3]["skipped"], "empty-args")
        self.assertFalse(any(r["errors"] for r in results))

    def provider(self, name_of):
        """A made-up model behind the Plan provider: a fake `claude` first on PATH asks this test's server, which picks
        the memory `name_of(request text)` names. Returns the extract.toml text and the requests it got."""
        sent = []

        class Model(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_POST(self):
                text = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["stdin"]
                sent.append(text)
                ids = re.findall(r"^- (m\d+): %s:" % name_of(text), text, re.M)
                printed = dict(type="result", is_error=False, result=json.dumps(dict(ids=ids)), structured_output=dict(ids=ids),
                               usage=dict(input_tokens=900, output_tokens=12))
                reply = json.dumps(dict(exit=0, stdout=json.dumps(printed))).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(reply)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(reply)

            def log_message(self, *args):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.addCleanup(setattr, harness, "PICK_WAIT", harness.PICK_WAIT)
        harness.PICK_WAIT = 30
        fake = temp_dir(self)
        with open(os.path.join(fake, "claude"), "w") as fh:
            fh.write("#!%s\nimport json, sys, urllib.request\n"
                     "sent = json.dumps(dict(args=sys.argv[1:], stdin=sys.stdin.read())).encode()\n"
                     "reply = json.load(urllib.request.urlopen('http://127.0.0.1:%d/', sent, timeout=60))\n"
                     "sys.stdout.write(reply['stdout'])\nsys.exit(reply['exit'])\n" % (sys.executable, server.server_address[1]))
        os.chmod(os.path.join(fake, "claude"), 0o755)
        path = unittest.mock.patch.dict(os.environ, PATH=fake + ":" + os.environ.get("PATH", "/usr/bin:/bin"))
        path.start()
        self.addCleanup(path.stop)
        return 'provider = "claude-code"\npick = false\nmodel = "made-up"\n', sent

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_picks_through_the_binary(self):
        tmp, mem = self.checkout_with_memories()
        prompt = "why do exports fail on empty rows in ABC-12"
        with open(os.path.join(harness.PROJECTS, "-w-app", "picked.jsonl"), "w") as fh:
            fh.writelines(json.dumps(o) + "\n" for o in (
                user("2030-01-01T00:00:00Z", "plan the export fix for the empty rows", "feat-a"),
                said("2030-01-01T00:01:00Z", "The null check runs late.", "feat-a", "p1"),
                user("2030-01-01T00:10:00Z", prompt, "feat-a"),
                said("2030-01-01T00:11:00Z", "It reads the rows first.", "feat-a", "p2")))
        toml, sent = self.provider(lambda text: "export-empty-rows" if text.endswith("again") else "filler-0")
        case = dict(id="P1", session="picked", at="2030-01-01T00:10:00Z", prompt=prompt, repo="github.com/someone/app",
                    branch="feat-a", folder=tmp)
        cases = [case, dict(case, id="P2", prompt=prompt + " again"), dict(case, id="P3", prompt="/implement")]
        results = harness.replay_cases(harness.BINARY, cases, harness.mains_of(cases), toml)
        address = "builtin/%s/" % harness.slug(tmp)
        with open(os.path.join(mem, "filler-0.md")) as fh:
            self.assertEqual(results[0]["picked"], [dict(address=address + "filler-0", text_hash=harness.fnv(fh.read()))])
        self.assertEqual((results[0]["pick"]["memory"], results[0]["pick"]["cost"]), (address + "filler-0", 0))
        self.assertEqual(results[0]["injected"], [address + "export-empty-rows"])
        self.assertEqual(results[1]["picked"], [], "recall injected the picked memory first")
        self.assertEqual((results[1]["pick"]["skip"], results[1]["pick"]["memory"]), (None, None), "the list leaves the ledger's memories out")
        self.assertIsNone(results[2].get("pick"), "a skipped prompt starts no job")
        self.assertEqual(len(sent), 2)
        self.assertIn("## Session so far, newest turn first\n[user] plan the export fix for the empty rows\n"
                      "[assistant] The null check runs late.\n\n## Prompt\n" + prompt, sent[0])
        self.assertNotIn("It reads the rows first", sent[0], "the transcript stops before the case's prompt")

    def test_the_plan_provider_gets_the_login_file_of_linux(self):
        real, scratch, fake = tempfile.mkdtemp(), tempfile.mkdtemp(), tempfile.mkdtemp()
        for folder in (real, scratch, fake):
            self.addCleanup(shutil.rmtree, folder)
        with open(os.path.join(fake, "claude"), "w") as fh:
            fh.write('#!/bin/sh\ncat "$HOME/.claude/.credentials.json"\n')
        os.chmod(os.path.join(fake, "claude"), 0o755)
        env = dict(HOME=scratch, PATH="/usr/bin:/bin")
        with unittest.mock.patch.object(harness, "HOME", real), unittest.mock.patch.dict(os.environ, PATH=fake + ":/usr/bin:/bin"):
            harness.plan_env(env, "")
            self.assertFalse(os.path.lexists(os.path.join(scratch, ".claude")), "no link without the real file")
            os.makedirs(os.path.join(real, ".claude"))
            with open(os.path.join(real, ".claude", ".credentials.json"), "w") as fh:
                fh.write("made-up login")
            planned = harness.plan_env(env, "")
            harness.plan_env(env, "")
        self.assertEqual(os.readlink(os.path.join(scratch, ".claude", ".credentials.json")),
                         os.path.join(real, ".claude", ".credentials.json"))
        self.assertEqual(subprocess.run(["claude"], env=planned, capture_output=True, text=True).stdout, "made-up login",
                         "the made-up claude reads the real login through the link")

    def test_a_plan_provider_case_home(self):
        orhome, fake, empty, out = temp_dir(self), temp_dir(self), temp_dir(self), temp_dir(self)
        eval_dir = unittest.mock.patch.object(harness, "EVAL", os.path.join(orhome, "eval"))
        eval_dir.start()
        self.addCleanup(eval_dir.stop)
        toml = 'provider = "claude-code"\nmodel = "made-up"\n'
        with open(os.path.join(orhome, "extract.toml"), "w") as fh:
            fh.write(toml)
        claude, binary, seen = os.path.join(fake, "claude"), os.path.join(out, "monot"), os.path.join(out, "seen.json")
        with open(claude, "w") as fh:
            fh.write("#!/bin/sh\nexit 1\n")
        with open(binary, "w") as fh:
            fh.write("#!%s\nimport json, os, sys\nsys.stdin.read()\njson.dump(dict(user=os.environ.get('USER'), "
                     "path=os.environ['PATH'], keychains=os.readlink(os.path.join(os.environ['HOME'], 'Library', 'Keychains')), "
                     "files=sorted(os.listdir(os.environ['MONOT_HOME']))), open(%r, 'w'))\n" % (sys.executable, seen))
        os.chmod(claude, 0o755)
        os.chmod(binary, 0o755)
        provider = harness.real_provider()
        self.assertEqual(provider, toml)
        case = dict(id="C1", session="plan", at="2030-01-01T00:00:00Z", prompt="why do exports fail on empty rows",
                    repo="", branch="", folder="/nonexistent/app")
        with unittest.mock.patch.dict(os.environ, PATH=fake + ":/usr/bin:/bin", USER="made-up-user", MONOT_HOME=orhome), \
                unittest.mock.patch.object(harness, "PICK_WAIT", 0):
            harness.replay_cases(binary, [case], {}, provider)
            with open(seen) as fh:
                self.assertEqual(json.load(fh), dict(user="made-up-user", path=fake + ":/usr/bin:/bin",
                                                     keychains=os.path.expanduser("~/Library/Keychains"), files=["extract.toml"]))
            harness.replay_cases(binary, [case], {}, "")
            with open(seen) as fh:
                self.assertEqual(json.load(fh)["path"], fake + ":/usr/bin:/bin", "an empty extract.toml is a Plan config")
            os.environ["PATH"] = empty + ":/usr/bin:/bin"
            self.assertRaises(SystemExit, harness.replay_cases, binary, [case], {}, provider)
        os.remove(os.path.join(orhome, "extract.toml"))
        self.assertRaises(SystemExit, harness.real_provider)

    def test_facts_as_they_stood(self):
        orhome = os.path.dirname(harness.EVAL)
        repo = os.path.join(orhome, "repos", "github.com", "someone", "app")
        os.makedirs(os.path.join(repo, "replaced"))
        fact = lambda source, body: "---\nname: deploy\nsource: S %s\n---\n\n%s\n" % (source, body)
        for name, text in (("deploy.md", fact("2026-01-09T00:00:00Z", "Deploy on Fridays.")),
                           ("replaced/deploy.2026-01-04T000000Z.md", fact("2026-01-01T00:00:00Z", "Deploy on Mondays.")),
                           ("replaced/deploy.2026-01-09T000000Z.md", fact("2026-01-04T00:00:00Z", "Deploy on Tuesdays.")),
                           ("replaced/deploy-old.2026-01-09T000000Z.md", fact("2026-01-01T00:00:00Z", "Another fact.")),
                           ("new.md", fact("2026-01-08T00:00:00Z", "Born later."))):
            with open(os.path.join(repo, name), "w") as fh:
                fh.write(text)
        at = lambda day: datetime(2026, 1, day, tzinfo=timezone.utc)
        c = dict(repo="github.com/someone/app")
        self.assertEqual(harness.fact_at(os.path.join(repo, "deploy.md"), at(2)),
                         os.path.join(repo, "replaced", "deploy.2026-01-04T000000Z.md"), "the first copy stamped after it")
        self.assertEqual(harness.memories_at(c, None, at(5), orhome),
                         {"github.com/someone/app/deploy": os.path.join(repo, "replaced", "deploy.2026-01-09T000000Z.md")},
                         "the version current then, which the file's later source date would hide")
        self.assertEqual(sorted(harness.memories_at(c, None, at(10), orhome).values()),
                         [os.path.join(repo, "deploy.md"), os.path.join(repo, "new.md")])
        self.assertEqual(harness.memories_at(c, None, at(1), orhome), {}, "no version has a source date before it")

    def test_a_removed_worktree_finds_its_main_checkout(self):
        self.addCleanup(setattr, harness, "HOME", harness.HOME)
        harness.HOME = temp_dir(self)
        for repo, url in (("app", "git@github.com:someone/app.git"), ("other", "git@github.com:someone/other.git")):
            os.makedirs(os.path.join(harness.HOME, "Code", repo, ".git"))
            with open(os.path.join(harness.HOME, "Code", repo, ".git", "config"), "w") as fh:
                fh.write('[remote "origin"]\n\turl = %s\n' % url)
        gone = lambda cid, repo, name: dict(id=cid, repo="github.com/someone/app",
                                            folder=os.path.join(harness.HOME, "orca", "workspaces", repo, name))
        self.assertEqual(harness.mains_of([gone("G1", "app", "eel"), gone("G2", "other", "eel")]),
                         {"G1": os.path.join(harness.HOME, "Code", "app"), "G2": None}, "only a checkout of the same repo")

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_a_frozen_case_set(self):
        tmp, mem = self.checkout_with_memories()
        address = "builtin/%s/" % harness.slug(tmp)
        os.makedirs(os.path.join(tmp, "docs"))
        with open(os.path.join(tmp, "docs", "plan.md"), "w") as fh:
            fh.write("Plan: move the null check before the row loop.\n")
        p1, p2 = "why do exports fail on empty rows, see docs/plan.md", "why do exports fail on empty rows again"
        tool = dict(type="assistant", timestamp="2030-01-01T00:10:05Z", gitBranch="feat-a", message=dict(
            id="f2", role="assistant", content=[dict(type="tool_use", id="u1", name="Read", input=dict(file_path="x"))]))
        with open(os.path.join(harness.PROJECTS, "-w-app", "frozen.jsonl"), "w") as fh:
            fh.writelines(json.dumps(o) + "\n" for o in (
                user("2030-01-01T00:00:00Z", "plan the export fix for the empty rows", "feat-a", tmp),
                said("2030-01-01T00:01:00Z", "The null check runs late.", "feat-a", "f1"),
                dict(type="system", subtype="compact_boundary", timestamp="2030-01-01T00:05:00Z"),
                user("2030-01-01T00:10:00Z", p1, "feat-a", tmp), tool,
                user("2030-01-01T00:20:00Z", p2, "feat-a", tmp),
                said("2030-01-01T00:20:05Z", "Same cause.", "feat-a", "f3")))
        ms = lambda minute, second=0: int(datetime(2030, 1, 1, 0, minute, second, tzinfo=timezone.utc).timestamp() * 1000)
        recall = lambda at, prompt, injected: dict(event="recall", session="frozen", at=at + 50, started_at=at,
                                                   prompt_hash=harness.fnv(prompt), terms=4, injected=injected, via={})
        log = [recall(ms(0), "plan the export fix for the empty rows", [address + "filler-1"]),
               dict(event="deliver", session="frozen", at=ms(6), prompt_id="q0", memory=address + "filler-2"),
               recall(ms(10), p1, []),
               dict(event="pick", session="frozen", at=ms(10, 1), ms=10, prompt_id="q1", memory=None, skip="running"),
               dict(event="pick", session="frozen", at=ms(10, 3), ms=2990, prompt_id="q1", memory=address + "filler-3",
                    skip=None)]
        log += [dict(event="pick", session="frozen", at=ms(11 + i), ms=100, prompt_id="q%d" % (i + 2), memory=None,
                     skip=None) for i in range(9)]
        log += [recall(ms(20), p2, [])]
        os.makedirs(os.path.join(os.path.dirname(harness.EVAL), "log"))
        with open(os.path.join(os.path.dirname(harness.EVAL), "log", "monot.jsonl"), "w") as fh:
            fh.writelines(json.dumps(e) + "\n" for e in log)
        folder = os.path.join(harness.EVAL, "week")
        harness.freeze_set(folder, "2030-01-01T00:05:00Z", "2030-01-01T01:00:00Z")
        cases = harness.read(os.path.join(folder, "cases.jsonl"))
        self.assertEqual([(c["id"], c["prompt"]) for c in cases], [("C001", p1), ("C002", p2)], "the window's prompts")
        self.assertEqual(cases[0]["state"], dict(ledger=[address + "filler-2"], picks=0), "the ledger resets at a compact")
        self.assertEqual(cases[1]["state"]["picks"], 10)
        self.assertEqual((cases[0]["first_tool_ms"], cases[1]["first_tool_ms"]), (5000, None))
        self.assertEqual(cases[0]["live"], dict(gate=[], pick=address + "filler-3", pick_skip=None, delivered=None))
        self.assertEqual(cases[0]["docs"], [["docs/plan.md", "rel", harness.blob_hash(os.path.join(tmp, "docs", "plan.md"))]])
        self.assertEqual(len(cases[0]["memories"]), 41)

        with open(os.path.join(tmp, "docs", "plan.md"), "w") as fh:
            fh.write("Plan: rewritten after the freeze.\n")
        with open(os.path.join(mem, "export-empty-rows.md"), "a") as fh:
            fh.write("Edited after the freeze.\n")
        toml, sent = self.provider(lambda text: "filler-2")
        results = harness.replay_cases(harness.BINARY, cases, {c["id"]: c["main"] for c in cases}, toml + "\npick_cap = 10\n",
                                       folder)
        self.assertIn("Plan: move the null check before the row loop.", sent[0], "the frozen copy of the named document")
        with open(os.path.join(tmp, "docs", "plan.md")) as fh:
            self.assertEqual(fh.read(), "Plan: rewritten after the freeze.\n", "the checkout is never written")
        self.assertNotIn("Edited after the freeze", harness.memory_text(results[0]["memories"][address + "export-empty-rows"]))
        self.assertEqual((results[0]["pick"]["memory"], results[0]["picked"]), (None, []), "the frozen ledger holds it, so the list leaves it out")
        self.assertNotIn(address + "filler-2", [x["address"] for x in results[0]["candidates"]])
        self.assertIsNone(results[1].get("pick"), "the session has used its 10 calls")
        self.assertEqual(len(sent), 1)
        self.assertFalse(any(r["errors"] for r in results))

    def test_a_task_that_moves_to_a_sibling_repo(self):
        header = ("Handoff record for branch feat/x, last written 2026-01-05T10:01:00Z by an earlier session on this task "
                  "(github.com/acme/api/handoffs/feat--x). It reflects what was true then in another repo, "
                  "github.com/acme/api, in the folder /w/api. Its paths are paths of that repo, not of this one; check "
                  "them in that folder before acting on it.\n\n## Goal\nPlan ABC-12\n")
        self.assertEqual(harness.FRAME.match(header).groups(), ("feat/x", "github.com/acme/api/handoffs/feat--x"))
        for sid, hour, cwd, ask, branch in (
                ("api", 11, "/w/api", "Plan ABC-12 for the web repo", "feat/x"),
                ("web", 12, "/w/web", "read ~/Code/api/docs/handoff-abc-12.md and go", "feat/y"),
                ("shapes", 13, "/w/web", "see notes/standup-oct-05.md, utf-16 and sha-256", "feat/z")):
            with open(os.path.join(harness.PROJECTS, "-w-app", sid + ".jsonl"), "w") as fh:
                fh.writelines(json.dumps(o) + "\n" for o in (user("2026-01-08T%d:00:00Z" % hour, ask, branch, cwd),
                                                            said("2026-01-08T%d:01:00Z" % hour, "Done.", branch, sid)))
        sessions, _ = harness.load()
        by_sid = {s["sid"]: s for s in sessions}
        web, api = by_sid["web"], by_sid["api"]
        self.assertEqual(harness.task_key(web, api), "alias", "the ticket only in lower case inside a file name")
        self.assertTrue(harness.push_is_right(web, dict(aliases={"ABC-12"}, branch="feat/x")))
        self.assertIsNone(harness.task_key(by_sid["shapes"], api), "a false shape pairs nothing")
        self.assertEqual(harness.tickets_in("ABC-12 in docs/handoff-def-34.md, not Ghi-56"), {"ABC-12", "DEF-34"})

    def test_a_pick_is_one_more_injection(self):
        mem = {}
        for name, about in (("m", "Exports fail on empty rows"), ("n", "The export job reads the null check first"),
                            ("o", "Release notes go out on Monday")):
            mem[name] = os.path.join(harness.EVAL, name + ".md")
            with open(mem[name], "w") as fh:
                fh.write("---\nname: %s\ndescription: %s\n---\n\n%s.\n" % (name, about, about))
        cand = lambda a, h: dict(address=a, score=3.0, text_hash=h, rot=None)
        result = lambda cands, injected: dict(candidates=cands, injected=injected, memories=dict(mem), index_size=20)
        line = lambda memory: dict(event="pick", session="s", prompt_id="p", memory=memory, skip=None, cost=0.03)
        new, ledger, below = result([cand("m", "hm")], ["m"]), result([cand("m", "hm")], ["m"]), result([cand("o", "ho")], [])
        harness.take_pick(new, line("n"), "n")
        harness.take_pick(ledger, line("m"), "m")
        harness.take_pick(below, line("o"), "o")
        with open(mem["n"]) as fh:
            self.assertEqual(new["picked"], [dict(address="n", text_hash=harness.fnv(fh.read()))],
                             "a memory that is no candidate is hashed from its file")
        self.assertEqual(ledger["picked"], [], "recall injected it first")
        self.assertEqual((ledger["pick"]["skip"], ledger["pick"]["reason"]), (None, "ledger"), "the pick_drop line's name")
        self.assertEqual(below["picked"], [dict(address="o", text_hash="ho")], "a candidate under the gate keeps its hash")
        cases = [dict(id="C%d" % i, session="s", at="2026-01-05T10:40:00Z", prompt="fix the export") for i in (1, 2, 3)]
        results = [new, ledger, below]
        asked = []

        def label(c, todo, memories, earlier, reply):
            asked.append((c["id"], [x["address"] for x in todo]))
            return [dict(case=c["id"], address=x["address"], text_hash=x["text_hash"], judge="test", at="", note={},
                         label="noise" if x["address"] == "o" else "useful") for x in todo]

        labels = harness.label_candidates(cases, results, {}, label)
        self.assertEqual(asked, [("C1", ["m", "n"]), ("C2", ["m"]), ("C3", ["o"])], "each memory is labeled once")
        m = harness.gate_metrics(cases, results, labels)
        self.assertEqual((m["injections"], m["useful"], m["cases"]), (2, 2, 2), "without the picks")
        m = harness.gate_metrics(cases, results, labels, picks=True)
        self.assertEqual((m["injections"], m["useful"], m["cases"], m["false"]), (4, 3, 3, 1), "the ledger drop counts once")

        for job in (dict(line("o"), skip="echo"), dict(line(None), skip="too_big", cost=0), dict(line(None), cost=0.02),
                    dict(line(None), skip="error", error="http 500", cost=0)):
            results.append(result([], []))
            harness.take_pick(results[-1], job, None)
        results.append(result([], []))
        cases += [dict(cases[0], id="C%d" % i) for i in range(4, 9)]
        text = "\n".join(harness.pick_lines(cases, results, labels))
        for part in ("At the binary's gate with the picks (spec 5.2): injections 4 on 3 cases (picks 2), useful 3 (picks 1), "
                     "precision 75% (3/4,", "Goals: precision 0.67 or more, useful 13 or more. Without the picks: "
                     "injections 2, useful 2, precision 100% (2/2,",
                     "Pick jobs started: 7. Picks with a memory: 4; dropped: echo 1, ledger 1; injected: 2. No memory "
                     "picked: 1. Skips: too_big 1. Errors: 1 (1 × http 500). Cost of the pick lines: $0.14.",
                     "Picks alone: precision 50% (1/2,", "Mean cost per pick job: 2.00 cents (limit 4.4).",
                     "ready before their turn's first tool call: 0 of 2; turns with no tool call or no transcript: 2."):
            self.assertIn(part, text)

    def test_a_tool_input_keeps_a_non_ascii_identifier(self):
        s = dict(turns=[dict(at="t1", groups=[], tools=[("Read", dict(file_path="src/café.rs")),
                                                        ("Read", dict(file_path="src/main.rs"))])])
        for ident in ("src/main.rs", "src/café.rs"):
            self.assertTrue(harness.used_signal(dict(at="t1", prompt="go"), s, None, "app/handoffs/feat--x", [ident]), ident)

    def test_a_program_typed_prompt_is_not_typed_by_a_person(self):
        human, peer = dict(origin=dict(kind="human")), dict(origin=dict(kind="peer"))
        for line, ask, want in ((human, "Give times in IST", False), ({}, "You have two options", False),
                                (peer, "Give times in IST", True),
                                (human, "You have 1 orchestration message. Run `orca orchestration check`.", True),
                                (human, "Please carry out this task from my Orca coordinator by following the brief", True),
                                ({}, "Continue work from the prior Orca session using the context below.", True)):
            self.assertEqual(harness.relayed(line, ask), want, ask)
        for real, relayed, want in ((True, False, True), (True, True, False), (False, False, False)):
            self.assertEqual(harness.typed_by_person(dict(real=real, relayed=relayed)), want)

    def test_scan_counts_wake_up_prompts_and_claude_codes_own_lines_as_the_binary_does(self):
        def line(n, content, **more):
            return dict(type="user", timestamp="2026-01-05T10:%02d:00Z" % n, message=dict(content=content), **more)
        notice = "You have 1 orchestration message. Run `orca orchestration check`."
        path = os.path.join(temp_dir(self), "made-up.jsonl")
        with open(path, "w") as fh:
            fh.writelines(json.dumps(o) + "\n" for o in (
                line(0, "Watch the made-up build"),
                line(1, "<task-notification>done</task-notification>"),
                line(2, "\n" + notice),
                line(3, "check the build", isMeta=True, turnOrigin="scheduled"),
                line(4, "a skill's text", isMeta=True),
                line(5, "<artifact-content-authored-by-others/>\nThe made-up summary."),
                line(6, "<bash-stdout></bash-stdout>"),
                line(7, [dict(type="text", text="[Request interrupted by user]")]),
                line(8, notice + "\nThen fix the export."),
                line(8, notice + " Then run `cargo test`."),
                line(9, "Please carry out this task from my Orca coordinator: fix the export."),
                line(10, "The log shows a <task-notification> tag twice"),
                line(11, '<pasted_content id="a1b2">\n<task-notification>\n</pasted_content id="a1b2">'),
                line(12, "<system-reminder>made up</system-reminder>\n<task-notification>done</task-notification>")))
        got = [(t["ask"].strip(), t["real"]) for t in harness.scan(path)["turns"]]
        self.assertEqual(got, [("Watch the made-up build", True), ("<task-notification>done</task-notification>", False),
                               (notice, False), ("check the build", False), (notice + "\nThen fix the export.", True),
                               (notice + " Then run `cargo test`.", True),
                               ("Please carry out this task from my Orca coordinator: fix the export.", True),
                               ("The log shows a <task-notification> tag twice", True),
                               ('<pasted_content id="a1b2">\n<task-notification>\n</pasted_content id="a1b2">', True),
                               ("<system-reminder>made up</system-reminder>\n<task-notification>done</task-notification>", False)])

    def test_the_reply_before_a_prompt_passes_over_a_turn_with_no_text(self):
        def turn(at, ask, *texts):
            return dict(at=at, ask=ask, groups=[dict(text=list(texts))] if texts else [])
        s = dict(turns=[turn("t1", "which fix?", "Options: retry or skip."),
                        turn("t2", "<task-notification>done</task-notification>", "The build passed."),
                        turn("t3", "/model")])
        self.assertEqual(harness.reply_before(s, "t4"), "Options: retry or skip.")
        s["turns"].append(turn("t4", "check the build", "Still running."))
        self.assertEqual(harness.reply_before(s, "t5"), "Still running.")
        s["turns"].append(turn("t5", "The log shows a <task-notification> tag twice", "Only one of them ran."))
        self.assertEqual(harness.reply_before(s, "t6"), "Only one of them ran.")

    def test_daily_rows_of_the_made_up_home(self):
        copy = os.path.join(temp_dir(self), "daily")
        shutil.copytree(os.path.join(REPO, "tests", "daily"), copy)
        home = os.path.join(copy, "home")
        out = subprocess.run([sys.executable, os.path.join(REPO, "eval", "harness.py"), "daily", "--home",
                              os.path.join(home, ".monot")], env=dict(os.environ, HOME=home, TZ="IST-5:30"),
                             capture_output=True, text=True, check=True).stdout
        with open(os.path.join(copy, "expected.jsonl")) as fh:
            self.assertEqual(out.splitlines(), fh.read().splitlines())

    def test_a_replay_case_checks_each_applied_reconcile_over_its_runs(self):
        folder = os.path.join(harness.EVAL, "replay", "R8")
        repo = os.path.join(folder, "home", ".monot", "repos", "github.com", "acme", "app")
        os.makedirs(os.path.join(repo, "replaced"))
        os.makedirs(os.path.join(folder, "home", ".claude", "projects", "PROJECT"))
        for rel, text in (("abc-12-shipped.md", "ABC-12 is shipped."), ("abc-12-status.md", "ABC-12 is done."),
                          ("pr-345.md", "PR #345 is merged."), ("replaced/abc-12-status.2026-01-01T000000Z.md", "ABC-12 is open."),
                          ("replaced/pr-345.2026-01-01T000000Z.md", "PR #345 waits on review.")):
            with open(os.path.join(repo, rel), "w") as fh:
                fh.write(text)
        os.makedirs(os.path.join(folder, "home", ".monot", "log"))
        app, ms = "github.com/acme/app/", 1767225600000
        with open(os.path.join(folder, "home", ".monot", "log", "monot.jsonl"), "w") as fh:
            fh.writelines(json.dumps(e) + "\n" for e in (
                dict(event="dedupe", session="S1", name="shipped", action="new", address=app + "abc-12-shipped", at=ms),
                dict(event="dedupe", session="S1", name="shipped", action="reconcile", address=app + "abc-12-status",
                     copy="abc-12-status.2026-01-01T000000Z.md", at=ms),
                dict(event="dedupe", session="S1", name="shipped", action="reconcile", address=app + "pr-345",
                     copy="pr-345.2026-01-01T000000Z.md", at=ms),
                dict(event="dedupe", session="S1", name="shipped", action="reconcile", address=app + "abc-12-shipped",
                     why="replaced twice", at=ms)))
        with open(os.path.join(folder, "case.json"), "w") as fh:
            json.dump(dict(repo="github.com/acme/app", branch="feat/abc-12", runs=2, steps=[],
                           questions=[dict(name="a memory names ABC-12", checks=[dict(grep="ABC-12")])]), fh)
        asked = []

        def check(fact, candidates, old):
            asked.append((fact, candidates, old))
            return dict(repeat=[0.1] * len(candidates), supersede=[0.9 if "ABC-12" in c else 0.3 for c in candidates],
                        kept=None if old is None else 0.8 if "ABC-12" in old else 0.2)

        lines = harness.replay_case(folder, binary="/nonexistent/monot", dedupe_fn=check)
        self.assertEqual(asked[:4], [("ABC-12 is shipped.", ["ABC-12 is open."], None), ("ABC-12 is done.", [], "ABC-12 is open."),
                                     ("ABC-12 is shipped.", ["PR #345 waits on review."], None),
                                     ("PR #345 is merged.", [], "PR #345 waits on review.")])
        self.assertEqual(len(asked), 8, "both runs, and no dropped reconcile")
        self.assertEqual(lines[2:], ["Provider cost: $0.00.", "Reconciles: 4 applied over 2 runs, 4 checked; supersede 0.7 or "
                                     "more: 50% (2/4, 15–85%); kept 0.5 or more: 50% (2/4, 15–85%)."])
        with open(os.path.join(lines[0].split(" kept in ")[1], "2", "rewrites.json")) as fh:
            self.assertEqual(json.load(fh)[1], dict(address=app + "pr-345", copy="pr-345.2026-01-01T000000Z.md",
                                                    fact=app + "abc-12-shipped", supersede=0.3, kept=0.2))

    def test_a_replay_case_and_its_pass_shares(self):
        folder = os.path.join(harness.EVAL, "replay", "M9")
        os.makedirs(folder)
        case = dict(repo="github.com/acme/app", branch="feat/abc-12", provider=True, steps=[dict(run="extract")],
                    questions=[dict(name="a memory names ABC-12", checks=[dict(grep="ABC-12", want="some")]),
                               dict(name="the run reads to the end", checks=[dict(kind="cursor", session="S1", equals=900)])])
        with open(os.path.join(folder, "case.json"), "w") as fh:
            json.dump(case, fh)
        self.assertEqual(harness.load_case(folder)["runs"], 3, "a case that calls the provider runs 3 times (spec 4.3)")
        for wrong, named in ((dict(case, steps=[dict(run="stop")]), "stop"),
                             (dict(case, questions=[dict(name="q", checks=[dict(kind="grep")])]), "grep"),
                             (dict(case, questions=[dict(name="q", checks=[dict(want="most")])]), "most"),
                             (dict(case, steps=[dict(run="capture", session="S1", branch="feat/abc-12")]), "bytes"),
                             (dict(case, questions=[dict(name="q", checks=[dict(kind="log", event="extract")])]), "field"),
                             (dict(case, questions=[dict(name="q", checks=[dict(kind="cursor", session="S1")])]),
                              "equals, at_least or starts"),
                             (dict(case, runs=0), "runs"), (dict(case, runs="3"), "runs")):
            with open(os.path.join(folder, "case.json"), "w") as fh:
                json.dump(dict(wrong, provider=False), fh)
            with self.assertRaises(SystemExit) as stop:
                harness.load_case(folder)
            self.assertIn(named, str(stop.exception))
        self.assertEqual(harness.shares(["a memory names ABC-12", "the run reads to the end"],
                                        [[True, False], [True, True], [True, False]]),
                         ["1. a memory names ABC-12: 3/3", "2. the run reads to the end: 1/3"])
        self.assertEqual(harness.replay_args(["R4"]), ("R4", None, harness.BINARY), "the case's own run count")
        self.assertEqual(harness.replay_args(["M1", "--runs", "3", "--binary", "x/monot"]),
                         ("M1", 3, os.path.abspath("x/monot")))
        for wrong in ([], ["--runs", "3"], ["R4", "--runs"], ["R4", "--runs", "x"], ["R4", "--runs", "0"], ["R4", "--picks"]):
            self.assertIsNone(harness.replay_args(wrong), wrong)

    @unittest.skipUnless(os.path.exists(harness.BINARY), "needs cargo build --release")
    def test_a_replay_case_through_the_binary(self):
        folder = os.path.join(harness.EVAL, "replay", "R9")
        project = os.path.join(folder, "home", ".claude", "projects", "PROJECT")
        os.makedirs(project)
        lines = [user("2026-01-05T10:00:00Z", "plan ABC-12", "feat/abc-12"),
                 said("2026-01-05T10:01:00Z", "Plan: fix the export.", "feat/abc-12", "m1"),
                 user("2026-01-05T10:10:00Z", "ship ABC-12 now", "feat/abc-12"),
                 said("2026-01-05T10:11:00Z", "ABC-12 is shipped in PR #345.", "feat/abc-12", "m2")]
        text = "".join(json.dumps(o) + "\n" for o in lines)
        with open(os.path.join(project, "S1.jsonl"), "w") as fh:
            fh.write(text)
        turn_one = len("".join(json.dumps(o) + "\n" for o in lines[:2]).encode())
        memory = lambda body, expires="": "---\nname: m\ndescription: %s\nmetadata:\n  type: state\n%s---\n\n%s\n" % (
            body, "expires: %s\n" % expires if expires else "", body)
        repo = ".monot/repos/github.com/acme/app/"
        for rel, body in ((repo + "abc-12-open.md", memory("ABC-12 is open.", "2099-01-01")),
                          (repo + "abc-12-older.md", memory("ABC-12 is open since January.", "2000-01-01")),
                          (repo + "replaced/abc-12-open.2026-01-01T000000Z.md", memory("ABC-12 is planned.")),
                          (".monot/global/deploy-days.md", memory("Deploys go out on Fridays.")),
                          (".claude/projects/PROJECT/memory/abc-12-notes.md", memory("ABC-12 notes: rows.")),
                          (".claude/projects/PROJECT/memory/MEMORY.md", "- ABC-12 notes")):
            path = os.path.join(folder, "home", rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as fh:
                fh.write(body)
        orhome = os.path.join(folder, "home", ".monot")
        os.makedirs(os.path.join(orhome, "extract"))
        with open(os.path.join(orhome, "extract", "S1.json"), "w") as fh:
            json.dump(dict(transcript="/gone/S1.jsonl", identity="github.com/acme/app", main="/gone", cursor=120,
                           ended=True), fh)
        os.makedirs(os.path.join(orhome, "log"))
        with open(os.path.join(orhome, "log", "monot.jsonl"), "w") as fh:
            fh.write(json.dumps(dict(event="extract", session="S0", to=10, new=3, reconciled=2, cost=0.01, at=1767225600000)) + "\n")
        case = dict(repo="github.com/acme/app", branch="feat/abc-12",
                    steps=[dict(run="capture", session="S1", bytes=turn_one, branch="feat/abc-12"),
                           dict(run="capture", session="S1", bytes=len(text.encode()), branch="feat/abc-12"),
                           dict(run="extract")],
                    questions=[dict(name="the record's last ask and answer", checks=[
                        dict(kind="record", branch="feat/abc-12", section="Last ask", equals="ship ABC-12 now"),
                        dict(kind="record", branch="feat/abc-12", section="Last answer", starts="ABC-12 is shipped")]),
                               dict(name="no live memory says ABC-12 is open", checks=[
                                   dict(grep="ABC-12", jev="Does it say that ABC-12 is open?", want="none")]),
                               dict(name="the old text is in replaced/ and every memory is live", checks=[
                                   dict(glob=".monot/repos/**/replaced/*.md", grep="planned", want="some"),
                                   dict(jev="Is it live?", want="all")]),
                               dict(name="reconciled 2, and the cursor stays", checks=[
                                   dict(kind="log", event="extract", field="reconciled", at_least=2),
                                   dict(kind="cursor", session="S1", equals=120)]),
                               dict(name="stats --job and daily count the same new facts", checks=[
                                   dict(kind="parity", field="new")]),
                               dict(name="recall finds a memory that says ABC-12 is open", checks=[
                                   dict(recall=[dict(query="ABC-12 rows", k=5), dict(query="ABC-12 open", k=5)],
                                        jev="Does it say that ABC-12 is open?", want="some")])])
        with open(os.path.join(folder, "case.json"), "w") as fh:
            json.dump(case, fh)
        asked = []

        def says(question, texts):
            asked.append((question, sorted(texts)))
            return [0.9 if "is open" in t or question == "Is it live?" else 0.1 for t in texts]

        lines = harness.replay_case(folder, binary=harness.BINARY, says=says)
        self.assertEqual(lines[1:], ["1. the record's last ask and answer: 1/1", "2. no live memory says ABC-12 is open: 0/1",
                                     "3. the old text is in replaced/ and every memory is live: 1/1",
                                     "4. reconciled 2, and the cursor stays: 1/1",
                                     "5. stats --job and daily count the same new facts: 1/1",
                                     "6. recall finds a memory that says ABC-12 is open: 1/1", "Provider cost: $0.01.",
                                     "Reconciles: 0 applied over 1 run, 0 checked; supersede 0.7 or more: n/a; kept 0.5 or more: n/a."])
        kept = os.path.join(lines[0].split(" kept in ")[1], "1")
        with open(os.path.join(kept, "extract", "S1.json")) as fh:
            entry = json.load(fh)
        project = os.path.basename(os.path.dirname(entry["transcript"]))
        self.assertEqual((project[-2:], entry["main"][-2:]), ("-w", "/w"), "the run file points at the copies")
        with open(os.path.join(kept, "log", "monot.jsonl")) as fh:
            self.assertIn('"off":"no extract.toml"', fh.read(), "a case without a provider runs the worker, off")
        self.assertFalse(glob.glob(os.path.join(kept, "index.db*")))
        with open(os.path.join(kept, "checks.json")) as fh:
            checks = json.load(fh)
        self.assertEqual(checks[1]["checks"][0]["saw"], {".monot/repos/github.com/acme/app/abc-12-open.md": 0.9,
                                                         ".claude/projects/%s/memory/abc-12-notes.md" % project: 0.1})
        self.assertEqual(checks[4]["checks"][0]["saw"], dict(binary=3, harness=3))
        recalled = checks[5]["checks"][0]["saw"]
        self.assertEqual((recalled[".monot/repos/github.com/acme/app/abc-12-open.md"],
                          recalled[".claude/projects/%s/memory/abc-12-notes.md" % project]), (0.9, 0.1),
                         "each memory both searches return is judged once, the built-in one in its scratch folder")
        self.assertNotIn(".monot/global/deploy-days.md", recalled, "live, but no search returns it")
        with open(os.path.join(kept, "log", "monot.jsonl")) as fh:
            self.assertEqual([e["tool"] for e in map(json.loads, fh) if e["event"] == "mcp"], ["recall", "recall"])
        self.assertEqual(asked[0], ("Does it say that ABC-12 is open?", ["ABC-12 is open.\n\nABC-12 is open.",
                                                                         "ABC-12 notes: rows.\n\nABC-12 notes: rows."]),
                         "the live memories that name ABC-12: no expired one, no copy in replaced/, no MEMORY.md")
        self.assertEqual(len(asked[1][1]), 3, "the global memory is live too")

    def xr_live(self):
        """A made-up live home: four sessions' transcripts, queue entries and extract log lines around a window from
        2026-01-08 to 2026-01-15."""
        live = os.path.dirname(harness.EVAL)
        os.makedirs(os.path.join(live, "extract"))
        os.makedirs(os.path.join(live, "log"))
        cuts = {}
        for sid, day in (("late", 12), ("early", 10), ("struck", 11), ("before", 6)):
            lines = [user("2026-01-%02dT09:00:00Z" % day, "work on the exports", "feat-a"),
                     said("2026-01-%02dT09:05:00Z" % day, "Done.", "feat-a", sid),
                     user("2026-01-%02dT18:00:00Z" % day, "one more thing", "feat-a")]
            text = "".join(json.dumps(o) + "\n" for o in lines)
            cuts[sid] = len(text) - len(json.dumps(lines[-1]) + "\n")
            path = os.path.join(harness.PROJECTS, "-w-app", sid + ".jsonl")
            with open(path, "w") as fh:
                fh.write(text)
            with open(os.path.join(live, "extract", sid + ".json"), "w") as fh:
                json.dump(dict(transcript="/gone/%s.jsonl" % sid if sid == "late" else path, identity="github.com/someone/app",
                               main="/w/app", cursor=0, ended=True, strikes=0, failed=False), fh)
        ms = lambda day, hour=12: int(datetime(2026, 1, day, hour, tzinfo=timezone.utc).timestamp() * 1000)
        log = [dict(event="extract", session="late", at=ms(5), to=40),
               dict(event="extract", session="late", at=ms(7), to=90),
               dict(event="extract", session="late", at=ms(12), to=120),
               dict(event="extract", session="late", at=ms(12, 20), to=cuts["late"]),
               dict(event="extract", session="early", at=ms(10, 20), to=cuts["early"]),
               dict(event="extract", session="struck", at=ms(11, 20), strike="invalid json"),
               dict(event="extract", session="before", at=ms(6), to=cuts["before"]),
               dict(event="extract", session="late", at=ms(16), to=999)]
        with open(os.path.join(live, "log", "monot.jsonl"), "w") as fh:
            fh.writelines(json.dumps(e) + "\n" for e in log)
        return live, cuts

    def test_extraction_replay_plan(self):
        live, cuts = self.xr_live()
        start, end = datetime(2026, 1, 8, tzinfo=timezone.utc), datetime(2026, 1, 15, tzinfo=timezone.utc)
        plan = harness.xr_plan(live, start, end)
        self.assertEqual([s["session"] for s in plan], ["early", "late"], "session-end order; no successful run in the window, no session")
        self.assertEqual([(s["cut"], s["cursor"]) for s in plan], [(cuts["early"], 0), (cuts["late"], 90)],
                         "the largest cut in the window, the largest before it")
        self.assertEqual(plan[0]["time"], datetime(2026, 1, 10, 9, 5, tzinfo=timezone.utc), "the last turn before the cut")
        self.assertEqual(plan[1]["path"], os.path.join(harness.PROJECTS, "-w-app", "late.jsonl"), "found by session when the path is gone")

    def test_extraction_replay_window(self):
        cases = [dict(at="2026-01-12T10:00:00Z"), dict(at="2026-01-10T10:00:00Z"), dict(at="2026-01-16T09:59:59Z")]
        self.assertEqual(harness.xr_window(cases), (datetime(2026, 1, 3, 10, tzinfo=timezone.utc),
                                                    datetime(2026, 1, 16, 9, 59, 59, tzinfo=timezone.utc)))
        with self.assertRaises(SystemExit):
            harness.xr_window(cases + [dict(at="2026-01-17T10:00:00Z")])

    def test_extraction_replay_start_store_and_expiry(self):
        live, orhome = os.path.dirname(harness.EVAL), os.path.join(harness.EVAL, "run", "home", ".monot")
        repo = os.path.join(live, "repos", "github.com", "someone", "app")
        os.makedirs(os.path.join(repo, "replaced"))
        fact = lambda source, body, expires="": "---\nname: n\nsource: S %s\n%s---\n\n%s\n" % (
            source, expires and "expires: %s\n" % expires, body)
        for name, text in (("deploy.md", fact("2026-01-01T00:00:00Z", "Deploy is frozen.", "2026-01-12")),
                           ("rule.md", fact("2026-01-02T00:00:00Z", "Deploy on Fridays.")),
                           ("later.md", fact("2026-01-09T00:00:00Z", "Born in the window.")),
                           ("replaced/rule.2026-01-09T000000Z.md", fact("2026-01-02T00:00:00Z", "Deploy on Mondays."))):
            with open(os.path.join(repo, name), "w") as fh:
                fh.write(text)
        tracked = harness.xr_start_store(live, orhome, datetime(2026, 1, 8, tzinfo=timezone.utc), {})
        copy = os.path.join(orhome, "repos", "github.com", "someone", "app")
        self.assertEqual(sorted(os.listdir(copy)), ["deploy.md", "rule.md"], "born before the start, no replaced/")
        self.assertIn("Deploy on Mondays.", harness.read_text(os.path.join(copy, "rule.md")), "the version at the start")
        self.assertEqual(os.stat(os.path.join(copy, "rule.md")).st_mtime, datetime(2026, 1, 2, tzinfo=timezone.utc).timestamp())
        self.assertEqual(list(tracked), [os.path.join(copy, "deploy.md")])
        at = lambda day: datetime(2026, 1, day, 9, tzinfo=timezone.utc)
        has = lambda: "expires: 2026-01-12" in harness.read_text(os.path.join(copy, "deploy.md"))
        for day, want in ((11, False), (12, True), (13, True), (10, False)):
            harness.xr_expiry(tracked, at(day))
            self.assertEqual(has(), want, "day %d" % day)
        with open(os.path.join(copy, "deploy.md"), "w") as fh:
            fh.write(fact("2026-01-01T00:00:00Z", "Deploy is open.", "2026-02-01"))
        harness.xr_expiry(tracked, at(11))
        self.assertEqual(tracked, {}, "a fact the replay rewrote leaves the list")
        self.assertIn("expires: 2026-02-01", harness.read_text(os.path.join(copy, "deploy.md")))

    def test_extraction_replay_of_a_renamed_repo(self):
        live, orhome = os.path.dirname(harness.EVAL), os.path.join(harness.EVAL, "run", "home", ".monot")
        fact = lambda source, body, expires="": "---\nname: n\nsource: S %s\n%s---\n\n%s\n" % (
            source, expires and "expires: %s\n" % expires, body)
        for repo, name, text in (("new-name", "deploy.md", fact("2026-01-01T00:00:00Z", "Deploy is frozen.", "2026-01-12")),
                                 ("new-name", "rule.md", fact("2026-01-02T00:00:00Z", "Deploy on Fridays.")),
                                 ("new-name", "later.md", fact("2026-01-09T00:00:00Z", "Born in the window.")),
                                 ("new-name", "replaced/rule.2026-01-09T000000Z.md", fact("2026-01-02T00:00:00Z", "Deploy on Mondays.")),
                                 ("new-name-two", "other.md", fact("2026-01-02T00:00:00Z", "Another repo.")),
                                 ("kept", "kept.md", fact("2026-01-02T00:00:00Z", "Still here."))):
            path = os.path.join(live, "repos", "github.com", "someone", repo, name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as fh:
                fh.write(text)
        main = temp_dir(self)
        os.makedirs(os.path.join(main, ".git"))
        with open(os.path.join(main, ".git", "config"), "w") as fh:
            fh.write('[remote "origin"]\n\turl = git@github.com:someone/new-name.git\n')
        old = "github.com/someone/old-name"
        renamed = harness.xr_renamed(live, [(old, None), (old, main), ("github.com/someone/kept", main),
                                            ("github.com/someone/lost", "/nonexistent/lost"), ("", None)])
        self.assertEqual(renamed, {old: "github.com/someone/new-name"},
                         "only an identity with no live folder whose main checkout's origin has one now")
        start = datetime(2026, 1, 8, tzinfo=timezone.utc)
        tracked = harness.xr_start_store(live, orhome, start, renamed)
        copy = os.path.join(orhome, "repos", old)
        self.assertEqual(sorted(os.listdir(copy)), ["deploy.md", "rule.md"], "born before the start, no other repo's facts")
        self.assertIn("Deploy on Mondays.", harness.read_text(os.path.join(copy, "rule.md")), "the version at the start")
        self.assertEqual(os.stat(os.path.join(copy, "rule.md")).st_mtime, datetime(2026, 1, 2, tzinfo=timezone.utc).timestamp())
        self.assertIn(os.path.join(copy, "deploy.md"), tracked)
        self.assertTrue(os.path.isfile(os.path.join(orhome, "repos", "github.com", "someone", "new-name", "rule.md")),
                        "the identity of today keeps its copy")
        self.assertEqual(sorted(harness.memories_at(dict(repo=old), None, start, orhome)), [old + "/deploy", old + "/rule"],
                         "the cases find them under the identity the replay runs with")
        os.makedirs(os.path.join(live, "log"))
        with open(os.path.join(live, "log", "monot.jsonl"), "w") as fh:
            fh.write(json.dumps(dict(event="mcp", tool="remember", address=old + "/later",
                                     at=int(datetime(2026, 1, 9, tzinfo=timezone.utc).timestamp() * 1000))) + "\n")
        self.assertEqual([(a, p) for _, a, p in harness.xr_remembers(live, start, datetime(2026, 1, 15, tzinfo=timezone.utc), renamed)],
                         [(old + "/later", os.path.join(live, "repos", "github.com", "someone", "new-name", "later.md"))],
                         "a remember call under the old identity reads the file under the new one")

    def test_a_case_home_turns_picks_on_and_keeps_extraction_on(self):
        with tempfile.TemporaryDirectory() as orhome:
            harness.pick_home(orhome, "model = \"made-up\"\nextract = false\npick = false\n")
            with open(os.path.join(orhome, "extract.toml")) as fh:
                self.assertEqual(fh.read(), "model = \"made-up\"\npick = true\n")

    def test_pick_cap_reads_extract_toml_like_settings_load(self):
        toml = 'provider = "claude-code"\nmodel = "made-up"\n'
        for line, want in (("", 50), ("pick_cap = 20\n", 20), ('pick_cap = "4"\n', 4), ("pick_cap =\n", 50),
                           ("pick_cap = lots\n", 50), ("pick_cap = -3\n", 50), ("pick_cap = 1_0\n", 50), ("pick_cap = 18446744073709551616\n", 50), ("pick_cap = 0\n", 0),
                           ("pick_cap = 7\npick_cap = 30\n", 7)):
            self.assertEqual(harness.pick_cap(toml + line), want, line)

    def test_the_replay_waits_for_a_pick_below_the_pick_cap(self):
        orhome = temp_dir(self)
        binary = os.path.join(orhome, "monot")
        with open(binary, "w") as fh:
            fh.write("#!/bin/sh\ncat >/dev/null\n")
        os.chmod(binary, 0o755)
        case = dict(id="C1", session="capped", at="2030-01-01T00:00:00Z", prompt="why do exports fail on empty rows",
                    repo="", branch="", folder="/nonexistent/app", state=dict(picks=15, ledger=[]))
        waited = []
        wait = lambda log, sid: waited.append(sid) or dict(event="pick", session=sid, memory=None, skip="error", cost=0)
        toml = 'provider = "claude-code"\nmodel = "made-up"\n'
        fake = temp_dir(self)
        with open(os.path.join(fake, "claude"), "w") as fh:
            fh.write("#!/bin/sh\nexit 1\n")
        os.chmod(os.path.join(fake, "claude"), 0o755)
        with unittest.mock.patch.dict(os.environ, MONOT_HOME=orhome, PATH=fake + ":/usr/bin:/bin"), \
                unittest.mock.patch.object(harness, "wait_pick", wait):
            for text, want in ((toml + "pick_cap = 10\n", []), (toml + "pick_cap = 20\n", ["capped"])):
                del waited[:]
                harness.replay_cases(binary, [case], {}, text)
                self.assertEqual(waited, want, "15 earlier picks against a cap of %d" % harness.pick_cap(text))

    def test_extraction_replay_retries_a_failed_session_once(self):
        orhome = os.path.join(harness.EVAL, "home")
        os.makedirs(os.path.join(orhome, "extract"))
        s = dict(session="s1", cut=500, cursor=40, identity="github.com/someone/app", main="/w/app")
        entry = os.path.join(orhome, "extract", "s1.json")

        def job(results):
            def run():
                with open(entry) as fh:
                    e = json.load(fh)
                self.assertEqual((e["cursor"], e["strikes"], e["failed"]), (40, 0, False), "a fresh entry each time")
                e.update(results.pop(0))
                with open(entry, "w") as fh:
                    json.dump(e, fh)
            return run

        self.assertEqual(harness.xr_session(s, "/t.jsonl", orhome, "", job([dict(failed=True), dict(cursor=500)]))[:2], (2, True))
        tries, retried, e = harness.xr_session(s, "/t.jsonl", orhome, "", job([dict(failed=True), dict(failed=True)]))
        self.assertEqual((tries, retried, e["failed"]), (2, True, True), "failed twice is recorded as failed")
        tries, retried, e = harness.xr_session(s, "/t.jsonl", orhome, "", job([dict(failed=False)] * 8))
        self.assertEqual((tries, retried, e["failed"]), (8, False, False), "at most 8 tries")
        harness.xr_session(s, "/t.jsonl", orhome, "/run/folders/abc", job([dict(cursor=500)]))
        with open(entry) as fh:
            self.assertEqual(json.load(fh)["folder"], "/run/folders/abc", "the queue entry names the session's folder")

    def test_extraction_replay_gives_each_session_its_folder_as_it_stood(self):
        main, run = temp_dir(self), temp_dir(self)
        env = dict(os.environ, GIT_AUTHOR_NAME="Test", GIT_AUTHOR_EMAIL="test@example.invalid",
                   GIT_COMMITTER_NAME="Test", GIT_COMMITTER_EMAIL="test@example.invalid")

        def commit(text, when):
            with open(os.path.join(main, "GLOSSARY.md"), "w") as fh:
                fh.write(text)
            dated = dict(env, GIT_AUTHOR_DATE=when, GIT_COMMITTER_DATE=when)
            for args in (["add", "."], ["commit", "-qm", text]):
                subprocess.run(["git", "-C", main] + args, env=dated, check=True, capture_output=True)

        subprocess.run(["git", "-C", main, "init", "-q", "-b", "main"], check=True)
        commit("old terms", "2026-01-05T10:00:00Z")
        subprocess.run(["git", "-C", main, "checkout", "-qb", "feat/x"], check=True)
        commit("branch terms", "2026-01-06T10:00:00Z")
        commit("later terms", "2026-01-08T10:00:00Z")
        subprocess.run(["git", "-C", main, "checkout", "-q", "main"], check=True)
        glossary = lambda folder: harness.read_text(os.path.join(folder, "GLOSSARY.md"))
        at = datetime(2026, 1, 7, tzinfo=timezone.utc)

        folder = harness.xr_folder(run, main, "feat/x", at)
        self.assertEqual(glossary(folder), "branch terms", "the branch's last commit before the session's time")
        self.assertTrue(os.path.isdir(os.path.join(folder, ".git")), "a checkout that git ls-files can read")
        shutil.rmtree(folder)
        self.assertEqual(glossary(harness.xr_folder(run, main, "feat/x", at)), "branch terms",
                         "a checkout deleted after its session is made again for the next one")
        self.assertEqual(glossary(harness.xr_folder(run, main, "gone/branch", at)), "old terms",
                         "a deleted branch falls back to the main checkout's HEAD")
        self.assertEqual(harness.xr_folder(run, main, "feat/x", datetime(2026, 1, 1, tzinfo=timezone.utc)), "",
                         "no commit before the session's time")
        self.assertEqual(harness.xr_folder(run, "/nonexistent/app", "feat/x", at), "", "the main checkout is gone")
        self.assertEqual(subprocess.run(["git", "-C", main, "worktree", "list"], capture_output=True, text=True).stdout.count("\n"), 1,
                         "the main checkout gets no worktree")

        transcript = os.path.join(run, "t.jsonl")
        with open(transcript, "w") as fh:
            fh.write(json.dumps(dict(type="user", gitBranch="main")) + "\n" + json.dumps(dict(type="user", gitBranch="feat/x")) + "\n")
        size = os.path.getsize(transcript)
        self.assertEqual(harness.xr_branch(transcript, size), "feat/x")
        self.assertEqual(harness.xr_branch(transcript, size // 2), "main", "only the bytes before the cut")

    def test_extraction_replay_after_the_last_session(self):
        orhome = os.path.join(harness.EVAL, "home")
        repo = os.path.join(orhome, "repos", "github.com", "someone", "app")
        os.makedirs(os.path.join(repo, "replaced"))
        files = {"deploy.md": "---\nname: deploy\nsource: S0 2026-01-01T00:00:00Z\nupdated: s1 2026-01-10T08:30:00Z\n"
                              "expires: 2026-03-02\n---\n\nDeploy is frozen.\n",
                 "replaced/deploy.2026-02-16T101010Z.md": "---\nname: deploy\nsource: S0 2026-01-01T00:00:00Z\n---\n\nOld.\n",
                 "new.md": "---\nname: new\nsource: s1 2026-01-10T09:00:00Z\nexpires: 2026-03-02\n---\n\nNew.\n",
                 "old.md": "---\nname: old\nsource: S0 2026-01-01T00:00:00Z\nexpires: 2026-01-05\n---\n\nOld.\n",
                 "kept.md": "---\nname: kept\nsource: S0 2026-01-01T00:00:00Z\nexpires: 2026-03-30\n---\n\nKept.\n"}
        for name, text in files.items():
            with open(os.path.join(repo, name), "w") as fh:
                fh.write(text)
        s = dict(session="s1", identity="github.com/someone/app", time=datetime(2026, 1, 10, 12, tzinfo=timezone.utc))
        renamed = set()
        harness.xr_rename(orhome, s, renamed)
        self.assertEqual(os.listdir(os.path.join(repo, "replaced")), ["deploy.2026-01-10T090000Z.md"],
                         "named for the latest time the session wrote")
        kept = os.path.join(repo, "kept.md")
        tracked = {kept: (files["kept.md"], files["kept.md"].replace("expires: 2026-03-30\n", ""), "2026-03-30")}
        with open(kept, "w") as fh:
            fh.write(tracked[kept][1])
        harness.xr_after(orhome, tracked, "2026-02-16")
        expires = lambda name: harness.front(os.path.join(repo, name), "expires")
        self.assertEqual([expires(n) for n in ("deploy.md", "new.md", "old.md", "kept.md")],
                         ["2026-01-24", "2026-01-24", "2026-01-05", "2026-03-30"],
                         "updated or source + 14 days; an old one stays; a start-store one gets its line back")

    def test_extraction_replay_outcome(self):
        row = lambda useful, precision, failed=(): dict(useful=useful, precision=precision, shown=100, gate_shown=50,
                                                        gate_useful=25, origins=dict(builtin=[1, 1], remember=[0, 0], start=[2, 1], extract=[3, 1]),
                                                        gotcha_shown=4, gotcha_useful=2, facts=9, strikes=1, failed=list(failed), cost=1.5)
        runs = lambda *rows: dict(zip(harness.XR_RUNS, rows))
        outcome = lambda done: harness.xr_outcome(done)["outcome"]
        self.assertEqual(outcome(runs(row(56, .5), row(64, .5), row(58, .5), row(57, .5), row(55, .5), row(65, .5))), "Build",
                         "chg2 is one lower pair, against ref2")
        self.assertEqual(outcome(runs(row(56, .5), row(64, .5), row(58, .5), row(56, .5), row(55, .5), row(65, .5))),
                         "Do-not-build, gain not shown")
        self.assertEqual(outcome(runs(row(56, .5), row(54, .5), row(63, .45))), "Do-not-build, gain not shown, stopped early")
        self.assertEqual(outcome(runs(row(56, .5), row(46, .5), row(60, .5))), "Do-not-build, harm", "the gap is past the spread")
        self.assertEqual(outcome(runs(row(56, .5), row(70, .3), row(60, .45))), "Do-not-build, harm", "the guard fails")
        self.assertEqual(outcome(runs(row(0, None), row(0, None), row(0, None))), "Do-not-build, gain not shown, stopped early")
        done = runs(row(56, .5), row(54, .5, ["abcdef123456"]), row(63, .45))
        self.assertEqual(harness.xr_lower(done), [("chg1", "ref1"), ("chg1", "ref2")])
        lines, _ = harness.xr_report("cand", "/sets/week", dict(ref="/b/ref", chg="/b/chg"), done,
                                     datetime(2026, 1, 20, tzinfo=timezone.utc))
        report = "\n".join(lines)
        for part in ("| chg1 | 100 | 54 | 50.0% | 50/25 | 1/1 | 0/0 | 2/1 | 3/1 | 4/2 | 9 | 1 | abcdef12 | $1.50 |",
                     "2 of 2: chg1 with ref1, chg1 with ref2.", "minus the reference spread 5.0 points",
                     "is -5.5 rows, against a reference spread of 7 rows.", "**Do-not-build, gain not shown, stopped early**"):
            self.assertIn(part, report)

    def test_report_args(self):
        self.assertEqual(harness.report_args([]), (harness.BINARY, False), "picks are off by default")
        self.assertEqual(harness.report_args(["--picks"]), (harness.BINARY, True))
        self.assertEqual(harness.report_args(["--binary", "x/monot"]), (os.path.abspath("x/monot"), False))
        self.assertEqual(harness.report_args(["--binary", "x/monot", "--picks"]), (os.path.abspath("x/monot"), True))
        for wrong in (["--pick"], ["--picks", "--picks"], ["--binary"], ["--binary", "--picks"], ["--picks", "--binary", "x"]):
            self.assertIsNone(harness.report_args(wrong), wrong)

    def test_rules(self):
        edit, commit = ("Edit", {}), ("Bash", dict(command="git -C /w/app commit -m x"))
        turns = [dict(branch_end="feat-b", tools=[edit]), dict(branch_end="feat-a", tools=[("Bash", {})]),
                 dict(branch_end="feat-a", tools=[commit]), dict(branch_end="feat-a", tools=[])]
        s, push = dict(turns=turns, real=turns[3:], tickets=set()), dict(branch="feat-a", aliases=set())
        self.assertEqual([harness.is_late(s, dict(push, turn=i)) for i in (2, 3)], [False, True], "only feat-a's own commit counts")
        self.assertEqual(harness.verdict(s, push), "unjudged")
        self.assertEqual(harness.verdict(dict(s, real=turns[:2]), push), "wrong")
        self.assertEqual(harness.verdict(dict(s, real=turns[1:]), push), "right")
        lo, hi = harness.wilson(67, 100)
        self.assertEqual((round(lo, 2), round(hi, 2)), (0.57, 0.75))
        found = harness.mine("PR #345 at abc1234 in /w/app/src/export.py, line 346", "/w/app")
        self.assertTrue(harness.present("commits", "abc1234def", found))
        self.assertTrue(harness.present("paths", "src/export.py", found))
        self.assertFalse(harness.present("prs", "346", found))
        tails = 'cat "$d"/.cache/a.jsonl ${d}/src/a.py $d/.cache/b.jsonl {root}/src/b.py src/app/[id]/team/route.ts ' \
                '~/x/*/hooks/hooks.json https://example.com/owner/repo.git s3://my-bucket/dir/a.html origin/main:api-docs/a.mdx'
        self.assertEqual(harness.PATH.findall(tails), [], "the tail of a longer token is not a path, as in src/turn.rs")
        self.assertEqual(harness.PATH.findall('cat "/w/app/a.py" (\'src/b.py\') **src/c.py** x="src/d.py"'),
                         ["/w/app/a.py", "src/b.py", "src/c.py", "src/d.py"])
        for url in ("git@github.com:someone/app.git", "https://github.com/someone/app", "ssh://git@github.com:22/someone/app/"):
            self.assertEqual(harness.normalize(url), "github.com/someone/app")
        pool = [("big", i) for i in range(8)] + [("small", i) for i in range(2)]
        self.assertEqual(sorted(r for r, _ in harness.draw(pool, 5, random.Random(1))), ["big"] * 4 + ["small"])


if __name__ == "__main__":
    unittest.main()
