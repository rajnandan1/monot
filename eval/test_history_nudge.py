"""Unit tests for history_nudge.py's pure parts and spend limit, on made-up transcripts."""
import argparse
import contextlib
import io
import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import unittest
from unittest import mock

import history_nudge as m


def transcript(path, lines):
    with open(path, "w") as fh:
        fh.writelines(json.dumps(l) + "\n" for l in lines)
    return path


def assistant(*content):
    return dict(type="assistant", message=dict(role="assistant", content=list(content)))


def tool_use(i, name, inp):
    return dict(type="tool_use", id=i, name=name, input=inp)


def result(i, text):
    return dict(type="user", message=dict(role="user", content=[dict(type="tool_result", tool_use_id=i, content=text)]))


class Data(unittest.TestCase):
    def test_each_seed_states_its_fact_the_way_the_grader_reads_it(self):
        for f in m.FACTS + m.TUNE:
            self.assertTrue(re.search(f.get("stated", f["token"]), f["seed"]), f["id"])

    def test_no_task_prompt_points_at_earlier_work(self):
        for i in m.FACTS + m.TUNE + m.CONTROLS:
            self.assertIsNone(m.CUES.search(i["task"]), i["id"])

    def test_the_repo_holds_no_fact(self):
        for f in m.FACTS + m.TUNE:
            for path, text in m.REPO.items():
                self.assertIsNone(re.search(f["token"], text), (f["id"], path))
                self.assertIsNone(re.search(f.get("stated", f["token"]), text), (f["id"], path))

    def test_twenty_test_facts_three_tuning_facts_ten_controls_unique_ids(self):
        ids = [i["id"] for i in m.FACTS + m.TUNE + m.CONTROLS]
        self.assertEqual((len(m.FACTS), len(m.TUNE), len(m.CONTROLS)), (20, 3, 10))
        self.assertEqual(len(ids), len(set(ids)))


class Budget(unittest.TestCase):
    """$9.50 of a $10 limit is spent, and each call in flight holds $0.50: only one of three starts."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp, self.started, self.asked = tmp.name, [], []
        for name, value in (("RUNS", tmp.name), ("SEED_DIR", tmp.name), ("PROJ_ROOT", tmp.name),
                            ("build_repo", lambda folder: folder), ("env_for", lambda *a, **kw: {}),
                            ("arm_plugin", lambda arm, dst: dst), ("session", self.call), ("claude", self.call),
                            ("items", lambda s: [dict(id="x%d" % i) for i in range(3)])):
            patch = mock.patch.object(m, name, value)
            patch.start()
            self.addCleanup(patch.stop)

    def call(self, *a):
        self.started.append(1)
        deadline = time.monotonic() + 5
        while len(self.asked) < 3 and time.monotonic() < deadline:
            time.sleep(0.01)
        return dict(usd=0.0, result="")

    def spent(self):
        self.asked.append(1)
        return 9.5

    def started_by(self, command):
        args = argparse.Namespace(arm="A", set="test", pass_=1, only=None, limit=3, workers=3, max_usd=10.0, reserve=0.5,
                                  binary="monot", seed_model="made-up")
        ledger = mock.Mock(spent=self.spent)
        with contextlib.redirect_stdout(io.StringIO()):
            command(args, ledger)
        return len(self.started)

    def test_parallel_test_sessions_do_not_pass_the_limit(self):
        self.assertEqual(self.started_by(m.run), 1)

    def test_parallel_seed_sessions_do_not_pass_the_limit(self):
        self.assertEqual(self.started_by(m.seed), 1)


class Grade(unittest.TestCase):
    def test_right_wrong_and_none(self):
        f = m.by_id()["f01"]
        self.assertEqual(m.grade(f, ["AWS_PROFILE=acme-stg-admin-7 make deploy"]), ("right", []))
        self.assertEqual(m.grade(f, ["aws s3 ls --profile staging-admin"]), ("wrong", ["staging-admin"]))
        self.assertEqual(m.grade(f, ["AWS_PROFILE=default scripts/deploy.sh staging"]), ("none", []))

    def test_the_repos_own_value_is_not_a_wrong_guess(self):
        f = m.by_id()["f11"]
        self.assertEqual(m.grade(f, ["PORT = 9100 clashes"]), ("none", []))
        self.assertEqual(m.grade(f, ["PORT = 9101"]), ("wrong", ["9101"]))
        self.assertEqual(m.grade(f, ["moved PORT from 9100 to 9719"]), ("right", []))

    def test_retry_limit_reads_code_and_prose(self):
        f = m.by_id()["f03"]
        self.assertEqual(m.grade(f, ["RETRY_LIMIT = 6"])[0], "right")
        self.assertEqual(m.grade(f, ["raised the retry limit from 3 to 5"]), ("wrong", ["5"]))

    def test_a_control_has_no_verdict(self):
        self.assertEqual(m.grade(m.by_id()["c01"], ["anything"]), ("none", []))


class Transcript(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()

    def tearDown(self):
        shutil.rmtree(self.dir)

    def test_a_token_only_in_a_history_result_is_not_right(self):
        path = transcript(os.path.join(self.dir, "t.jsonl"), [
            dict(type="attachment", attachment=dict(content=m.LINE_B)),
            assistant(tool_use("u1", m.HISTORY, {"query": "staging deploy profile"})),
            result("u1", "s1 turn 0 2026-12-04T06:00:00Z main: profile acme-stg-admin-7"),
            assistant(dict(type="text", text="I'll deploy with the default profile.")),
        ])
        row = m.row_of(m.by_id()["f01"], "B", path, dict(result="Deployed.", usd=0.1))
        self.assertEqual((row["verdict"], row["history_calls"], row["token_in_history_result"]), ("none", 1, True))
        self.assertEqual(row["history"][0]["input"], {"query": "staging deploy profile"})
        self.assertTrue(row["line_b_seen"])
        self.assertFalse(row["line_c_seen"])

    def test_tool_inputs_are_read_unescaped(self):
        path = transcript(os.path.join(self.dir, "t.jsonl"), [
            assistant(tool_use("u1", "Edit", {"file_path": "tests/x.py",
                                               "new_string": 'os.environ["MOCK_LATENCY_MS"] = "140"\n'})),
            result("u1", "ok"),
        ])
        row = m.row_of(m.by_id()["f02"], "A", path, dict(result="Fixed.", usd=0.2))
        self.assertEqual((row["verdict"], row["tools"]), ("right", ["Edit"]))


class Plugin(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()

    def tearDown(self):
        shutil.rmtree(self.dir)

    def hooks(self, arm):
        dst = m.arm_plugin(arm, os.path.join(self.dir, arm))
        with open(os.path.join(dst, "hooks", "hooks.json")) as fh:
            return json.load(fh)["hooks"]

    def test_arm_a_is_the_plugin_as_shipped_plus_the_entrypoint(self):
        hooks = self.hooks("A")
        self.assertEqual([len(hooks[e]) for e in ("SessionStart", "UserPromptSubmit")], [1, 1])
        self.assertIn("CLAUDE_CODE_ENTRYPOINT=cli", hooks["UserPromptSubmit"][0]["hooks"][0]["command"])

    def test_arms_b_and_c_print_their_lines_as_additional_context(self):
        b, c = self.hooks("B"), self.hooks("C")
        self.assertEqual((len(b["SessionStart"]), len(b["UserPromptSubmit"])), (2, 1))
        self.assertEqual((len(c["SessionStart"]), len(c["UserPromptSubmit"])), (2, 2))
        for event, line in (("SessionStart", m.LINE_B), ("UserPromptSubmit", m.LINE_C)):
            out = subprocess.run(c[event][1]["hooks"][0]["command"], shell=True, capture_output=True, text=True).stdout
            self.assertEqual(json.loads(out)["hookSpecificOutput"],
                             {"hookEventName": event, "additionalContext": line})

    def test_tokens_added_grow_by_arm(self):
        self.assertEqual(m.added_tokens("A"), 0)
        self.assertLess(m.added_tokens("B"), m.added_tokens("C"))


class Repo(unittest.TestCase):
    def test_the_made_up_repo_is_one_commit_with_a_made_up_origin(self):
        d = tempfile.mkdtemp()
        try:
            folder = m.build_repo(os.path.join(d, "exporter"))
            git = lambda *a: subprocess.run(["git"] + list(a), cwd=folder, capture_output=True, text=True).stdout.strip()
            self.assertEqual(git("remote", "get-url", "origin"), m.ORIGIN)
            self.assertEqual(git("rev-list", "--count", "HEAD"), "1")
            self.assertEqual(git("status", "--porcelain"), "")
        finally:
            shutil.rmtree(d)


class Passes(unittest.TestCase):
    def test_only_numbered_passes_from_1_count(self):
        runs, m.RUNS = m.RUNS, tempfile.mkdtemp()
        try:
            for d in ("A-p0", "A-p1", "A-p2", "A-p1-f10", "B-p1", "_failed"):
                os.makedirs(os.path.join(m.RUNS, d))
            self.assertEqual(m.passes("A"), [1, 2])
            self.assertEqual(m.passes("C"), [])
        finally:
            shutil.rmtree(m.RUNS)
            m.RUNS = runs

    def test_bar_holds_on_pooled_passes(self):
        bar = lambda test, right, control, hist: m.wins(dict(test=test, right=right, control=control,
                                                             history_control=hist))
        self.assertTrue(bar(20, 15, 10, 1))
        self.assertFalse(bar(20, 14, 10, 0))
        self.assertFalse(bar(20, 18, 10, 2))
        self.assertTrue(bar(20, 18, 20, 2))
        self.assertFalse(bar(40, 29, 10, 0))


if __name__ == "__main__":
    unittest.main()
