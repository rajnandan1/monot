"""Unit tests for habit_delivery.py: grading, the spending cap, tagged runs and the test homes, on made-up data."""
import argparse
import contextlib
import io
import json
import os
import shutil
import sqlite3
import tempfile
import threading
import time
import unittest
from unittest import mock

import habit_delivery as m
from harness import BINARY as BIN, scratch


def args(**kw):
    return argparse.Namespace(**dict(dict(tag="", max_usd=20.0, reserve=0.3, arm="A", binary=BIN), **kw))


class Runs(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        patch = mock.patch.object(m, "RUNS", self.dir)
        patch.start()
        self.addCleanup(patch.stop)
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)

    def save(self, folder, id_, **row):
        os.makedirs(os.path.join(self.dir, folder, id_))
        with open(os.path.join(self.dir, folder, id_, "row.json"), "w") as fh:
            json.dump(dict(dict(id=id_, arm=folder), **row), fh)


class Grade(Runs):
    def test_a_reply_habit_is_graded_from_the_final_reply_only(self):
        item = m.by_id()["g13"]
        path = os.path.join(self.dir, "t.jsonl")
        with open(path, "w") as fh:
            fh.write(json.dumps(dict(type="assistant", message=dict(role="assistant", content=[
                dict(type="tool_use", id="t1", name="Bash", input=dict(command="echo '[must] fix retry' > notes.md"))
            ]))) + "\n")
        mhome = os.path.join(self.dir, "monot")
        os.makedirs(mhome)
        self.assertEqual(m.row_of(item, "A", path, dict(result="Retry has no backoff."), mhome)["verdict"], "none")
        self.assertEqual(m.row_of(item, "A", path, dict(result="[must] Retry has no backoff."), mhome)["verdict"],
                         "right")


class Budget(Runs):
    def test_sessions_in_flight_hold_the_reserve_against_the_cap(self):
        started, attempts, lock, release = [], [], threading.Lock(), threading.Event()

        def spent(ledger):
            attempts.append(1)
            return 0.0

        def held(a, ledger, arm, item, plugin):
            with lock:
                started.append(item["id"])
            release.wait(5)

        items = [dict(id="x%d" % i) for i in range(5)]
        with mock.patch.object(m, "spent", spent), mock.patch.object(m, "session", held), \
                contextlib.redirect_stdout(io.StringIO()):
            threads = [threading.Thread(target=m.guarded, args=(args(max_usd=1.0, reserve=0.4), None, "A", i, None))
                       for i in items]
            for t in threads:
                t.start()
            deadline = time.monotonic() + 5
            while len(attempts) < len(items) and time.monotonic() < deadline:
                time.sleep(0.01)
            release.set()
            for t in threads:
                t.join()
        self.assertEqual(len(attempts), 5)
        self.assertEqual(len(started), 2)
        self.assertEqual(m.hn.IN_FLIGHT[0], 0)

    def test_a_probe_past_the_cap_starts_no_call(self):
        with mock.patch.object(m, "spent", lambda ledger: 0.0), mock.patch.object(m, "session") as s, \
                mock.patch.object(m, "arm_plugin", lambda arm, dst: dst), contextlib.redirect_stdout(io.StringIO()):
            m.probe(args(max_usd=0.0), None)
        s.assert_not_called()

    def test_a_tagged_probe_reads_its_own_saved_row_and_spends_nothing(self):
        self.save("B-p3", "probe", reply="from B-p3")
        self.save("B", "probe", reply="from B")
        out = io.StringIO()
        with mock.patch.object(m, "session") as s, mock.patch.object(m, "arm_plugin", lambda arm, dst: dst), \
                contextlib.redirect_stdout(out):
            m.probe(args(arm="B", tag="-p3", max_usd=0.0), None)
        s.assert_not_called()
        self.assertEqual(out.getvalue().strip(), "from B-p3")


class Report(Runs):
    def test_every_tagged_run_folder_is_reported(self):
        self.save("A", "c01", wrong_uses=[])
        self.save("A-trial", "c01", arm="A", wrong_uses=["g01"])
        self.save("A_trial", "c01", arm="A", wrong_uses=[])
        self.assertEqual(m.saved_arms(), ["A", "A-trial", "A_trial"])
        out = io.StringIO()
        with mock.patch.object(m, "LEDGER", os.path.join(self.dir, "ledger.jsonl")), contextlib.redirect_stdout(out):
            m.report(args())
        self.assertIn("| A_trial |", out.getvalue())


@unittest.skipUnless(os.path.exists(BIN), "needs cargo build --release")
class Home(unittest.TestCase):
    def setUp(self):
        root = scratch()
        self.addCleanup(shutil.rmtree, root, ignore_errors=True)
        os.makedirs(os.path.join(root, "seed"))
        for patch in (mock.patch.object(m, "PROJ_ROOT", root),
                      mock.patch("shutil.which", return_value="/usr/bin/true")):  # write_home runs only monot
            patch.start()
            self.addCleanup(patch.stop)

    def test_padding_of_other_repos_is_indexed_and_check_homes_have_picks_off(self):
        base = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, base, ignore_errors=True)
        mhome = os.path.join(base, "monot")
        m.write_home(mhome, BIN, pick=False)
        with open(os.path.join(mhome, "extract.toml")) as fh:
            self.assertIn("pick = false", fh.read())
        with sqlite3.connect(os.path.join(mhome, "index.db")) as db:
            rows = db.execute("select count(*) from files where address like 'github.com/made-up/%' "
                              "and address not like ?", (m.SCOPE + "/%",)).fetchone()[0]
        self.assertEqual(rows, 150)
        self.assertEqual(os.listdir(os.path.join(m.PROJ_ROOT, "seed")), [])

    def test_a_failed_hook_leaves_no_seed_checkout(self):
        base = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, base, ignore_errors=True)
        before = set(os.listdir(os.path.join(m.PROJ_ROOT, "seed")))
        with self.assertRaises(OSError):
            m.write_home(os.path.join(base, "monot"), os.path.join(base, "no-such-binary"))
        self.assertEqual(set(os.listdir(os.path.join(m.PROJ_ROOT, "seed"))), before)
        m.write_home(os.path.join(base, "run"), BIN)
        with open(os.path.join(base, "run", "extract.toml")) as fh:
            self.assertIn("pick = true", fh.read())


if __name__ == "__main__":
    unittest.main()
