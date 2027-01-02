#!/usr/bin/env python3
"""public.py --codex: the public eval set as Codex sessions. Nothing here runs picks, and no real `codex` is called."""
import contextlib
import glob
import io
import json
import os
import shutil
import tempfile
import unittest
import unittest.mock

import harness
import public
import test_public

BINARY = harness.BINARY
RECORDED = os.path.join(public.REPO, "tests", "codex")
NOTIFIED = ("lanternfish-01", "quillcart-03")


def as_codex(case, sessions, account=None):
    folder = tempfile.mkdtemp()
    case.addCleanup(shutil.rmtree, folder)
    return public.as_codex(sessions, folder, account)


def lines_of(path):
    with open(path, encoding="utf-8") as fh:
        return [json.loads(line) for line in fh]


def shapes(lines):
    """Each line kind (type, event, item) with the names of its fields, nested ones by their path."""
    out = {}

    def walk(names, at, value):
        if isinstance(value, list):
            for x in value:
                walk(names, at, x)
        elif isinstance(value, dict):
            for key, x in value.items():
                # the keys of a FileChange's changes are file paths
                name = "*" if at.endswith(".changes") else key
                names.add("%s.%s" % (at, name))
                walk(names, "%s.%s" % (at, name), x)

    for line in lines:
        payload = line.get("payload") or {}
        kind = (line["type"], payload.get("type"), (payload.get("item") or {}).get("type"))
        walk(out.setdefault(kind, set()), "", line)
    return out


class CodexTranscripts(unittest.TestCase):
    def test_the_lines_have_the_line_kinds_and_field_names_of_a_recorded_file(self):
        recorded = shapes([line for path in glob.glob(os.path.join(RECORDED, "**", "*.jsonl"), recursive=True)
                           for line in lines_of(path)])
        _, sessions = public.load()
        written = shapes([line for s in as_codex(self, sessions, "made-up-account") for line in lines_of(s["path"])])
        self.assertEqual({kind[2] for kind in written if kind[2]},
                         {"UserMessage", "AgentMessage", "CommandExecution", "FileChange"})
        for kind, names in written.items():
            self.assertIn(kind, recorded)
            self.assertLessEqual(names - {".payload.creator_account_id"}, recorded[kind], kind)

    def test_a_tool_call_takes_its_codex_form(self):
        _, sessions = public.load()
        lines = [line for s in as_codex(self, sessions) for line in lines_of(s["path"])]
        items = [line["payload"]["item"] for line in lines if line["payload"].get("type") == "item_completed"]
        reads = [i["command"][-1] for i in items if i["type"] == "CommandExecution" and i["command"][-1].startswith("sed ")]
        self.assertEqual(len(reads), 38)
        self.assertRegex(reads[0], r"^sed -n '1,200p' /")
        self.assertEqual(sum(i["type"] == "CommandExecution" for i in items), 94 + 38)
        self.assertEqual(sum(i["type"] == "FileChange" for i in items), 41 + 5)

    def test_the_model_is_in_the_turn_context(self):
        _, sessions = public.load()
        sessions[0]["turns"][0]["groups"][0]["model"] = "made-up-model"  # the set's answers name no model
        lines = lines_of(as_codex(self, sessions[:1])[0]["path"])
        self.assertEqual(next(line["payload"]["model"] for line in lines if line["type"] == "turn_context"), "made-up-model")

    def test_a_prompt_that_only_names_the_notification_tag_stays_a_turn(self):
        asks = ["which log?", "The log shows a <task-notification> tag twice"]
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "made-up.jsonl")
            with open(path, "w") as fh:
                fh.writelines(json.dumps(dict(type="user", timestamp="2026-01-05T10:0%d:00Z" % n, message=dict(content=ask)))
                              + "\n" for n, ask in enumerate(asks))
            turns = [dict(line=n, ask=ask, branch_start="main", branch_end="main", end="", groups=[], tools=[], results=[])
                     for n, ask in enumerate(asks)]
            _, got = public.codex_transcript(dict(sid="made-up", cwd="/w/app", path=path, turns=turns), None)
        self.assertEqual([t["ask"] for t in got], asks)

    def test_a_task_notification_is_left_out_and_its_answer_stays_in_the_turn_before(self):
        _, sessions = public.load()
        codex = {s["sid"]: s for s in as_codex(self, sessions)}
        for s in sessions:
            there = codex[s["sid"]]
            notes = [i for i, t in enumerate(s["turns"]) if "<task-notification>" in t["ask"]]
            self.assertEqual(bool(notes), s["sid"] in NOTIFIED)
            self.assertEqual(len(there["turns"]), len(s["turns"]) - len(notes))
            self.assertNotIn("<task-notification>", json.dumps(lines_of(there["path"])))
            for i in notes:
                self.assertEqual([x for g in there["turns"][i - 1]["groups"] for x in g["text"]],
                                 [x for t in s["turns"][i - 1:i + 1] for g in t["groups"] for x in g["text"]])


@unittest.skipUnless(os.path.exists(BINARY), "needs cargo build --release, or MONOT_BINARY")
class CodexRun(unittest.TestCase):
    def test_the_gate_alone_gives_the_published_counts_with_both_coding_agents(self):
        with open(os.path.join(public.SET, "result.json")) as fh:
            published = json.load(fh)["gate_alone"]
        del published["latency"]
        memories, sessions = public.load()
        # result.json comes from the set before the brief cases, sessions 01 to 08. Remove this line, and set the count
        # of prompts below, when the maintainer publishes the results again.
        sessions = [s for s in sessions if int(s["sid"].rsplit("-", 1)[1]) <= 8]
        for codex in (False, True):
            there = as_codex(self, sessions) if codex else sessions
            r = public.replay(BINARY, memories, there, codex=codex)
            got = public.numbers("", memories, there, r)["gate_alone"]
            self.assertEqual(got.pop("latency")["prompts"], 65)
            self.assertEqual(got, published, "codex" if codex else "claude")
            self.assertEqual((r["errors"], r["unread"]), ([], 0), "the binary reads every Stop's transcript")

    def test_no_picks_writes_the_codex_result_files_and_needs_no_codex(self):
        root = test_public.tiny_set()
        self.addCleanup(shutil.rmtree, root)
        out = io.StringIO()
        with unittest.mock.patch.dict(os.environ, PATH="/usr/bin:/bin"), contextlib.redirect_stdout(out):
            public.main(["--codex", "--no-picks", "--binary", BINARY], root)
        with open(os.path.join(root, "RESULTS-codex.md")) as table, open(os.path.join(root, "result-codex.json")) as numbers:
            text, n = table.read(), json.load(numbers)
        self.assertEqual(text, out.getvalue())
        self.assertIn("on the public eval set as Codex sessions", text)
        self.assertNotIn("Claude", text)
        self.assertEqual((n["coding_agent"], n["gate_alone"]["carry_over"]), ("codex", dict(numerator=4, denominator=5)))
        self.assertFalse(os.path.exists(os.path.join(root, "result.json")))


class CodexLogin(unittest.TestCase):
    """The step of a run with picks that finds the login, against a made-up `codex` that only answers `login status`."""

    def setUp(self):
        self.folder = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.folder)
        self.env = dict(HOME=os.path.join(self.folder, "home"), MONOT_HOME=os.path.join(self.folder, "home", ".monot"),
                        CODEX_HOME=os.path.join(self.folder, "home", ".codex"), PATH="/usr/bin:/bin", MONOT_UPDATE="0")
        self.auth = os.path.join(self.folder, "auth.json")
        with open(self.auth, "w") as fh:
            json.dump(dict(tokens=dict(account_id="made-up-account")), fh)

    def install(self, script):
        path = os.path.join(self.folder, "bin", "codex")
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as fh:
            fh.write(script)
        os.chmod(path, 0o755)

    def login(self):
        with unittest.mock.patch.object(public, "default_install"), \
                unittest.mock.patch.dict(os.environ, PATH=os.path.join(self.folder, "bin")):
            return public.codex_plan("monot", self.env, self.auth)

    def test_without_a_logged_in_codex_the_run_stops_and_names_the_flag(self):
        for script in (None, "#!/bin/sh\nexit 1\n"):
            shutil.rmtree(self.env["HOME"], ignore_errors=True)
            if script:
                self.install(script)
            with self.assertRaises(SystemExit) as stop:
                self.login()
            self.assertIn("--codex --no-picks", str(stop.exception))
            self.assertIn("logged in", str(stop.exception))

    def test_a_logged_in_codex_gets_the_login_by_a_link_and_notes_its_models(self):
        self.install("#!/bin/sh\nexit 0\n")
        calls = self.login()
        self.assertEqual(os.readlink(os.path.join(self.env["CODEX_HOME"], "auth.json")), self.auth)
        self.assertEqual(os.path.dirname(self.env["MONOT_CODEX"]), os.path.join(self.env["HOME"], "bin"))
        self.assertEqual(public.codex_account(self.auth), "made-up-account")
        self.assertIsNone(public.codex_account(self.auth + ".none"))
        public.subprocess.run([self.env["MONOT_CODEX"], "exec", "-m", "made-up-model", "-"], env=self.env, check=True)
        with open(calls) as fh:
            self.assertEqual(fh.read(), "made-up-model\n")


if __name__ == "__main__":
    unittest.main()
